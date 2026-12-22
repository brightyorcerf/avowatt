//! Recommendations. Each one states its evidence; a rule whose evidence is missing stays silent.

use crate::limits::Regime;
use crate::store::Effect;

pub const LARGE_MEMORY_BYTES: u64 = 200_000_000;
const BUSY_CPU_PERCENT: f64 = 50.0;
const IDLE_CPU_PERCENT: f64 = 0.5;
const HEAVY_IO_BYTES_PER_S: f64 = 10_000_000.0;
/// Starts of one program name within the window that suggest a restart loop.
pub const CHURN_STARTS: usize = 5;

/// Programs that do a fixed amount of work and then exit. Pausing them delays the work
/// rather than removing it.
const FINITE_JOBS: &[&str] = &[
    "cc1", "cc1plus", "rustc", "cargo", "make", "ninja", "gcc", "g++", "clang", "clang++", "ld",
    "ld.lld", "lld", "mold", "ffmpeg", "x264", "x265", "zstd", "xz", "gzip", "bzip2", "tar", "7z",
    "rsync", "dd", "apt", "dpkg", "javac", "go",
];

pub fn is_finite_job(name: &str, extra: &[String]) -> bool {
    FINITE_JOBS.contains(&name) || extra.iter().any(|e| e == name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    PowerLimitedJob,
    Busy,
    HeavyDisk,
    IdleMemory,
    RestartLoop,
}

#[derive(Debug, Default)]
pub struct Observed<'a> {
    pub pid: u32,
    pub cpu_percent: f64,
    /// `None` means not observable. A rule that needs it stays silent.
    pub io_bytes_per_s: Option<f64>,
    pub private_bytes: Option<u64>,
    /// Share of dynamic package energy (`cputime-v1`), if energy was available.
    pub energy_share: Option<f64>,
    pub regime: Option<Regime>,
    pub finite_job: bool,
    pub verified: Option<&'a Effect>,
    pub predicted: Option<&'a Effect>,
}

#[derive(Debug, Clone)]
pub struct Advice {
    pub rule: Rule,
    pub text: String,
    /// Where the claim comes from, in words.
    pub evidence: String,
    /// For ranking: measured saving first, then predicted, then energy share, then CPU.
    pub rank: (u8, f64),
}

fn age(seconds: u64) -> String {
    match seconds {
        s if s < 3600 => "under an hour ago".into(),
        s if s < 2 * 86_400 => format!("{} hours ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

/// Results are stored per program name, so say that the number comes from an earlier process.
fn interval(e: &Effect) -> String {
    let x = e.estimate;
    format!(
        "{:.2} W (95% interval {:.2} to {:.2}), measured {} on an earlier process with this name",
        x.saving_w,
        x.lo_w,
        x.hi_w,
        age(crate::store::now().saturating_sub(e.measured_at))
    )
}

fn busy_evidence(o: &Observed) -> (String, (u8, f64)) {
    let mut parts = Vec::new();
    let rank = if let Some(v) = o.verified {
        parts.push(format!(
            "measured saving {} with avowatt verify",
            interval(v)
        ));
        (3, v.estimate.saving_w)
    } else if let Some(p) = o.predicted {
        parts.push(format!(
            "predicted saving {} from lock-in, not verified",
            interval(p)
        ));
        (2, p.estimate.saving_w)
    } else {
        parts.push(format!(
            "saving not measured: sudo avowatt verify --pid {}",
            o.pid
        ));
        match o.energy_share {
            Some(s) => (1, s),
            None => (0, o.cpu_percent),
        }
    };
    if let Some(s) = o.energy_share {
        parts.push(format!(
            "{:.0}% of CPU package energy by CPU-time share (estimate)",
            s * 100.0
        ));
    }
    (parts.join("; "), rank)
}

pub fn advise(o: &Observed) -> Vec<Advice> {
    let mut out = Vec::new();
    if o.cpu_percent >= BUSY_CPU_PERCENT {
        if o.finite_job && o.regime == Some(Regime::Binding) {
            out.push(Advice {
                rule: Rule::PowerLimitedJob,
                text: format!(
                    "used {:.0}% of one CPU while the CPU was at its power limit. It is a job that finishes on its own, so pausing it will likely not save energy, only delay it. Let it finish, or lower the power limit instead.",
                    o.cpu_percent
                ),
                evidence: "power-limit rule from avowatt's hypothesis H1/H2, not yet tested on this machine".into(),
                rank: (0, o.cpu_percent),
            });
        } else {
            let (evidence, rank) = busy_evidence(o);
            let what = if o.finite_job {
                "It is a job that finishes on its own: pausing it delays the work and may not save energy overall."
            } else {
                "If you don't need it now, pause or close it."
            };
            out.push(Advice {
                rule: Rule::Busy,
                text: format!("used {:.0}% of one CPU. {what}", o.cpu_percent),
                evidence,
                rank,
            });
        }
    }
    if let Some(io) = o.io_bytes_per_s {
        if io >= HEAVY_IO_BYTES_PER_S {
            out.push(Advice {
                rule: Rule::HeavyDisk,
                text: format!(
                    "moved {:.0} MB/s to or from disk. Consider running it when you're not using the machine.",
                    io / 1e6
                ),
                evidence: "read from /proc/<pid>/io".into(),
                rank: (0, io / 1e6),
            });
        }
        if let Some(private) = o.private_bytes
            && private >= LARGE_MEMORY_BYTES
            && o.cpu_percent < IDLE_CPU_PERCENT
            && io == 0.0
        {
            out.push(Advice {
                rule: Rule::IdleMemory,
                text: format!(
                    "was idle but privately holds {:.0} MB. Closing it may free up to that much.",
                    private as f64 / 1e6
                ),
                evidence: "private memory (USS) from /proc/<pid>/smaps_rollup".into(),
                rank: (0, private as f64 / 1e6),
            });
        }
    }
    out
}

/// One program name started again and again within the window.
pub fn restart_loop(starts: usize, seconds: f64) -> Option<Advice> {
    (starts >= CHURN_STARTS).then(|| Advice {
        rule: Rule::RestartLoop,
        text: format!(
            "was started {starts} times in {seconds:.0}s. If something keeps restarting it, check its logs; each start costs CPU time."
        ),
        evidence: "new processes seen in /proc (possible restart loop; short commands from scripts also count)".into(),
        rank: (0, starts as f64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::Estimate;
    use crate::store::{Method, PowerSource};

    fn effect(method: Method, saving: f64) -> Effect {
        Effect {
            name: "x".into(),
            method,
            action: "pause".into(),
            estimate: Estimate {
                saving_w: saving,
                lo_w: saving - 0.5,
                hi_w: saving + 0.5,
                n: 12,
            },
            power_source: PowerSource::Ac,
            measured_at: 1,
        }
    }

    #[test]
    fn busy_process_without_measurement_says_so() {
        let a = advise(&Observed {
            cpu_percent: 90.0,
            pid: 7,
            ..Default::default()
        });
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].rule, Rule::Busy);
        assert!(a[0].evidence.contains("not measured") && a[0].evidence.contains("--pid 7"));
    }

    #[test]
    fn verified_beats_predicted_beats_share() {
        let (v, p) = (effect(Method::Verify, 1.0), effect(Method::Lockin, 9.0));
        let base = Observed {
            cpu_percent: 90.0,
            energy_share: Some(0.5),
            ..Default::default()
        };
        let verified = advise(&Observed {
            verified: Some(&v),
            predicted: Some(&p),
            ..base
        });
        let predicted = advise(&Observed {
            predicted: Some(&p),
            cpu_percent: 90.0,
            energy_share: Some(0.5),
            ..Default::default()
        });
        let share = advise(&Observed {
            cpu_percent: 90.0,
            energy_share: Some(0.5),
            ..Default::default()
        });
        assert!(verified[0].evidence.contains("measured saving 1.00 W"));
        assert!(predicted[0].evidence.contains("not verified"));
        assert!(share[0].evidence.contains("50% of CPU package energy"));
        assert!(verified[0].rank > predicted[0].rank && predicted[0].rank > share[0].rank);
    }

    #[test]
    fn finite_job_at_power_limit_is_not_told_to_pause() {
        let o = Observed {
            cpu_percent: 95.0,
            finite_job: true,
            regime: Some(Regime::Binding),
            ..Default::default()
        };
        let a = advise(&o);
        assert_eq!(a[0].rule, Rule::PowerLimitedJob);
        assert!(a[0].text.contains("Let it finish"));
        let o = Observed {
            regime: Some(Regime::Headroom),
            ..o
        };
        assert_eq!(advise(&o)[0].rule, Rule::Busy);
        assert!(advise(&o)[0].text.contains("delays the work"));
    }

    #[test]
    fn stored_results_say_when_and_on_what() {
        assert_eq!(age(10), "under an hour ago");
        assert_eq!(age(7200), "2 hours ago");
        assert_eq!(age(3 * 86_400), "3 days ago");
        let v = effect(Method::Verify, 2.0);
        let a = advise(&Observed {
            cpu_percent: 90.0,
            verified: Some(&v),
            ..Default::default()
        });
        assert!(
            a[0].evidence
                .contains("on an earlier process with this name")
        );
    }

    #[test]
    fn idle_memory_holder_is_flagged() {
        let o = Observed {
            cpu_percent: 0.1,
            io_bytes_per_s: Some(0.0),
            private_bytes: Some(600_000_000),
            ..Default::default()
        };
        assert!(advise(&o)[0].text.contains("600 MB"));
    }

    #[test]
    fn missing_evidence_keeps_rules_silent() {
        let o = Observed {
            io_bytes_per_s: None,
            private_bytes: Some(900_000_000),
            ..Default::default()
        };
        assert!(advise(&o).is_empty());
        let o = Observed {
            io_bytes_per_s: Some(0.0),
            private_bytes: None,
            ..Default::default()
        };
        assert!(advise(&o).is_empty());
    }

    #[test]
    fn restart_loop_threshold() {
        assert!(restart_loop(CHURN_STARTS - 1, 15.0).is_none());
        assert!(
            restart_loop(CHURN_STARTS, 15.0)
                .unwrap()
                .text
                .contains("5 times in 15s")
        );
    }

    #[test]
    fn finite_job_list_and_override() {
        assert!(is_finite_job("rustc", &[]));
        assert!(!is_finite_job("firefox", &[]));
        assert!(is_finite_job("myjob", &["myjob".into()]));
    }
}
