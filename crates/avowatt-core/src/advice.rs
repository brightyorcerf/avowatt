pub const LARGE_MEMORY_BYTES: u64 = 200_000_000;
const BUSY_CPU_PERCENT: f64 = 50.0;
const IDLE_CPU_PERCENT: f64 = 0.5;
const HEAVY_IO_BYTES_PER_S: f64 = 10_000_000.0;

#[derive(Debug, Default)]
pub struct Observed {
    pub cpu_percent: f64,
    /// `None` means not observable. A rule that needs it stays silent.
    pub io_bytes_per_s: Option<f64>,
    pub private_bytes: Option<u64>,
}

pub fn advise(o: &Observed) -> Vec<String> {
    let mut out = Vec::new();
    if o.cpu_percent >= BUSY_CPU_PERCENT {
        out.push(format!(
            "used {:.0}% of one CPU. If you don't need it now, pause or close it. Energy saving not verified.",
            o.cpu_percent
        ));
    }
    if let Some(io) = o.io_bytes_per_s {
        if io >= HEAVY_IO_BYTES_PER_S {
            out.push(format!(
                "moved {:.0} MB/s to or from disk. Consider running it when you're not using the machine.",
                io / 1e6
            ));
        }
        if let Some(private) = o.private_bytes
            && private >= LARGE_MEMORY_BYTES
            && o.cpu_percent < IDLE_CPU_PERCENT
            && io == 0.0
        {
            out.push(format!(
                "was idle but privately holds {:.0} MB. Closing it may free up to that much.",
                private as f64 / 1e6
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_process_is_flagged() {
        let a = advise(&Observed {
            cpu_percent: 90.0,
            ..Default::default()
        });
        assert_eq!(a.len(), 1);
        assert!(a[0].contains("not verified"));
    }

    #[test]
    fn idle_memory_holder_is_flagged() {
        let o = Observed {
            cpu_percent: 0.1,
            io_bytes_per_s: Some(0.0),
            private_bytes: Some(600_000_000),
        };
        assert!(advise(&o)[0].contains("600 MB"));
    }

    #[test]
    fn missing_evidence_keeps_rules_silent() {
        let o = Observed {
            cpu_percent: 0.0,
            io_bytes_per_s: None,
            private_bytes: Some(900_000_000),
        };
        assert!(advise(&o).is_empty());
        let o = Observed {
            cpu_percent: 0.0,
            io_bytes_per_s: Some(0.0),
            private_bytes: None,
        };
        assert!(advise(&o).is_empty());
    }
}
