//! Thin wrappers around the few libc calls avowatt needs.

use std::time::Duration;

pub fn clock_ticks_per_second() -> f64 {
    // SAFETY: sysconf takes an integer and returns an integer.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) as f64 }
}

pub fn page_size() -> u64 {
    // SAFETY: as above.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as u64 }
}

fn clock(id: libc::clockid_t) -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `t` is a valid, writable timespec.
    unsafe { libc::clock_gettime(id, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Time including suspend, and time excluding it. Their gap grows only while suspended.
pub fn boot_and_monotonic() -> (Duration, Duration) {
    (clock(libc::CLOCK_BOOTTIME), clock(libc::CLOCK_MONOTONIC))
}

pub fn effective_uid() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::geteuid() }
}

pub fn real_uid() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::getuid() }
}

pub fn online_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}
