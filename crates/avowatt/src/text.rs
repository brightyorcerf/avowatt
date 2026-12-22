use std::fmt::Write;

use avowatt_core::sampler::{EnergyStatus, Recommendation, Summary};

pub fn energy_note(status: EnergyStatus) -> &'static str {
    match status {
        EnergyStatus::Available => "energy reading interrupted",
        EnergyStatus::NoPermission => "RAPL energy is root-only: run with sudo to see energy",
        EnergyStatus::NoSensor => "no RAPL energy sensor found on this machine",
    }
}

pub const CALIBRATE_HINT: &str = "The baseline is the lowest power seen in this run, so a process that ran the whole \
time is mostly counted as baseline. For meaningful per-process energy, run once: sudo avowatt calibrate --idle";

pub fn floor_label(s: &Summary) -> &'static str {
    match s.floor {
        Some(f) if f.calibrated => "calibrated idle floor",
        _ => "provisional: lowest power seen",
    }
}

pub fn regime_line(s: &Summary) -> String {
    match (s.mean_power_w(), s.pl1_w) {
        (Some(w), Some(pl1)) => {
            format!(
                "Mean {w:.2} W against a power limit (PL1) of {pl1:.1} W: {}.",
                s.regime.label()
            )
        }
        (Some(w), None) => format!("Mean {w:.2} W; power limit unreadable without root."),
        _ => String::new(),
    }
}

pub fn who(r: &Recommendation) -> String {
    match r.pid {
        Some(pid) => format!("{} (pid {pid})", r.name),
        None => format!("{} (several processes)", r.name),
    }
}

pub fn table(s: &Summary, status: EnergyStatus, rows: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:>8}  {:<20} {:>7} {:>10} {:>10} {:>9}",
        "PID", "NAME", "CPU%", "RSS MB", "IO KB/s", "ENERGY J"
    );
    for r in s.rows.iter().take(rows) {
        let _ = writeln!(
            out,
            "{:>8}  {:<20} {:>7.1} {:>10.1} {:>10} {:>9}",
            if r.kernel_thread {
                "-".to_string()
            } else {
                r.pid.to_string()
            },
            r.name,
            r.cpu_percent,
            r.rss_bytes as f64 / 1e6,
            r.io_bytes_per_s
                .map_or("n/a".into(), |b| format!("{:.1}", b / 1e3)),
            r.energy_j.map_or("n/a".into(), |j| format!("{j:.2}")),
        );
    }
    let _ = writeln!(
        out,
        "\nI/O visible for {} of {} rows.",
        s.io_visible(),
        s.rows.len()
    );
    match &s.energy {
        Some(e) => {
            let _ = writeln!(
                out,
                "CPU package energy over {:.1}s: {:.2} J = baseline {:.2} ({}) + processes {:.2} \
                 + interrupts {:.2} + unattributed {:.2} + residual {:+.2}\n\
                 Measured: the package total (RAPL). Estimated: per-process energy, the energy above \
                 the baseline split by CPU time (cputime-v1).",
                s.seconds,
                e.measured_j,
                e.baseline_j,
                floor_label(s),
                e.process_j.iter().sum::<f64>(),
                e.irq_j,
                e.unattributed_j,
                e.residual_j
            );
            let _ = writeln!(out, "{}", regime_line(s));
            if !s.floor.is_some_and(|f| f.calibrated) {
                let _ = writeln!(out, "{}", CALIBRATE_HINT);
            }
        }
        None => {
            let _ = writeln!(out, "Energy not shown: {}.", energy_note(status));
        }
    }
    if s.skipped_intervals > 0 {
        let _ = writeln!(
            out,
            "{} intervals left out because the machine was suspended or stalled.",
            s.skipped_intervals
        );
    }
    out
}

pub fn advice(s: &Summary, found: &[Recommendation]) -> String {
    let mut out = format!("Recommendations from {:.0}s of observation:\n\n", s.seconds);
    for r in found {
        let _ = writeln!(
            out,
            "  {} {}\n      evidence: {}",
            who(r),
            r.advice.text,
            r.advice.evidence
        );
    }
    if found.is_empty() {
        out.push_str("  Nothing to recommend.\n");
    }
    let regime = regime_line(s);
    if !regime.is_empty() {
        let _ = writeln!(out, "\n{regime}");
    }
    if s.skipped_intervals > 0 {
        let _ = writeln!(
            out,
            "\n{} intervals left out because the machine was suspended or stalled.",
            s.skipped_intervals
        );
    }
    let hidden = s
        .rows
        .iter()
        .filter(|r| !r.kernel_thread && r.io_bytes_per_s.is_none())
        .count();
    if hidden > 0 {
        let _ = writeln!(
            out,
            "\n{hidden} processes can't be fully inspected without root, so only their CPU use was checked."
        );
    }
    out
}

pub fn json(s: &Summary, status: EnergyStatus, rows: usize) -> String {
    let processes: Vec<_> = s
        .rows
        .iter()
        .take(rows)
        .map(|r| {
            serde_json::json!({
                "pid": (!r.kernel_thread).then_some(r.pid),
                "name": r.name,
                "kernel_thread": r.kernel_thread,
                "cpu_percent": r.cpu_percent,
                "rss_bytes": r.rss_bytes,
                "io_bytes_per_s": r.io_bytes_per_s,
                "energy_j": r.energy_j,
            })
        })
        .collect();
    let energy = s.energy.as_ref().map(|e| {
        serde_json::json!({
            "source": "rapl-package",
            "model": "cputime-v1",
            "baseline_calibrated": s.floor.is_some_and(|f| f.calibrated),
            "measured_j": e.measured_j,
            "baseline_j": e.baseline_j,
            "processes_j": e.process_j.iter().sum::<f64>(),
            "interrupts_j": e.irq_j,
            "unattributed_j": e.unattributed_j,
            "residual_j": e.residual_j,
        })
    });
    let doc = serde_json::json!({
        "schema_version": 1,
        "seconds": s.seconds,
        "energy": energy,
        "energy_missing_reason": s.energy.is_none().then(|| energy_note(status)),
        "power_limit_w": s.pl1_w,
        "regime": s.regime,
        "skipped_intervals": s.skipped_intervals,
        "row_count": s.rows.len(),
        "io_visible_count": s.io_visible(),
        "processes": processes,
    });
    format!("{doc:#}\n")
}
