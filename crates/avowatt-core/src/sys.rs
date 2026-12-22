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

/// More suspended time than this between two energy readings makes their difference unusable.
pub const SUSPEND_GAP_S: f64 = 0.5;

/// Seconds the machine was suspended between two `boot_and_monotonic` readings.
pub fn suspended_seconds(before: (Duration, Duration), after: (Duration, Duration)) -> f64 {
    after.0.saturating_sub(before.0).as_secs_f64() - after.1.saturating_sub(before.1).as_secs_f64()
}

/// Keeps Ctrl-Z, and background terminal access, from stopping avowatt. A stopped avowatt would
/// leave its target paused, and the watchdog can't help because avowatt is still alive.
pub fn ignore_terminal_stops() {
    for signal in [libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
        // SAFETY: changing a signal disposition to SIG_IGN is always sound.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
}

pub fn effective_uid() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::geteuid() }
}

pub fn real_uid() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::getuid() }
}
