use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

pub const PF_KTHREAD: u64 = 0x0020_0000;

#[derive(Debug, PartialEq)]
pub struct Stat {
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub pgrp: u64,
    /// The process group in the foreground of its terminal. `None` without a terminal.
    pub foreground_pgrp: Option<u64>,
    pub flags: u64,
    pub cpu_ticks: u64,
    pub start_time: u64,
}

/// `comm` is process-controlled and may contain spaces or ')', so split at the last one.
pub fn parse_stat(line: &str) -> Option<Stat> {
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    let comm = line.get(open + 1..close)?.to_string();
    let f: Vec<&str> = line.get(close + 1..)?.split_whitespace().collect();
    let num = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some(Stat {
        comm,
        state: f.first()?.chars().next()?,
        ppid: num(1)? as u32,
        pgrp: num(2)?,
        // -1 when there is no terminal, which doesn't parse as unsigned.
        foreground_pgrp: num(5),
        flags: num(6)?,
        cpu_ticks: num(11)? + num(12)?,
        start_time: num(19)?,
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuTotals {
    pub task_ticks: u64,
    pub irq_ticks: u64,
}

pub fn parse_cpu_totals(stat: &str) -> Option<CpuTotals> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 7 {
        return None;
    }
    Some(CpuTotals {
        task_ticks: v[0] + v[1] + v[2],
        irq_ticks: v[5] + v[6],
    })
}

#[derive(Debug, Clone)]
pub struct ProcSample {
    pub pid: u32,
    pub start_time: u64,
    pub comm: String,
    pub kernel_thread: bool,
    pub cpu_ticks: u64,
    pub rss_pages: Option<u64>,
    /// `None` means not observable (usually another user's process), never zero.
    pub io_bytes: Option<(u64, u64)>,
    /// Stopped by a signal (state T).
    pub stopped: bool,
}

fn parse_io(io: &str) -> Option<(u64, u64)> {
    let field = |key: &str| {
        io.lines()
            .find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok())
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// All reads go through one directory fd, so a reused PID can never be mixed in.
pub fn sample_process(proc_root: &Path, pid: u32) -> Option<ProcSample> {
    let dir = File::open(proc_root.join(pid.to_string())).ok()?;
    let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let stat = parse_stat(&String::from_utf8_lossy(&fs::read(base.join("stat")).ok()?))?;
    let rss_pages = fs::read_to_string(base.join("statm"))
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse().ok());
    let io_bytes = fs::read_to_string(base.join("io"))
        .ok()
        .and_then(|s| parse_io(&s));
    Some(ProcSample {
        pid,
        start_time: stat.start_time,
        comm: stat.comm,
        kernel_thread: stat.flags & PF_KTHREAD != 0,
        cpu_ticks: stat.cpu_ticks,
        rss_pages,
        io_bytes,
        stopped: stat.state == 'T',
    })
}

/// Real and effective user id from `/proc/<pid>/status`.
pub fn parse_uids(status: &str) -> Option<(u32, u32)> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    let mut ids = line.split_whitespace().map(|x| x.parse::<u32>().ok());
    Some((ids.next()??, ids.next()??))
}

fn parse_private_bytes(rollup: &str) -> Option<u64> {
    let field = |key: &str| {
        rollup.lines().find_map(|l| {
            l.strip_prefix(key)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    Some((field("Private_Clean:")? + field("Private_Dirty:")?) * 1024)
}

/// Memory only this process uses. Costly for the kernel, so call it for a few candidates only.
pub fn private_bytes(proc_root: &Path, pid: u32, start_time: u64) -> Option<u64> {
    let dir = File::open(proc_root.join(pid.to_string())).ok()?;
    let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let stat = parse_stat(&String::from_utf8_lossy(&fs::read(base.join("stat")).ok()?))?;
    if stat.start_time != start_time {
        return None;
    }
    parse_private_bytes(&fs::read_to_string(base.join("smaps_rollup")).ok()?)
}

fn parse_voluntary_switches(status: &str) -> Option<u64> {
    status.lines().find_map(|l| {
        l.strip_prefix("voluntary_ctxt_switches:")?
            .trim()
            .parse()
            .ok()
    })
}

/// Times the process's threads gave up the CPU to wait for something, summed over all threads.
/// Each such wait ends with a wakeup, which is what costs power in a mostly idle process.
/// One file read per thread, so take it every few seconds, not every tick.
pub fn voluntary_switches(proc_root: &Path, pid: u32, start_time: u64) -> Option<u64> {
    let dir = File::open(proc_root.join(pid.to_string())).ok()?;
    let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let stat = parse_stat(&String::from_utf8_lossy(&fs::read(base.join("stat")).ok()?))?;
    if stat.start_time != start_time {
        return None;
    }
    let mut total = 0;
    for task in fs::read_dir(base.join("task")).ok()?.flatten() {
        // A thread can exit while we read: its count is gone, which only undercounts.
        if let Some(n) = fs::read_to_string(task.path().join("status"))
            .ok()
            .and_then(|s| parse_voluntary_switches(&s))
        {
            total += n;
        }
    }
    Some(total)
}

pub fn sample_all(proc_root: &Path) -> Vec<ProcSample> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| sample_process(proc_root, pid))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_hostile_comm() {
        let s = "7 (a) R 1 (b) S 1 1 1 0 -1 4194560 0 0 0 0 30 12 0 0 20 0 1 0 999 0 0";
        let p = parse_stat(s).unwrap();
        assert_eq!(p.comm, "a) R 1 (b");
        assert_eq!((p.cpu_ticks, p.start_time), (42, 999));
        assert_eq!((p.state, p.ppid), ('S', 1));
    }

    #[test]
    fn truncated_stat_is_rejected() {
        assert_eq!(parse_stat("1 (x) S 1 1"), None);
        assert_eq!(parse_stat(""), None);
    }

    #[test]
    fn cpu_totals_skip_idle_iowait_and_guest() {
        let t = parse_cpu_totals("cpu  10 1 5 900 50 2 3 7 4 0\ncpu0 1 1 1 1 1 1 1\n").unwrap();
        assert_eq!(
            t,
            CpuTotals {
                task_ticks: 16,
                irq_ticks: 5
            }
        );
    }

    #[test]
    fn uids_are_real_then_effective() {
        let s = "Name:\tx\nUid:\t1000\t0\t0\t0\nGid:\t5\n";
        assert_eq!(parse_uids(s), Some((1000, 0)));
        assert_eq!(parse_uids("Uid:\t7\n"), None);
    }

    #[test]
    fn private_bytes_sums_clean_and_dirty() {
        let r = "Rss: 90 kB\nPrivate_Clean:  10 kB\nPrivate_Dirty:  5 kB\n";
        assert_eq!(parse_private_bytes(r), Some(15 * 1024));
    }

    #[test]
    fn private_bytes_refuses_a_replaced_process() {
        let me = sample_process(Path::new("/proc"), std::process::id()).unwrap();
        assert!(private_bytes(Path::new("/proc"), me.pid, me.start_time).is_some());
        assert!(private_bytes(Path::new("/proc"), me.pid, me.start_time + 1).is_none());
    }

    #[test]
    fn switch_count_comes_from_the_voluntary_line_only() {
        let s = "voluntary_ctxt_switches:\t12\nnonvoluntary_ctxt_switches:\t99\n";
        assert_eq!(parse_voluntary_switches(s), Some(12));
        assert_eq!(parse_voluntary_switches("Name:\tx\n"), None);
    }

    #[test]
    fn counts_switches_of_another_process_and_refuses_a_replaced_one() {
        use std::time::Duration;
        // A separate single-threaded process: in the test process itself, other test threads
        // exit at any moment and take their counts with them, so its total can go down.
        // The shell waits for each `sleep` it starts, and every wait is a voluntary switch.
        let mut child = std::process::Command::new("sh")
            .args([
                "-c",
                "sleep 0.5; i=0; while [ $i -lt 30 ]; do sleep 0.01; i=$((i+1)); done; sleep 30",
            ])
            .spawn()
            .unwrap();
        let proc = Path::new("/proc");
        std::thread::sleep(Duration::from_millis(100));
        let shell = sample_process(proc, child.id()).unwrap();
        let before = voluntary_switches(proc, shell.pid, shell.start_time).unwrap();
        // Wait for the loop to finish: 0.5 s, then 30 short sleeps that take well over 0.3 s.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut after = before;
        while after < before + 30 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            after = voluntary_switches(proc, shell.pid, shell.start_time).unwrap();
        }
        let replaced = voluntary_switches(proc, shell.pid, shell.start_time + 1);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(after >= before + 30, "{before} -> {after}");
        assert!(replaced.is_none());
    }

    #[test]
    fn samples_own_process() {
        let p = sample_process(Path::new("/proc"), std::process::id()).unwrap();
        assert!(!p.kernel_thread);
        assert!(p.rss_pages.unwrap() > 0);
    }
}
