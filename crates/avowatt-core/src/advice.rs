//! Recommendations. Each one states its evidence; a rule whose evidence is missing stays silent.

use crate::limits::Regime;
use crate::sampler::sanitize;
use crate::store::Effect;

pub const LARGE_MEMORY_BYTES: u64 = 200_000_000;
const BUSY_CPU_PERCENT: f64 = 50.0;
const IDLE_CPU_PERCENT: f64 = 0.5;
const HEAVY_IO_BYTES_PER_S: f64 = 10_000_000.0;
/// Starts of one program name within the window that suggest a restart loop.
pub const CHURN_STARTS: usize = 5;
/// Wakeups per second that make a mostly idle process worth a mention. Intel's PowerTOP primer
/// cites a whole idle desktop at about 3 a second, so this is a deliberately high bar: only
/// clear cases are named, and the advice is labelled a heuristic.
pub const FREQUENT_WAKEUPS_PER_S: f64 = 100.0;
/// The wakeup rule is about mostly idle processes; a busier one is covered by the CPU rules.
const WAKER_MAX_CPU_PERCENT: f64 = 10.0;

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
    FrequentWakeups,
    RestartLoop,
}

#[derive(Debug, Default)]
pub struct Observed<'a> {
    pub pid: u32,
    pub cpu_percent: f64,
    /// `None` means not observable. A rule that needs it stays silent.
    pub io_bytes_per_s: Option<f64>,
    pub private_bytes: Option<u64>,
    /// How often the process woke up over the measuring window, if it was measured.
    pub wakeups_per_s: Option<f64>,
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

/// First part of the rank of advice backed by a measured saving whose interval clears zero.
pub const MEASURED: u8 = 3;

fn age(seconds: u64) -> String {
    match seconds {
        s if s < 3600 => "under an hour ago".into(),
        s if s < 2 * 86_400 => format!("{} hours ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

/// The stored action is sanitized because others may be able to write the results file.
/// Results are stored per program name, not per process, so say so: it may have been an earlier one.
fn interval(e: &Effect) -> String {
    let x = e.estimate;
    format!(
        "{:.2} W (95% interval {:.2} to {:.2}) by {}, {} on a process with this name",
        x.saving_w,
        x.lo_w,
        x.hi_w,
        match e.action.as_str() {
            "pause" => "pausing it".to_string(),
            other => other.strip_prefix("limit to ").map_or_else(
                || sanitize(other),
                |rest| format!("limiting it to {}", sanitize(rest))
            ),
        },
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
        // Only a saving that is clearly above zero is a reason to act.
        if v.estimate.lo_w > 0.0 {
            (MEASURED, v.estimate.saving_w)
        } else {
            (0, o.cpu_percent)
        }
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
                    "used {:.0}% of one CPU while the CPU was at its power limit. It finishes on its own, so pausing it will likely only delay it, not save energy. Let it finish, or lower the power limit.",
                    o.cpu_percent
                ),
                evidence: "power-limit rule from avowatt's hypothesis H1/H2, not yet tested on this machine".into(),
                rank: (0, o.cpu_percent),
            });
        } else {
            let (evidence, rank) = busy_evidence(o);
            let what = if o.finite_job {
                "It is a job that finishes on its own: pausing it delays the work and may not save energy overall."
            } else if o.verified.is_some_and(|v| v.estimate.lo_w <= 0.0) {
                "But pausing or limiting it showed no clear saving when it was measured."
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
    if let Some(w) = o.wakeups_per_s
        && w >= FREQUENT_WAKEUPS_PER_S
        && o.cpu_percent < WAKER_MAX_CPU_PERCENT
    {
        out.push(Advice {
            rule: Rule::FrequentWakeups,
            text: format!(
                "woke up about {w:.0} times a second while using only {:.1}% of one CPU. Each wakeup keeps the CPU from sleeping deeply, so see if it can wait longer between checks.",
                o.cpu_percent
            ),
            evidence: "voluntary context switches from /proc/<pid>/task/*/status (a heuristic: avowatt cannot measure what wakeups cost)".into(),
            rank: (0, w),
        });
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
    fn evidence_names_the_action_that_was_measured() {
        let mut limited = effect(Method::Verify, 2.0);
        limited.action = "limit to 50% of a CPU".into();
        let evidence = |e: &Effect| {
            advise(&Observed {
                cpu_percent: 90.0,
                verified: Some(e),
                ..Default::default()
            })[0]
                .evidence
                .clone()
        };
        assert!(evidence(&effect(Method::Verify, 2.0)).contains("by pausing it,"));
        let text = evidence(&limited);
        assert!(text.contains("by limiting it to 50% of a CPU,"), "{text}");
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
        assert!(a[0].evidence.contains("on a process with this name"));
    }

    #[test]
    fn frequent_waker_is_flagged_only_when_measured_and_not_busy() {
        let waker = |w, cpu| {
            advise(&Observed {
                wakeups_per_s: w,
                cpu_percent: cpu,
                ..Default::default()
            })
        };
        let a = waker(Some(450.0), 2.0);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].rule, Rule::FrequentWakeups);
        assert!(a[0].text.contains("450 times a second") && a[0].evidence.contains("heuristic"));
        assert!(waker(Some(99.0), 2.0).is_empty(), "below the threshold");
        assert!(waker(None, 2.0).is_empty(), "not measured stays silent");
        for cpu in [10.0, 45.0, 90.0] {
            let busier = waker(Some(450.0), cpu);
            assert!(
                busier.iter().all(|a| a.rule != Rule::FrequentWakeups),
                "{cpu}%"
            );
        }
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
