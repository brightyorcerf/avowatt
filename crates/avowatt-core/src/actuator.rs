//! Pausing a process (SIGSTOP/SIGCONT) safely.
//!
//! - The target is pinned with a pidfd, so a signal can never reach a process that later
//!   reuses the same PID.
//! - Only the invoking user's own processes are accepted, never avowatt itself or its
//!   ancestors (pausing your own shell or terminal would freeze the session).
//! - A separate watchdog process resumes the target if avowatt dies, even from SIGKILL.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::procfs::{self, Stat};

/// Processes whose pause would freeze the desktop or the system.
const PROTECTED: &[&str] = &[
    "systemd",
    "init",
    "gnome-shell",
    "Xorg",
    "Xwayland",
    "kwin_wayland",
    "kwin_x11",
    "plasmashell",
    "sway",
    "pipewire",
    "wireplumber",
    "pulseaudio",
    "dbus-daemon",
    "dbus-broker",
    "gdm",
    "sddm",
    "sshd",
    "login",
    "su",
    "sudo",
    "pkexec",
    "polkitd",
];

#[derive(Debug)]
pub enum Refusal {
    Gone,
    NotYours { owner: u32 },
    KernelThread,
    Zombie,
    Itself,
    Ancestor,
    Protected(String),
    NoUser,
    Io(io::Error),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Gone => write!(f, "no such process"),
            Refusal::NotYours { owner } => {
                write!(
                    f,
                    "it belongs to user id {owner}; avowatt only acts on your own processes"
                )
            }
            Refusal::KernelThread => write!(f, "it is a kernel thread"),
            Refusal::Zombie => write!(f, "it has already exited"),
            Refusal::Itself => write!(f, "that is avowatt itself"),
            Refusal::Ancestor => {
                write!(
                    f,
                    "it started avowatt (pausing it could freeze your terminal)"
                )
            }
            Refusal::Protected(name) => {
                write!(
                    f,
                    "{name} is part of the desktop or system; pausing it could freeze the machine"
                )
            }
            Refusal::NoUser => write!(
                f,
                "running as root without sudo or pkexec, so it's unclear whose processes are yours"
            ),
            Refusal::Io(e) => write!(f, "{e}"),
        }
    }
}

/// The user avowatt acts for: the real user, or the one who ran `sudo`/`pkexec`.
pub fn acting_uid() -> Option<u32> {
    if crate::sys::effective_uid() != 0 {
        return Some(crate::sys::real_uid());
    }
    ["SUDO_UID", "PKEXEC_UID"]
        .iter()
        .find_map(|v| std::env::var(v).ok()?.parse().ok())
        .filter(|&uid| uid != 0)
}

fn read_stat(dir: &Path) -> io::Result<Stat> {
    let raw = fs::read(dir.join("stat"))?;
    procfs::parse_stat(&String::from_utf8_lossy(&raw))
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn is_ancestor(proc_root: &Path, pid: u32) -> bool {
    let mut current = std::process::id();
    for _ in 0..256 {
        let Ok(stat) = read_stat(&proc_root.join(current.to_string())) else {
            return false;
        };
        if stat.ppid == pid {
            return true;
        }
        if stat.ppid <= 1 {
            return false;
        }
        current = stat.ppid;
    }
    false
}

fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: plain syscall with integer arguments; a non-negative result is a new fd we own.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel just returned this fd to us and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// pidfds need Linux 5.3 or later.
pub fn pidfd_supported() -> bool {
    pidfd_open(std::process::id()).is_ok()
}

#[derive(Debug)]
pub struct Target {
    pub pid: u32,
    pub start_time: u64,
    pub name: String,
    pidfd: OwnedFd,
}

impl Target {
    /// Pins `pid`. `owner` is the only uid accepted; `None` skips the ownership checks
    /// (used by the watchdog, which only ever resumes).
    pub fn open(proc_root: &Path, pid: u32, owner: Option<u32>) -> Result<Target, Refusal> {
        let dir = File::open(proc_root.join(pid.to_string())).map_err(|_| Refusal::Gone)?;
        let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let before = read_stat(&base).map_err(|_| Refusal::Gone)?;
        let pidfd = pidfd_open(pid).map_err(|e| match e.raw_os_error() {
            Some(libc::ESRCH) => Refusal::Gone,
            _ => Refusal::Io(e),
        })?;
        // Reads through the directory fd fail once the original process is gone, so a
        // successful read here proves the pidfd points at the process we inspected.
        let stat = read_stat(&base).map_err(|_| Refusal::Gone)?;
        if stat.start_time != before.start_time {
            return Err(Refusal::Gone);
        }
        if let Some(uid) = owner {
            let status = fs::read_to_string(base.join("status")).map_err(|_| Refusal::Gone)?;
            let (real, effective) = procfs::parse_uids(&status).ok_or(Refusal::Gone)?;
            if real != uid || effective != uid {
                return Err(Refusal::NotYours { owner: real });
            }
            if pid == std::process::id() {
                return Err(Refusal::Itself);
            }
            if stat.flags & procfs::PF_KTHREAD != 0 {
                return Err(Refusal::KernelThread);
            }
            if PROTECTED.contains(&stat.comm.as_str()) {
                return Err(Refusal::Protected(stat.comm));
            }
            if is_ancestor(proc_root, pid) {
                return Err(Refusal::Ancestor);
            }
        }
        if matches!(stat.state, 'Z' | 'X') {
            return Err(Refusal::Zombie);
        }
        Ok(Target {
            pid,
            start_time: stat.start_time,
            name: stat.comm,
            pidfd,
        })
    }

    pub fn signal(&self, signal: i32) -> io::Result<()> {
        // SAFETY: plain syscall; the pidfd stays open for the duration of the call.
        let r = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.pidfd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// How to start the watchdog. It receives the PID and start time as its last two arguments,
/// must resume that process when its stdin closes, and must ignore terminal signals.
pub type WatchdogCommand = Box<dyn Fn(u32, u64) -> Command + Send>;

/// The watchdog used by the avowatt binary: `<avowatt> __restore PID START_TIME`.
pub fn self_watchdog() -> WatchdogCommand {
    Box::new(|pid, start| {
        let mut c = Command::new("/proc/self/exe");
        c.args(["__restore", &pid.to_string(), &start.to_string()]);
        c
    })
}

/// Body of `avowatt __restore`: pin the target first, then wait for the parent to go away.
pub fn watchdog_main(proc_root: &Path, pid: u32, start_time: u64) -> io::Result<()> {
    // SAFETY: changing signal dispositions to SIG_IGN is always sound.
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    let target = match Target::open(proc_root, pid, None) {
        Ok(t) if t.start_time == start_time => Some(t),
        _ => None,
    };
    let mut sink = [0u8; 64];
    let mut stdin = io::stdin().lock();
    while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
    if let Some(t) = target {
        let _ = t.signal(libc::SIGCONT);
    }
    Ok(())
}

/// Pauses and resumes one target. Dropping it always resumes the target.
pub struct Pause {
    target: Target,
    watchdog: Option<Child>,
}

impl Pause {
    pub fn new(target: Target, watchdog: &WatchdogCommand) -> io::Result<Pause> {
        use std::os::unix::process::CommandExt;
        let mut command = watchdog(target.pid, target.start_time);
        // Its own process group, so Ctrl-C in the terminal doesn't reach it.
        command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        let watchdog = command.spawn()?;
        Ok(Pause {
            target,
            watchdog: Some(watchdog),
        })
    }

    /// CPU time the target has used so far, in seconds. `None` once it is gone.
    pub fn cpu_seconds(&self) -> Option<f64> {
        let s = procfs::sample_process(Path::new("/proc"), self.target.pid)?;
        (s.start_time == self.target.start_time)
            .then(|| s.cpu_ticks as f64 / crate::sys::clock_ticks_per_second())
    }

    pub fn set(&mut self, paused: bool) -> io::Result<()> {
        self.target
            .signal(if paused { libc::SIGSTOP } else { libc::SIGCONT })
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        let _ = self.target.signal(libc::SIGCONT);
        if let Some(mut w) = self.watchdog.take() {
            drop(w.stdin.take());
            let _ = w.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sleeper() -> Child {
        Command::new("sleep").arg("30").spawn().unwrap()
    }

    fn state(pid: u32) -> char {
        read_stat(&Path::new("/proc").join(pid.to_string()))
            .unwrap()
            .state
    }

    fn wait_for(pid: u32, want: char) -> bool {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if state(pid) == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn sh_watchdog() -> WatchdogCommand {
        Box::new(|pid, _| {
            let mut c = Command::new("sh");
            c.args([
                "-c",
                "trap '' INT HUP TERM; cat >/dev/null; kill -CONT \"$1\"",
                "sh",
                &pid.to_string(),
            ]);
            c
        })
    }

    #[test]
    fn pauses_resumes_and_resumes_on_drop() {
        let mut child = sleeper();
        let me = crate::sys::real_uid();
        let t = Target::open(Path::new("/proc"), child.id(), Some(me)).unwrap();
        let mut p = Pause::new(t, &sh_watchdog()).unwrap();
        p.set(true).unwrap();
        assert!(wait_for(child.id(), 'T'));
        p.set(false).unwrap();
        assert!(wait_for(child.id(), 'S'));
        p.set(true).unwrap();
        assert!(wait_for(child.id(), 'T'));
        drop(p);
        assert!(wait_for(child.id(), 'S'));
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// Runs in a separate process started by the next test: pause the target, then hang.
    #[test]
    #[ignore = "helper process for watchdog_resumes_when_the_controller_is_killed"]
    fn controller_helper() {
        let Ok(pid) = std::env::var("AVOWATT_TEST_TARGET") else {
            return;
        };
        let t = Target::open(
            Path::new("/proc"),
            pid.parse().unwrap(),
            Some(crate::sys::real_uid()),
        )
        .unwrap();
        let mut p = Pause::new(t, &sh_watchdog()).unwrap();
        p.set(true).unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn watchdog_resumes_when_the_controller_is_killed() {
        let mut target = sleeper();
        let mut controller = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "actuator::tests::controller_helper",
                "--ignored",
                "--nocapture",
            ])
            .env("AVOWATT_TEST_TARGET", target.id().to_string())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_for(target.id(), 'T'), "helper never paused the target");
        controller.kill().unwrap();
        controller.wait().unwrap();
        assert!(
            wait_for(target.id(), 'S'),
            "target left paused after SIGKILL"
        );
        target.kill().unwrap();
        target.wait().unwrap();
    }

    #[test]
    fn refuses_what_it_must_not_touch() {
        let me = crate::sys::real_uid();
        let proc_root = Path::new("/proc");
        assert!(matches!(
            Target::open(proc_root, std::process::id(), Some(me)),
            Err(Refusal::Itself)
        ));
        let parent = read_stat(&proc_root.join(std::process::id().to_string()))
            .unwrap()
            .ppid;
        if parent > 1 {
            assert!(matches!(
                Target::open(proc_root, parent, Some(me)),
                Err(Refusal::Ancestor)
            ));
        }
        if me != 0 {
            assert!(matches!(
                Target::open(proc_root, 1, Some(me)),
                Err(Refusal::NotYours { owner: 0 })
            ));
        }
        assert!(matches!(
            Target::open(proc_root, u32::MAX / 2, Some(me)),
            Err(Refusal::Gone)
        ));
        let kthreadd = Target::open(proc_root, 2, Some(0));
        assert!(matches!(
            kthreadd,
            Err(Refusal::KernelThread) | Err(Refusal::NotYours { .. }) | Err(Refusal::Gone)
        ));
    }

    #[test]
    fn refuses_an_exited_process() {
        let mut child = Command::new("true").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let me = crate::sys::real_uid();
        assert!(matches!(
            Target::open(Path::new("/proc"), child.id(), Some(me)),
            Err(Refusal::Zombie)
        ));
        child.wait().unwrap();
        assert!(matches!(
            Target::open(Path::new("/proc"), child.id(), Some(me)),
            Err(Refusal::Gone)
        ));
    }
}
