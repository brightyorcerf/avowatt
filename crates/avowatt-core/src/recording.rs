//! Recordings: samples saved to a directory, so a run can be looked at again later, on another
//! machine, or with a newer avowatt.
//!
//! A recording is a directory holding `manifest.json` (what the machine could measure, and the
//! facts needed to interpret the samples) and `ticks.jsonl` (one sample interval per line,
//! written and flushed as it happens, so a crash keeps everything up to the last second).
//! JSON lines rather than the Parquet tables in the design: no extra dependencies, and the
//! files stay readable with standard tools.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::rapl;
use crate::sampler::{EnergyStatus, Floor, Sampler, Summary, Tick};
use crate::store::PowerSource;

/// Bumped whenever a field changes meaning. Readers refuse versions they don't know.
pub const FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    pub name: String,
    pub role: String,
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub tool_version: String,
    /// Unix time the recording started.
    pub started_at: u64,
    pub kernel: String,
    /// Clock ticks per second, the unit of the CPU counts in the ticks.
    pub hz: f64,
    pub energy: EnergyStatus,
    pub power_source: PowerSource,
    pub floor: Option<Floor>,
    pub pl1_w: Option<f64>,
    pub rapl_zones: Vec<Zone>,
}

impl Manifest {
    pub fn describe(sampler: &Sampler, powercap: &Path, power_source: PowerSource) -> Manifest {
        Manifest {
            format: FORMAT,
            tool_version: env!("CARGO_PKG_VERSION").into(),
            started_at: crate::store::now(),
            kernel: fs::read_to_string("/proc/sys/kernel/osrelease")
                .map_or_else(|_| "unknown".into(), |k| k.trim().into()),
            hz: sampler.hz(),
            energy: sampler.energy_status(),
            power_source,
            floor: sampler.floor(),
            pl1_w: crate::limits::effective_pl1(&crate::limits::read(powercap)),
            rapl_zones: rapl::topology(powercap)
                .into_iter()
                .map(|z| Zone {
                    name: z.name,
                    role: z.role.describe().into(),
                    depth: z.depth,
                })
                .collect(),
        }
    }
}

pub struct Writer {
    ticks: File,
}

impl Writer {
    /// Creates `dir`, which must not exist yet: a recording is never overwritten.
    pub fn create(dir: &Path, manifest: &Manifest) -> io::Result<Writer> {
        fs::create_dir(dir)?;
        let json = serde_json::to_string_pretty(manifest).map_err(io::Error::other)?;
        fs::write(dir.join("manifest.json"), json + "\n")?;
        let ticks = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(dir.join("ticks.jsonl"))?;
        Ok(Writer { ticks })
    }

    pub fn push(&mut self, tick: &Tick) -> io::Result<()> {
        let mut line = serde_json::to_string(tick).map_err(io::Error::other)?;
        line.push('\n');
        self.ticks.write_all(line.as_bytes())
    }
}

pub struct Recording {
    pub manifest: Manifest,
    pub ticks: Vec<Tick>,
}

impl Recording {
    pub fn open(dir: &Path) -> Result<Recording, String> {
        let text = fs::read_to_string(dir.join("manifest.json"))
            .map_err(|e| format!("can't read {}: {e}", dir.join("manifest.json").display()))?;
        let format = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("format")?.as_u64());
        if format != Some(u64::from(FORMAT)) {
            return Err(format!(
                "this recording is format {}, and this avowatt reads format {FORMAT}",
                format.map_or_else(|| "unknown".into(), |f| f.to_string())
            ));
        }
        let manifest: Manifest =
            serde_json::from_str(&text).map_err(|e| format!("bad manifest: {e}"))?;
        let file = File::open(dir.join("ticks.jsonl")).map_err(|e| e.to_string())?;
        let mut ticks = Vec::new();
        for (n, line) in BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|e| e.to_string())?;
            match serde_json::from_str(&line) {
                Ok(t) => ticks.push(t),
                // A crash mid-write leaves at most one partial last line.
                Err(_) if line.trim().is_empty() => {}
                Err(e) => return Err(format!("ticks.jsonl line {}: {e}", n + 1)),
            }
        }
        Ok(Recording { manifest, ticks })
    }

    pub fn summarize(&self) -> Summary {
        crate::sampler::summarize_recorded(
            &self.ticks,
            self.manifest.floor,
            self.manifest.pl1_w,
            self.manifest.hz,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampler::{Interval, ProcDelta};

    fn tick(joules: Option<f64>) -> Tick {
        Tick {
            class: Interval::Normal,
            seconds: 1.0,
            task_ticks: 100,
            irq_ticks: 0,
            joules,
            processes: vec![ProcDelta {
                id: (42, 4200),
                comm: "render\u{1b}[2J".into(),
                kernel_thread: false,
                ticks: 50,
                rss_bytes: 1 << 20,
                io_bytes: None,
                stopped: false,
            }],
            started: vec![],
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            format: FORMAT,
            tool_version: "test".into(),
            started_at: 1,
            kernel: "6.0".into(),
            hz: 100.0,
            energy: EnergyStatus::Available,
            power_source: PowerSource::Ac,
            floor: Some(Floor {
                watts: 2.0,
                calibrated: true,
            }),
            pl1_w: Some(15.0),
            rapl_zones: vec![],
        }
    }

    #[test]
    fn a_recording_replays_to_the_same_summary() {
        let dir = std::env::temp_dir().join(format!("avowatt-rec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut w = Writer::create(&dir, &manifest()).unwrap();
        let ticks = [tick(Some(10.0)), tick(Some(12.0)), tick(None)];
        for t in &ticks {
            w.push(t).unwrap();
        }
        assert!(
            Writer::create(&dir, &manifest()).is_err(),
            "never overwrites a recording"
        );
        let r = Recording::open(&dir).unwrap();
        assert_eq!(r.manifest, manifest());
        assert_eq!(r.ticks.len(), 3);
        let replayed = r.summarize();
        let direct =
            crate::sampler::summarize_recorded(&ticks, manifest().floor, Some(15.0), 100.0);
        assert_eq!(format!("{replayed:?}"), format!("{direct:?}"));
        assert_eq!(replayed.rows[0].pid, 42);
        assert!((replayed.rows[0].cpu_percent - 50.0).abs() < 1e-9);
        assert!(
            !replayed.rows[0].name.contains('\u{1b}'),
            "names from a file are as untrusted as names from /proc"
        );

        // A newer format is refused, not misread.
        let text = fs::read_to_string(dir.join("manifest.json")).unwrap();
        fs::write(
            dir.join("manifest.json"),
            text.replace("\"format\": 1", "\"format\": 99"),
        )
        .unwrap();
        let err = Recording::open(&dir).err().unwrap();
        assert!(err.contains("format 99"), "{err}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
