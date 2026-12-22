//! `avowatt doctor`: what this machine and this user can measure.

use std::fmt::Write;
use std::fs;
use std::path::Path;

use avowatt_core::{actuator, limits, procfs, rapl, store, sys};

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn watts(w: Option<f64>) -> String {
    w.map_or("unreadable (root only)".into(), |w| format!("{w:.1} W"))
}

/// Reads the psys counter against the packages for a second, if both are readable, and says
/// whether its numbers can be real.
fn platform_check(cap: &Path, packages: &[rapl::Domain]) -> Option<String> {
    let psys = rapl::platform(cap)?;
    let read = || -> Option<(u64, Vec<u64>)> {
        Some((
            psys.read_uj().ok()?,
            packages
                .iter()
                .map(|d| d.read_uj().ok())
                .collect::<Option<_>>()?,
        ))
    };
    let (Some(before), true) = (read(), !packages.is_empty()) else {
        return Some("psys counter present (root-only, not checked)".into());
    };
    std::thread::sleep(std::time::Duration::from_secs(1));
    let after = read()?;
    let platform_w = psys.delta_joules(before.0, after.0);
    let packages_w: f64 = packages
        .iter()
        .zip(before.1.iter().zip(&after.1))
        .map(|(d, (&a, &b))| d.delta_joules(a, b))
        .sum();
    Some(if rapl::platform_plausible(platform_w, packages_w) {
        format!("psys reads {platform_w:.1} W with the package at {packages_w:.1} W (not used yet)")
    } else {
        format!(
            "psys reads {platform_w:.2} W but the package alone draws {packages_w:.1} W, so the \
             firmware isn't feeding it real data; avowatt ignores it"
        )
    })
}

pub fn report(proc_root: &Path, sys_root: &Path) -> String {
    let mut out = String::new();
    let mut line = |label: &str, value: String| {
        let _ = writeln!(out, "{label:<24} {value}");
    };
    let cap = sys_root.join("class/powercap");

    line("avowatt", env!("CARGO_PKG_VERSION").into());
    line(
        "kernel",
        read(&proc_root.join("sys/kernel/osrelease")).unwrap_or_else(|| "unknown".into()),
    );
    let model = read(&proc_root.join("cpuinfo")).and_then(|s| {
        s.lines().find_map(|l| {
            Some(
                l.strip_prefix("model name")?
                    .split(':')
                    .nth(1)?
                    .trim()
                    .to_string(),
            )
        })
    });
    line(
        "cpu",
        format!(
            "{}, {} online",
            model.unwrap_or_else(|| "unknown".into()),
            std::thread::available_parallelism().map_or(1, |n| n.get())
        ),
    );
    line(
        "running as",
        match sys::effective_uid() {
            0 => format!(
                "root (acting for uid {})",
                actuator::acting_uid().map_or("unknown".into(), |u| u.to_string())
            ),
            uid => format!("uid {uid}"),
        },
    );

    let domains = rapl::packages(&cap);
    let energy = match domains.first() {
        None => "no RAPL package counter: energy unavailable".to_string(),
        Some(_) if domains.iter().all(|d| d.read_uj().is_ok()) => {
            format!(
                "readable ({})",
                domains
                    .iter()
                    .map(|d| d.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Some(_) => {
            "present but root-only: run with sudo, or once: sudo /usr/libexec/avowatt/setup-access"
                .into()
        }
    };
    line("package energy", energy);
    if let Some(note) = platform_check(&cap, &domains) {
        line("platform energy", note);
    }
    for z in rapl::topology(&cap) {
        let state = match z.enabled {
            Some(false) => ", its power limit is off (energy is counted separately)",
            _ => "",
        };
        line(
            &format!("{}{}", "  ".repeat(z.depth), z.name),
            format!("{}{state}", z.role.describe()),
        );
    }

    let zones = limits::read(&cap);
    for z in &zones {
        let state = match z.enabled {
            Some(false) => " (disabled)",
            _ => "",
        };
        line(
            &format!("limit {}", z.zone),
            format!(
                "PL1 {}, PL2 {}{state}",
                watts(z.long_term_w),
                watts(z.short_term_w)
            ),
        );
    }
    line("effective PL1", watts(limits::effective_pl1(&zones)));

    let source = store::PowerSource::detect(&sys_root.join("class/power_supply"));
    line("power source", format!("{source:?}").to_lowercase());
    let floor = store::load_floors(&store::dir()).get(source);
    line(
        "idle floor",
        floor.map_or(
            "not calibrated (sudo avowatt calibrate --idle)".into(),
            |w| format!("{w:.2} W, calibrated"),
        ),
    );

    let procs = procfs::sample_all(proc_root);
    let user: Vec<_> = procs.iter().filter(|p| !p.kernel_thread).collect();
    let io = user.iter().filter(|p| p.io_bytes.is_some()).count();
    let note = if io < user.len() {
        " (the rest need root)"
    } else {
        ""
    };
    line(
        "disk I/O visible",
        format!("{io} of {} processes{note}", user.len()),
    );
    let hidepid = read(&proc_root.join("self/mountinfo"))
        .and_then(|m| {
            m.lines()
                .find(|l| l.split_whitespace().nth(4) == Some("/proc"))
                .map(String::from)
        })
        .and_then(|l| {
            l.split([' ', ','])
                .find_map(|o| o.strip_prefix("hidepid=").map(String::from))
        });
    line("/proc hidepid", hidepid.unwrap_or_else(|| "off".into()));
    line(
        "pausing processes",
        if actuator::pidfd_supported() {
            "supported (pidfd)".into()
        } else {
            "unsupported: kernel older than 5.3".into()
        },
    );
    let thermald = procs.iter().any(|p| p.comm == "thermald");
    line(
        "thermald",
        if thermald {
            "running (may lower power limits on its own)".into()
        } else {
            "not running".into()
        },
    );
    line(
        "perf_event_paranoid",
        read(&proc_root.join("sys/kernel/perf_event_paranoid")).unwrap_or_else(|| "unknown".into()),
    );
    out
}
