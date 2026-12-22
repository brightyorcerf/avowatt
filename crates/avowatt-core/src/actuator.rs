//! Acting on a process safely: pausing it (SIGSTOP/SIGCONT), or limiting its CPU with the
//! cgroup v2 `cpu.max` controller.
//!
//! - The target is pinned with a pidfd, so a signal can never reach a process that later
//!   reuses the same PID.
//! - Only the invoking user's own processes are accepted, never avowatt itself or its
//!   ancestors (pausing your own shell or terminal would freeze the session).
//! - A separate watchdog process undoes the action if avowatt dies, even from SIGKILL.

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
    Stopped,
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
            Refusal::Stopped => write!(
                f,
                "it is already stopped, and measuring would leave it running; resume it first"
            ),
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
    /// It is the foreground job of a terminal: pausing it makes its shell take the terminal back,
    /// and resuming it does not give the terminal back.
    pub foreground_job: bool,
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
        if owner.is_some() && matches!(stat.state, 'T' | 't') {
            return Err(Refusal::Stopped);
        }
        Ok(Target {
            pid,
            start_time: stat.start_time,
            name: stat.comm,
            // Shells with job control give each job its own group, led by its first process.
            foreground_job: stat.pgrp == u64::from(pid) && stat.foreground_pgrp == Some(stat.pgrp),
            pidfd,
        })
    }

    /// CPU time the target has used so far, in seconds. `None` once it is gone.
    pub fn cpu_seconds(&self) -> Option<f64> {
        let s = procfs::sample_process(Path::new("/proc"), self.pid)?;
        (s.start_time == self.start_time)
            .then(|| s.cpu_ticks as f64 / crate::sys::clock_ticks_per_second())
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
        self.target.cpu_seconds()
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

/// The `cpu.max` period: 10 ms, so every lock-in slot spans many periods. The kernel default
/// of 100 ms would line up with 100 ms slots and create artifacts.
pub const THROTTLE_PERIOD_US: u64 = 10_000;

/// The cgroup v2 path of a process, from the `0::` line of `/proc/<pid>/cgroup`.
pub fn parse_cgroup(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix("0::"))
}

/// How to start the throttle watchdog. It receives the throttle's cgroup and the target's
/// original cgroup as its last two arguments, and must run `restore_cgroup` on them when its
/// stdin closes.
pub type CgroupWatchdog = Box<dyn Fn(&Path, &Path) -> Command + Send>;

/// The watchdog used by the avowatt binary: `<avowatt> __unthrottle LEAF ORIGINAL`.
pub fn self_cgroup_watchdog() -> CgroupWatchdog {
    Box::new(|leaf, original| {
        let mut c = Command::new("/proc/self/exe");
        c.arg("__unthrottle").arg(leaf).arg(original);
        c
    })
}

/// Lifts the limit, moves every process in `leaf` back to `original` (or, if that cgroup is
/// gone, to its nearest ancestor that accepts it), and removes `leaf`. Idempotent: the
/// watchdog and `Drop` may both run it.
pub fn restore_cgroup(leaf: &Path, original: &Path) -> io::Result<()> {
    // Even if a move below fails, the process must not stay limited.
    let lifted = fs::write(leaf.join("cpu.max"), "max");
    let procs = match fs::read_to_string(leaf.join("cgroup.procs")) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    // `leaf` is `<root>/avowatt/<name>`. Never the root cgroup itself: a process there escapes
    // its session's accounting, so a still-limit-free leaf is the better place to leave it.
    let root = leaf
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("throttle cgroup has no root"))?;
    for pid in procs.split_whitespace() {
        let moved = original
            .ancestors()
            .take_while(|d| *d != root && d.starts_with(root))
            .any(|d| fs::write(d.join("cgroup.procs"), pid).is_ok());
        if !moved {
            lifted?;
            return Err(io::Error::other(format!(
                "could not move pid {pid} back out of {} (its limit is lifted)",
                leaf.display()
            )));
        }
    }
    lifted?;
    fs::remove_dir(leaf)
}

/// Limits one target's CPU use with `cpu.max`, in a cgroup of its own under
/// `<cgroup root>/avowatt`. Needs root: moving a process between cgroups needs write access
/// to their common ancestor. Dropping it lifts the limit and moves the target back.
pub struct Throttle {
    target: Target,
    leaf: PathBuf,
    original: PathBuf,
    quota_us: u64,
    watchdog: Option<Child>,
}

impl Throttle {
    /// `percent` is the limit in percent of one CPU, from 1 to 100.
    pub fn new(
        target: Target,
        cgroup_root: &Path,
        percent: u32,
        watchdog: &CgroupWatchdog,
    ) -> io::Result<Throttle> {
        use std::os::unix::process::CommandExt;
        let percent = u64::from(percent.clamp(1, 100));
        let text = fs::read_to_string(format!("/proc/{}/cgroup", target.pid))?;
        let relative = parse_cgroup(&text)
            .ok_or_else(|| io::Error::other("the process is not in a cgroup v2 hierarchy"))?;
        let original = cgroup_root.join(relative.trim_start_matches('/'));
        let controllers = fs::read_to_string(cgroup_root.join("cgroup.controllers"))?;
        if !controllers.split_whitespace().any(|c| c == "cpu") {
            return Err(io::Error::other(
                "the cgroup cpu controller is not available",
            ));
        }
        let parent = cgroup_root.join("avowatt");
        let made = |dir: &Path| match fs::create_dir(dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
            _ => Ok(()),
        };
        fs::write(cgroup_root.join("cgroup.subtree_control"), "+cpu")?;
        made(&parent)?;
        fs::write(parent.join("cgroup.subtree_control"), "+cpu")?;
        let leaf = parent.join(format!("{}-{}", target.pid, target.start_time));
        made(&leaf)?;
        fs::write(leaf.join("cpu.max"), format!("max {THROTTLE_PERIOD_US}"))?;
        // The watchdog starts before the move, so there is no moment when a moved target has
        // nobody to move it back.
        let mut command = watchdog(&leaf, &original);
        command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        let watchdog = command.spawn()?;
        let throttle = Throttle {
            target,
            leaf,
            original,
            quota_us: THROTTLE_PERIOD_US * percent / 100,
            watchdog: Some(watchdog),
        };
        // The pidfd proves the target is still alive, so its PID can't have been reused. (The
        // write names a PID, not the pidfd: a reuse in the microseconds between the two would
        // need the target to exit and the PID counter to wrap in that time.)
        throttle.target.signal(0)?;
        fs::write(
            throttle.leaf.join("cgroup.procs"),
            throttle.target.pid.to_string(),
        )?;
        throttle.target.signal(0)?;
        Ok(throttle)
    }

    pub fn cpu_seconds(&self) -> Option<f64> {
        self.target.cpu_seconds()
    }

    pub fn set(&mut self, limited: bool) -> io::Result<()> {
        let value = if limited {
            format!("{} {THROTTLE_PERIOD_US}", self.quota_us)
        } else {
            format!("max {THROTTLE_PERIOD_US}")
        };
        fs::write(self.leaf.join("cpu.max"), value)
    }
}

impl Drop for Throttle {
    fn drop(&mut self) {
        let _ = restore_cgroup(&self.leaf, &self.original);
        if let Some(mut w) = self.watchdog.take() {
            drop(w.stdin.take());
            let _ = w.wait();
        }
    }
}

/// Body of `avowatt __unthrottle`: wait for the parent to go away, then restore.
pub fn cgroup_watchdog_main(leaf: &Path, original: &Path) -> io::Result<()> {
    // SAFETY: changing signal dispositions to SIG_IGN is always sound.
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    let mut sink = [0u8; 64];
    let mut stdin = io::stdin().lock();
    while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
    restore_cgroup(leaf, original)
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
    fn reads_the_v2_line_of_proc_cgroup() {
        assert_eq!(
            parse_cgroup("1:name=systemd:/x\n0::/user.slice/a.scope\n"),
            Some("/user.slice/a.scope")
        );
        assert_eq!(parse_cgroup("1:cpu:/x\n"), None);
    }

    #[test]
    fn restore_lifts_the_limit_and_moves_the_process_back() {
        let root = std::env::temp_dir().join(format!("avowatt-cg-{}", std::process::id()));
        let leaf = root.join("avowatt/7-70");
        let original = root.join("user.slice/a.scope");
        fs::create_dir_all(&leaf).unwrap();
        fs::create_dir_all(&original).unwrap();
        fs::write(leaf.join("cpu.max"), "5000 10000").unwrap();
        fs::write(leaf.join("cgroup.procs"), "7\n").unwrap();
        // A real cgroup directory can be removed with its files in it; this fake one can't.
        assert!(restore_cgroup(&leaf, &original).is_err());
        assert_eq!(fs::read_to_string(leaf.join("cpu.max")).unwrap(), "max");
        assert_eq!(
            fs::read_to_string(original.join("cgroup.procs")).unwrap(),
            "7"
        );

        // The original cgroup is gone: fall back to its nearest ancestor, never the root.
        fs::remove_dir_all(&original).unwrap();
        fs::remove_file(root.join("user.slice/cgroup.procs")).ok();
        assert!(restore_cgroup(&leaf, &original).is_err());
        assert_eq!(
            fs::read_to_string(root.join("user.slice/cgroup.procs")).unwrap(),
            "7"
        );
        fs::remove_dir_all(root.join("user.slice")).unwrap();
        let stuck = restore_cgroup(&leaf, &original).unwrap_err().to_string();
        assert!(stuck.contains("could not move pid 7"), "{stuck}");
        assert!(!root.join("cgroup.procs").exists(), "never the root cgroup");

        // Already restored (the watchdog and Drop both run it): nothing to do.
        fs::remove_dir_all(&leaf).unwrap();
        assert!(restore_cgroup(&leaf, &original).is_ok());
        fs::remove_dir_all(&root).unwrap();
    }

    /// Runs only as root, on a real cgroup v2 mount with the cpu controller:
    /// `sudo target/debug/deps/avowatt_core-* throttle_limits`.
    #[test]
    fn throttle_limits_a_busy_loop_and_puts_it_back() {
        if crate::sys::effective_uid() != 0 {
            eprintln!("skipped: needs root");
            return;
        }
        let mut busy = Command::new("sh")
            .args(["-c", "while :; do :; done"])
            .spawn()
            .unwrap();
        let pid = busy.id();
        let cgroup = || fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        let before = cgroup();
        // Drop restores; this watchdog only has to exist and wait.
        let watchdog: CgroupWatchdog = Box::new(|leaf: &Path, original: &Path| {
            let mut c = Command::new("sh");
            c.args(["-c", "trap '' INT HUP TERM; cat >/dev/null", "sh"])
                .arg(leaf)
                .arg(original);
            c
        });
        let target = Target::open(Path::new("/proc"), pid, Some(0)).unwrap();
        let mut t = Throttle::new(target, Path::new("/sys/fs/cgroup"), 20, &watchdog).unwrap();
        assert!(cgroup().contains("/avowatt/"), "{}", cgroup());
        let used = |t: &Throttle| {
            let a = t.cpu_seconds().unwrap();
            std::thread::sleep(Duration::from_secs(1));
            t.cpu_seconds().unwrap() - a
        };
        let free = used(&t);
        t.set(true).unwrap();
        let limited = used(&t);
        t.set(false).unwrap();
        assert!(free > 0.8, "unlimited loop used {free:.2} CPU");
        assert!(
            (0.1..0.3).contains(&limited),
            "limited to 20% but used {limited:.2}"
        );
        let leaf = format!("/sys/fs/cgroup/avowatt/{pid}-{}", t.target.start_time);
        drop(t);
        assert_eq!(cgroup(), before);
        assert!(!Path::new(&leaf).exists());
        busy.kill().unwrap();
        busy.wait().unwrap();
    }

    #[test]
    fn refuses_a_process_that_is_already_stopped() {
        let mut child = sleeper();
        let me = crate::sys::real_uid();
        let open = |owner| Target::open(Path::new("/proc"), child.id(), owner);
        open(Some(me)).unwrap().signal(libc::SIGSTOP).unwrap();
        assert!(wait_for(child.id(), 'T'));
        assert!(matches!(open(Some(me)), Err(Refusal::Stopped)));
        assert!(open(None).is_ok(), "the watchdog must still accept it");
        child.kill().unwrap();
        child.wait().unwrap();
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
