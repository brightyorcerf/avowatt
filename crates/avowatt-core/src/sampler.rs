use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::accounting::{self, Split};
use crate::advice::{self, Advice, Observed};
use crate::limits::{self, Regime};
use crate::procfs::{self, CpuTotals, ProcSample};
use crate::rapl::{self, Domain};
use crate::store::{self, Effect, Method, PowerSource};
use crate::sys;

/// Above this a reading is a counter reset (for example after suspend), not real power.
const MAX_PLAUSIBLE_WATTS: f64 = 2000.0;
/// More suspended time than this inside one interval makes it a suspend interval.
const SUSPEND_GAP_S: f64 = 0.5;
/// An interval longer than this (avowatt was stopped, or the machine stalled) is not used.
const TOO_LONG_S: f64 = 30.0;

type Identity = (u32, u64);

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnergyStatus {
    Available,
    NoPermission,
    NoSensor,
}

/// Only `Normal` intervals feed rates and energy.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interval {
    Normal,
    Suspended,
    TooLong,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Floor {
    pub watts: f64,
    /// From `avowatt calibrate`; otherwise the lowest power seen this session.
    pub calibrated: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcDelta {
    pub id: Identity,
    pub comm: String,
    pub kernel_thread: bool,
    pub ticks: u64,
    pub rss_bytes: u64,
    pub io_bytes: Option<u64>,
}

/// What happened between two consecutive samples.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Tick {
    pub class: Interval,
    pub seconds: f64,
    pub task_ticks: u64,
    pub irq_ticks: u64,
    pub joules: Option<f64>,
    pub processes: Vec<ProcDelta>,
    /// Names of user processes that appeared during this interval.
    pub started: Vec<String>,
}

pub struct Sampler {
    proc_root: PathBuf,
    powercap_root: PathBuf,
    domains: Vec<Domain>,
    energy: Option<Vec<u64>>,
    previous: HashMap<Identity, ProcSample>,
    cpu: CpuTotals,
    clock: Instant,
    clocks: (Duration, Duration),
    session_floor_w: Option<f64>,
    calibrated_floor_w: Option<f64>,
    page: u64,
    hz: f64,
    effects: Vec<Effect>,
    finite_jobs: Vec<String>,
    wakeups: VecDeque<WakeSnapshot>,
    ticks: usize,
}

/// Voluntary context switches of every user process at one moment.
struct WakeSnapshot {
    at: Instant,
    switches: HashMap<Identity, u64>,
}

/// Reading every thread's status costs milliseconds, so take a snapshot only every few ticks.
const WAKE_SNAPSHOT_EVERY: usize = 5;
const WAKE_SNAPSHOTS_KEPT: usize = 8;
/// Shorter spans give rates too noisy to name a process by.
const WAKE_MIN_SPAN_S: f64 = 10.0;
const MAX_WAKEUP_ADVICE: usize = 3;

fn read_energy(domains: &[Domain]) -> Option<Vec<u64>> {
    if domains.is_empty() {
        return None;
    }
    domains.iter().map(|d| d.read_uj().ok()).collect()
}

fn read_processes(root: &Path) -> HashMap<Identity, ProcSample> {
    procfs::sample_all(root)
        .into_iter()
        .map(|p| ((p.pid, p.start_time), p))
        .collect()
}

fn wake_snapshot(root: &Path, processes: &HashMap<Identity, ProcSample>) -> WakeSnapshot {
    WakeSnapshot {
        at: Instant::now(),
        switches: processes
            .iter()
            .filter(|(_, p)| !p.kernel_thread)
            .filter_map(|(&(pid, start), _)| {
                Some(((pid, start), procfs::voluntary_switches(root, pid, start)?))
            })
            .collect(),
    }
}

fn read_cpu(root: &Path) -> CpuTotals {
    fs::read_to_string(root.join("stat"))
        .ok()
        .and_then(|s| procfs::parse_cpu_totals(&s))
        .unwrap_or_default()
}

impl Sampler {
    pub fn new(proc_root: &Path, powercap_root: &Path) -> Self {
        let domains = rapl::packages(powercap_root);
        let source = PowerSource::detect(Path::new("/sys/class/power_supply"));
        let state = store::dir();
        let previous = read_processes(proc_root);
        let first = wake_snapshot(proc_root, &previous);
        Sampler {
            proc_root: proc_root.to_path_buf(),
            powercap_root: powercap_root.to_path_buf(),
            energy: read_energy(&domains),
            domains,
            previous,
            cpu: read_cpu(proc_root),
            clock: Instant::now(),
            clocks: sys::boot_and_monotonic(),
            session_floor_w: None,
            calibrated_floor_w: store::load_floors(&state).get(source),
            page: sys::page_size(),
            hz: sys::clock_ticks_per_second(),
            effects: store::load_effects(&state),
            finite_jobs: Vec::new(),
            wakeups: VecDeque::from([first]),
            ticks: 0,
        }
    }

    /// Extra program names to treat as jobs that finish on their own.
    pub fn set_finite_jobs(&mut self, names: Vec<String>) {
        self.finite_jobs = names;
    }

    pub fn energy_status(&self) -> EnergyStatus {
        match (self.domains.is_empty(), &self.energy) {
            (true, _) => EnergyStatus::NoSensor,
            (_, None) => EnergyStatus::NoPermission,
            _ => EnergyStatus::Available,
        }
    }

    /// The calibrated floor, else the lowest power seen so far. The session minimum is at or
    /// above the true idle floor, so processes are under-charged rather than over-charged.
    pub fn floor(&self) -> Option<Floor> {
        match (self.calibrated_floor_w, self.session_floor_w) {
            (Some(watts), _) => Some(Floor {
                watts,
                calibrated: true,
            }),
            (None, Some(watts)) => Some(Floor {
                watts,
                calibrated: false,
            }),
            _ => None,
        }
    }

    pub fn tick(&mut self) -> Tick {
        let current = read_processes(&self.proc_root);
        let cpu = read_cpu(&self.proc_root);
        let energy = read_energy(&self.domains);
        let seconds = self.clock.elapsed().as_secs_f64();
        self.clock = Instant::now();
        let clocks = sys::boot_and_monotonic();
        let suspended = clocks.0.saturating_sub(self.clocks.0).as_secs_f64()
            - clocks.1.saturating_sub(self.clocks.1).as_secs_f64();
        self.clocks = clocks;
        let class = if suspended > SUSPEND_GAP_S {
            Interval::Suspended
        } else if seconds > TOO_LONG_S {
            Interval::TooLong
        } else {
            Interval::Normal
        };

        let joules = match (&self.energy, &energy) {
            (Some(before), Some(after)) => Some(
                self.domains
                    .iter()
                    .zip(before.iter().zip(after))
                    .map(|(d, (&a, &b))| d.delta_joules(a, b))
                    .sum::<f64>(),
            )
            .filter(|j| j / seconds < MAX_PLAUSIBLE_WATTS && class == Interval::Normal),
            _ => None,
        };
        if let Some(j) = joules {
            let w = j / seconds;
            self.session_floor_w = Some(self.session_floor_w.map_or(w, |f| f.min(w)));
        }

        let started = current
            .iter()
            .filter(|(id, p)| !p.kernel_thread && !self.previous.contains_key(id))
            .map(|(_, p)| p.comm.clone())
            .collect();
        let processes = current
            .iter()
            .filter_map(|(id, p)| {
                let old = self.previous.get(id)?;
                Some(ProcDelta {
                    id: *id,
                    comm: p.comm.clone(),
                    kernel_thread: p.kernel_thread,
                    ticks: p.cpu_ticks.saturating_sub(old.cpu_ticks),
                    rss_bytes: p.rss_pages.unwrap_or(0) * self.page,
                    io_bytes: p
                        .io_bytes
                        .zip(old.io_bytes)
                        .map(|((r1, w1), (r0, w0))| r1.saturating_sub(r0) + w1.saturating_sub(w0)),
                })
            })
            .collect();
        let tick = Tick {
            class,
            seconds,
            task_ticks: cpu.task_ticks.saturating_sub(self.cpu.task_ticks),
            irq_ticks: cpu.irq_ticks.saturating_sub(self.cpu.irq_ticks),
            joules,
            processes,
            started,
        };
        self.ticks += 1;
        if self.ticks.is_multiple_of(WAKE_SNAPSHOT_EVERY) {
            self.wakeups
                .push_back(wake_snapshot(&self.proc_root, &current));
            if self.wakeups.len() > WAKE_SNAPSHOTS_KEPT {
                self.wakeups.pop_front();
            }
        }
        self.previous = current;
        self.cpu = cpu;
        self.energy = energy;
        tick
    }

    /// Wakeups per second for one process between the oldest and newest snapshot that both saw
    /// it. `None` if there are not yet two snapshots far enough apart.
    fn wakeups_per_s(&self, id: Identity) -> Option<f64> {
        let (old, new) = (
            self.wakeups.iter().find(|s| s.switches.contains_key(&id))?,
            self.wakeups
                .iter()
                .rev()
                .find(|s| s.switches.contains_key(&id))?,
        );
        let span = new.at.duration_since(old.at).as_secs_f64();
        (span >= WAKE_MIN_SPAN_S)
            .then(|| new.switches[&id].saturating_sub(old.switches[&id]) as f64 / span)
    }

    /// Clock ticks per second, which `Tick` CPU counts are in.
    pub fn hz(&self) -> f64 {
        self.hz
    }

    pub fn summarize<'a>(&self, ticks: impl IntoIterator<Item = &'a Tick>) -> Summary {
        let mut s = summarize(ticks, self.floor(), self.hz);
        s.pl1_w = limits::effective_pl1(&limits::read(&self.powercap_root));
        s.regime = limits::regime(s.mean_power_w(), s.pl1_w);
        s
    }

    pub fn advice(&self, summary: &Summary) -> Vec<Recommendation> {
        let me = std::process::id();
        let dynamic = summary.energy.as_ref().map(|e| e.measured_j - e.baseline_j);
        let mut out = Vec::new();
        for r in summary
            .rows
            .iter()
            .filter(|r| !r.kernel_thread && r.pid != me)
        {
            let private_bytes = (r.rss_bytes >= advice::LARGE_MEMORY_BYTES)
                .then(|| procfs::private_bytes(&self.proc_root, r.pid, r.start_time))
                .flatten();
            let observed = Observed {
                pid: r.pid,
                cpu_percent: r.cpu_percent,
                io_bytes_per_s: r.io_bytes_per_s,
                private_bytes,
                wakeups_per_s: self.wakeups_per_s((r.pid, r.start_time)),
                energy_share: r
                    .energy_j
                    .zip(dynamic)
                    .filter(|&(_, d)| d > 0.0)
                    .map(|(j, d)| j / d),
                regime: Some(summary.regime),
                finite_job: advice::is_finite_job(&r.raw_name, &self.finite_jobs),
                verified: store::best_effect(&self.effects, &r.raw_name, Method::Verify),
                predicted: store::best_effect(&self.effects, &r.raw_name, Method::Lockin),
            };
            out.extend(
                advice::advise(&observed)
                    .into_iter()
                    .map(|advice| Recommendation {
                        pid: Some(r.pid),
                        name: r.name.clone(),
                        advice,
                    }),
            );
        }
        for (name, starts) in &summary.starts {
            if let Some(advice) = advice::restart_loop(*starts, summary.seconds) {
                out.push(Recommendation {
                    pid: None,
                    name: sanitize(name),
                    advice,
                });
            }
        }
        out.sort_by(|a, b| {
            (a.advice.rule, b.advice.rank.0)
                .cmp(&(b.advice.rule, a.advice.rank.0))
                .then(b.advice.rank.1.total_cmp(&a.advice.rank.1))
        });
        // A busy machine has many chatty processes; name only the worst few.
        let mut wakers = 0;
        out.retain(|r| {
            let waker = r.advice.rule == advice::Rule::FrequentWakeups;
            wakers += usize::from(waker);
            !waker || wakers <= MAX_WAKEUP_ADVICE
        });
        out
    }
}

#[derive(Debug, Clone)]
pub struct Recommendation {
    /// `None` for advice about a program name rather than one process.
    pub pid: Option<u32>,
    pub name: String,
    pub advice: Advice,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub pid: u32,
    pub start_time: u64,
    /// Already safe to print.
    pub name: String,
    /// As the kernel reports it. Untrusted: compare with it, never print it.
    pub raw_name: String,
    pub kernel_thread: bool,
    pub cpu_percent: f64,
    pub rss_bytes: u64,
    pub io_bytes_per_s: Option<f64>,
    pub energy_j: Option<f64>,
}

#[derive(Debug, Default)]
pub struct Summary {
    pub seconds: f64,
    pub rows: Vec<Row>,
    pub energy: Option<Split>,
    pub floor: Option<Floor>,
    pub pl1_w: Option<f64>,
    pub regime: Regime,
    /// Program names started at least twice in the window, with their counts.
    pub starts: Vec<(String, usize)>,
    /// Intervals left out because of suspend or stalls.
    pub skipped_intervals: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sort {
    Cpu,
    Memory,
    Io,
    Energy,
}

impl Summary {
    pub fn sort(&mut self, by: Sort) {
        self.rows.sort_by(|a, b| {
            let order = match by {
                Sort::Cpu => b.cpu_percent.total_cmp(&a.cpu_percent),
                Sort::Energy => {
                    let e = |r: &Row| r.energy_j.unwrap_or(-1.0);
                    e(b).total_cmp(&e(a))
                        .then(b.cpu_percent.total_cmp(&a.cpu_percent))
                }
                Sort::Memory => b.rss_bytes.cmp(&a.rss_bytes),
                Sort::Io => {
                    let io = |r: &Row| r.io_bytes_per_s.unwrap_or(-1.0);
                    io(b).total_cmp(&io(a))
                }
            };
            order.then(a.pid.cmp(&b.pid))
        });
    }

    pub fn mean_power_w(&self) -> Option<f64> {
        self.energy
            .as_ref()
            .filter(|_| self.seconds > 0.0)
            .map(|e| e.measured_j / self.seconds)
    }

    /// Kernel threads merged into one row, as `top`-style views show them.
    pub fn collapse_kernel_threads(&mut self) {
        let (kernel, mut rows): (Vec<Row>, Vec<Row>) =
            self.rows.drain(..).partition(|r| r.kernel_thread);
        if !kernel.is_empty() {
            rows.push(Row {
                pid: 0,
                start_time: 0,
                name: format!("[{} kernel threads]", kernel.len()),
                raw_name: String::new(),
                kernel_thread: true,
                cpu_percent: kernel.iter().map(|r| r.cpu_percent).sum(),
                rss_bytes: 0,
                io_bytes_per_s: Some(kernel.iter().filter_map(|r| r.io_bytes_per_s).sum()),
                energy_j: kernel.iter().map(|r| r.energy_j).sum(),
            });
        }
        self.rows = rows;
    }

    pub fn io_visible(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.io_bytes_per_s.is_some())
            .count()
    }
}

/// Process names are untrusted: keep escape sequences away from the terminal.
pub fn sanitize(s: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars()
        .map(|c| if c.is_control() || bidi(c) { '?' } else { c })
        .collect()
}

/// Summarizes ticks recorded earlier, with the floor and power limit recorded with them.
pub fn summarize_recorded<'a>(
    ticks: impl IntoIterator<Item = &'a Tick>,
    floor: Option<Floor>,
    pl1_w: Option<f64>,
    hz: f64,
) -> Summary {
    let mut s = summarize(ticks, floor, hz);
    s.pl1_w = pl1_w;
    s.regime = limits::regime(s.mean_power_w(), s.pl1_w);
    s
}

fn summarize<'a>(
    ticks: impl IntoIterator<Item = &'a Tick>,
    floor: Option<Floor>,
    hz: f64,
) -> Summary {
    let mut merged: HashMap<Identity, ProcDelta> = HashMap::new();
    let mut starts: HashMap<&str, usize> = HashMap::new();
    let (mut seconds, mut task, mut irq, mut skipped) = (0.0, 0, 0, 0);
    let mut joules = Some(0.0);
    for t in ticks {
        if t.class != Interval::Normal {
            skipped += 1;
            continue;
        }
        for name in &t.started {
            *starts.entry(name).or_default() += 1;
        }
        seconds += t.seconds;
        task += t.task_ticks;
        irq += t.irq_ticks;
        joules = joules.zip(t.joules).map(|(a, b)| a + b);
        for p in &t.processes {
            merged
                .entry(p.id)
                .and_modify(|m| {
                    m.comm.clone_from(&p.comm);
                    m.ticks += p.ticks;
                    m.rss_bytes = p.rss_bytes;
                    m.io_bytes = m.io_bytes.zip(p.io_bytes).map(|(a, b)| a + b);
                })
                .or_insert_with(|| p.clone());
        }
    }
    if seconds == 0.0 {
        return Summary {
            skipped_intervals: skipped,
            ..Summary::default()
        };
    }
    let floor_w = floor.map_or(0.0, |f| f.watts);
    let me = std::process::id();
    let list: Vec<ProcDelta> = merged.into_values().collect();
    let process_ticks: Vec<u64> = list.iter().map(|p| p.ticks).collect();
    let energy = joules.map(|j| accounting::split(j, floor_w, seconds, task, irq, &process_ticks));
    let rows = list
        .into_iter()
        .enumerate()
        .map(|(i, p)| Row {
            pid: p.id.0,
            start_time: p.id.1,
            name: if p.id.0 == me {
                format!("{} (self)", sanitize(&p.comm))
            } else {
                sanitize(&p.comm)
            },
            raw_name: p.comm,
            kernel_thread: p.kernel_thread,
            cpu_percent: p.ticks as f64 / hz / seconds * 100.0,
            rss_bytes: p.rss_bytes,
            io_bytes_per_s: p.io_bytes.map(|b| b as f64 / seconds),
            energy_j: energy.as_ref().map(|s| s.process_j[i]),
        })
        .collect();
    let mut starts: Vec<(String, usize)> = starts
        .into_iter()
        .filter(|&(_, n)| n >= 2)
        .map(|(k, n)| (k.to_string(), n))
        .collect();
    starts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Summary {
        seconds,
        rows,
        energy,
        floor,
        starts,
        skipped_intervals: skipped,
        ..Summary::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_delta(pid: u32, start: u64, ticks: u64, io: Option<u64>) -> ProcDelta {
        ProcDelta {
            id: (pid, start),
            comm: format!("p{pid}"),
            kernel_thread: false,
            ticks,
            rss_bytes: pid as u64,
            io_bytes: io,
        }
    }

    fn tick(joules: Option<f64>, processes: Vec<ProcDelta>) -> Tick {
        Tick {
            class: Interval::Normal,
            seconds: 1.0,
            task_ticks: 100,
            irq_ticks: 0,
            joules,
            processes,
            started: vec![],
        }
    }

    #[test]
    fn wakeup_rate_needs_two_snapshots_far_enough_apart() {
        let mut sampler = Sampler::new(Path::new("/proc"), Path::new("/nonexistent"));
        let id = (7, 70);
        let now = Instant::now();
        let at = |secs: u64, n: u64| WakeSnapshot {
            at: now - Duration::from_secs(30 - secs),
            switches: HashMap::from([(id, n), ((8, 80), 5)]),
        };
        sampler.wakeups = VecDeque::from([at(0, 100)]);
        assert_eq!(
            sampler.wakeups_per_s(id),
            None,
            "one snapshot is not a rate"
        );
        sampler.wakeups = VecDeque::from([at(0, 100), at(5, 600)]);
        assert_eq!(sampler.wakeups_per_s(id), None, "5 s is too short");
        sampler.wakeups = VecDeque::from([at(0, 100), at(10, 1100), at(20, 3100)]);
        assert_eq!(sampler.wakeups_per_s(id), Some(150.0));
        assert_eq!(sampler.wakeups_per_s((9, 90)), None, "never seen");
        // A process that appeared later is measured from its first snapshot.
        let late = WakeSnapshot {
            at: now - Duration::from_secs(5),
            switches: HashMap::from([((9, 90), 10)]),
        };
        sampler.wakeups.push_back(late);
        assert_eq!(
            sampler.wakeups_per_s((9, 90)),
            None,
            "only one snapshot of it"
        );
    }

    #[test]
    fn merges_ticks_per_identity() {
        let a = tick(Some(5.0), vec![proc_delta(1, 10, 50, Some(100))]);
        let b = tick(
            Some(7.0),
            vec![proc_delta(1, 10, 30, Some(20)), proc_delta(1, 99, 5, None)],
        );
        let mut s = summarize(
            [&a, &b],
            Some(Floor {
                watts: 1.0,
                calibrated: false,
            }),
            100.0,
        );
        s.sort(Sort::Cpu);
        assert_eq!(s.rows.len(), 2, "a reused pid is a different process");
        assert!((s.rows[0].cpu_percent - 40.0).abs() < 1e-9);
        assert_eq!(s.rows[0].io_bytes_per_s, Some(60.0));
        assert!((s.rows[0].energy_j.unwrap() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn one_missing_energy_reading_hides_energy() {
        let s = summarize([&tick(Some(5.0), vec![]), &tick(None, vec![])], None, 100.0);
        assert!(s.energy.is_none());
        assert_eq!(s.mean_power_w(), None);
    }

    #[test]
    fn unreadable_io_sorts_last() {
        let t = tick(
            None,
            vec![proc_delta(1, 1, 0, None), proc_delta(2, 1, 0, Some(0))],
        );
        let mut s = summarize([&t], None, 100.0);
        s.sort(Sort::Io);
        assert_eq!(s.rows[0].pid, 2);
        assert_eq!(s.io_visible(), 1);
    }

    #[test]
    fn suspend_intervals_are_left_out() {
        let mut bad = tick(Some(500.0), vec![proc_delta(1, 1, 90, None)]);
        bad.class = Interval::Suspended;
        let s = summarize(
            [&tick(Some(5.0), vec![proc_delta(1, 1, 10, None)]), &bad],
            None,
            100.0,
        );
        assert_eq!((s.seconds, s.skipped_intervals), (1.0, 1));
        assert!((s.rows[0].cpu_percent - 10.0).abs() < 1e-9);
        assert_eq!(s.energy.unwrap().measured_j, 5.0);
    }

    #[test]
    fn counts_repeated_starts_per_name() {
        let mut a = tick(None, vec![]);
        a.started = vec!["crashy".into(), "crashy".into(), "once".into()];
        let mut b = tick(None, vec![]);
        b.started = vec!["crashy".into()];
        let s = summarize([&a, &b], None, 100.0);
        assert_eq!(s.starts, vec![("crashy".to_string(), 3)]);
    }

    #[test]
    fn kernel_threads_collapse_into_one_row() {
        let mut k1 = proc_delta(5, 1, 10, Some(4));
        k1.kernel_thread = true;
        let mut k2 = proc_delta(6, 1, 20, None);
        k2.kernel_thread = true;
        let t = tick(Some(10.0), vec![k1, k2, proc_delta(7, 1, 30, Some(1))]);
        let mut s = summarize([&t], None, 100.0);
        s.collapse_kernel_threads();
        assert_eq!(s.rows.len(), 2);
        let k = s.rows.iter().find(|r| r.kernel_thread).unwrap();
        assert_eq!(k.name, "[2 kernel threads]");
        assert!((k.cpu_percent - 30.0).abs() < 1e-9);
        assert!((k.energy_j.unwrap() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn energy_sort_uses_energy() {
        let t = tick(
            Some(10.0),
            vec![proc_delta(1, 1, 10, None), proc_delta(2, 1, 60, None)],
        );
        let mut s = summarize([&t], None, 100.0);
        s.sort(Sort::Energy);
        assert_eq!(s.rows[0].pid, 2);
    }

    #[test]
    fn mean_power_comes_from_measured_energy() {
        let s = summarize(
            [&tick(Some(6.0), vec![]), &tick(Some(4.0), vec![])],
            None,
            100.0,
        );
        assert_eq!(s.mean_power_w(), Some(5.0));
    }

    #[test]
    fn empty_window_is_empty() {
        assert!(summarize([], None, 100.0).rows.is_empty());
    }

    #[test]
    fn names_cannot_carry_escape_sequences() {
        assert_eq!(sanitize("a\x1b]52;c;x\x07\u{202e}b\u{9b}"), "a?]52;c;x??b?");
    }

    #[test]
    fn reads_a_fake_proc_and_powercap_tree() {
        let root = std::env::temp_dir().join(format!("avowatt-test-{}", std::process::id()));
        let (proc_root, cap) = (root.join("proc"), root.join("cap"));
        let zone = cap.join("intel-rapl:0");
        fs::create_dir_all(proc_root.join("7")).unwrap();
        fs::create_dir_all(&zone).unwrap();
        let write = |ticks: u64, uj: u64| {
            let stat = format!("7 (x) S 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 5 0 0");
            fs::write(proc_root.join("7/stat"), stat).unwrap();
            fs::write(
                proc_root.join("stat"),
                format!("cpu  {ticks} 0 0 0 0 0 0 0\n"),
            )
            .unwrap();
            fs::write(zone.join("energy_uj"), uj.to_string()).unwrap();
        };
        fs::write(zone.join("name"), "package-0\n").unwrap();
        fs::write(zone.join("max_energy_range_uj"), "1000000000\n").unwrap();
        write(100, 999_990_000);
        let mut s = Sampler::new(&proc_root, &cap);
        assert_eq!(s.energy_status(), EnergyStatus::Available);
        write(130, 10_000);
        std::thread::sleep(Duration::from_millis(20));
        let t = s.tick();
        assert_eq!(t.class, Interval::Normal);
        assert_eq!((t.task_ticks, t.processes[0].ticks), (30, 30));
        assert!((t.joules.unwrap() - 0.02).abs() < 1e-9, "counter wrapped");
        assert_eq!(t.processes[0].io_bytes, None);
        fs::remove_dir_all(root).unwrap();
    }
}
