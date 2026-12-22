//! Measuring what an action saves: lock-in (fast predictor) and switchback (outcome).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::limits::{self, Regime};
use crate::rapl::{self, Domain};
use crate::stats::{self, Estimate, FirstStage, Rng};
use crate::sys;

/// How often the power limit and temperature are read inside a long block.
const CONDITIONS_EVERY: Duration = Duration::from_secs(1);
/// Lock-in result is usable only when the interval half-width is at most this share of the effect.
pub const LOCKIN_MAX_RATIO: f64 = 0.25;

/// What else held while power was measured. The firmware and thermald move the power limit by
/// themselves, so it is read throughout a run and not once at the end.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct Conditions {
    /// Lowest long-term power limit (PL1) seen. `None` if it was unreadable at any point.
    pub pl1_w: Option<f64>,
    /// Highest package temperature seen.
    pub temp_c: Option<f64>,
}

impl Conditions {
    fn merge(self, other: Conditions) -> Conditions {
        let both = |a: Option<f64>, b: Option<f64>, f: fn(f64, f64) -> f64| Some(f(a?, b?));
        Conditions {
            pl1_w: both(self.pl1_w, other.pl1_w, f64::min),
            temp_c: both(self.temp_c, other.temp_c, f64::max),
        }
    }
}

/// One slot (lock-in) or block (switchback), in the order it was measured.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Reading {
    pub applied: bool,
    pub watts: f64,
    /// The target's own CPU use, in CPUs. Lock-in only.
    pub target_cpus: Option<f64>,
    #[serde(flatten)]
    pub conditions: Conditions,
}

/// Mean power without the action, the lowest and highest PL1 during the run, and the regime.
/// The lowest limit decides: if the limit was binding for part of the run, the run counts as
/// power-limited.
pub fn run_regime(readings: &[Reading]) -> (Option<f64>, Option<(f64, f64)>, Regime) {
    let off: Vec<f64> = readings
        .iter()
        .filter(|r| !r.applied)
        .map(|r| r.watts)
        .collect();
    let mean = (!off.is_empty()).then(|| off.iter().sum::<f64>() / off.len() as f64);
    let limits: Option<Vec<f64>> = readings.iter().map(|r| r.conditions.pl1_w).collect();
    let range = limits.and_then(|v| {
        let low = v.iter().copied().reduce(f64::min)?;
        Some((low, v.iter().copied().reduce(f64::max)?))
    });
    (mean, range, limits::regime(mean, range.map(|r| r.0)))
}

/// Cumulative energy in joules.
pub trait Meter {
    fn joules(&mut self) -> io::Result<f64>;

    fn conditions(&mut self) -> Conditions {
        Conditions::default()
    }
}

/// Something that can be switched on (applied) and off.
pub trait Action {
    fn set(&mut self, applied: bool) -> io::Result<()>;

    /// CPU time the action's target has used so far, in seconds, if it can be known. Lock-in
    /// uses it to check that the action really changes what the target does.
    fn cpu_seconds(&mut self) -> Option<f64> {
        None
    }
}

impl Action for crate::actuator::Pause {
    fn set(&mut self, applied: bool) -> io::Result<()> {
        crate::actuator::Pause::set(self, applied)
    }

    fn cpu_seconds(&mut self) -> Option<f64> {
        crate::actuator::Pause::cpu_seconds(self)
    }
}

impl Action for crate::actuator::Throttle {
    fn set(&mut self, applied: bool) -> io::Result<()> {
        crate::actuator::Throttle::set(self, applied)
    }

    fn cpu_seconds(&mut self) -> Option<f64> {
        crate::actuator::Throttle::cpu_seconds(self)
    }
}

/// Generates the same codes but never acts: its result should cover zero.
pub struct Placebo;

impl Action for Placebo {
    fn set(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }
}

/// Sum of the package counters, with wrap handling.
pub struct PackageMeter {
    domains: Vec<Domain>,
    last: Vec<u64>,
    at: Instant,
    clocks: (Duration, Duration),
    total: f64,
    powercap: PathBuf,
    temperature: Option<PathBuf>,
}

/// The kernel's package temperature sensor, if this machine has one.
fn package_temperature() -> Option<PathBuf> {
    fs::read_dir("/sys/class/thermal").ok()?.find_map(|e| {
        let zone = e.ok()?.path();
        let kind = fs::read_to_string(zone.join("type")).ok()?;
        (kind.trim() == "x86_pkg_temp").then(|| zone.join("temp"))
    })
}

/// The same validity rule the sampler uses: no suspend, and no impossible power.
fn check_interval(suspended_s: f64, watts: f64) -> io::Result<()> {
    let problem = if suspended_s > sys::SUSPEND_GAP_S {
        "the machine was suspended during the measurement"
    } else if watts > rapl::MAX_PLAUSIBLE_WATTS {
        "the energy counter was reset"
    } else {
        return Ok(());
    };
    Err(io::Error::new(io::ErrorKind::InvalidData, problem))
}

impl PackageMeter {
    /// Meters the packages under `powercap`. `NotFound` if it has none.
    pub fn new(powercap: &Path) -> io::Result<PackageMeter> {
        let domains = rapl::packages(powercap);
        if domains.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no RAPL package energy counter found",
            ));
        }
        let last = domains
            .iter()
            .map(Domain::read_uj)
            .collect::<io::Result<_>>()?;
        Ok(PackageMeter {
            domains,
            last,
            at: Instant::now(),
            clocks: sys::boot_and_monotonic(),
            total: 0.0,
            powercap: powercap.to_path_buf(),
            temperature: package_temperature(),
        })
    }
}

impl Meter for PackageMeter {
    fn conditions(&mut self) -> Conditions {
        let millidegrees = |p: &PathBuf| fs::read_to_string(p).ok()?.trim().parse::<f64>().ok();
        Conditions {
            pl1_w: limits::effective_pl1(&limits::read(&self.powercap)),
            temp_c: self
                .temperature
                .as_ref()
                .and_then(millidegrees)
                .map(|t| t / 1000.0),
        }
    }

    fn joules(&mut self) -> io::Result<f64> {
        let now: Vec<u64> = self
            .domains
            .iter()
            .map(Domain::read_uj)
            .collect::<io::Result<_>>()?;
        let delta: f64 = self
            .domains
            .iter()
            .zip(self.last.iter().zip(&now))
            .map(|(d, (&a, &b))| d.delta_joules(a, b))
            .sum();
        let seconds = self.at.elapsed().as_secs_f64().max(1e-3);
        let clocks = sys::boot_and_monotonic();
        check_interval(sys::suspended_seconds(self.clocks, clocks), delta / seconds)?;
        self.clocks = clocks;
        self.last = now;
        self.at = Instant::now();
        self.total += delta;
        Ok(self.total)
    }
}

fn mean_power(meter: &mut dyn Meter, length: Duration) -> io::Result<(f64, Conditions)> {
    watched_power(meter, length, &mut |_, _| {})
}

/// Mean power over `length`, also reporting the power of each second as it passes. The mean
/// comes from the first and last counter readings only, so watching doesn't change it.
fn watched_power(
    meter: &mut dyn Meter,
    length: Duration,
    each: &mut dyn FnMut(f64, Conditions),
) -> io::Result<(f64, Conditions)> {
    let mut conditions = meter.conditions();
    let (j0, t0) = (meter.joules()?, Instant::now());
    let (mut j, mut t) = (j0, t0);
    loop {
        let left = length.saturating_sub(t0.elapsed());
        if left <= CONDITIONS_EVERY {
            sleep(left);
            break;
        }
        sleep(CONDITIONS_EVERY);
        let now = meter.conditions();
        conditions = conditions.merge(now);
        let (j_now, t_now) = (meter.joules()?, Instant::now());
        each((j_now - j) / (t_now - t).as_secs_f64(), now);
        (j, t) = (j_now, t_now);
    }
    let (j1, t1) = (meter.joules()?, Instant::now());
    each((j1 - j) / (t1 - t).as_secs_f64(), conditions);
    let watts = (j1 - j0) / (t1 - t0).as_secs_f64();
    Ok((watts, conditions.merge(meter.conditions())))
}

/// Runs `body` and switches the action off afterwards, also on error.
fn guarded<T>(
    action: &mut dyn Action,
    body: impl FnOnce(&mut dyn Action) -> io::Result<T>,
) -> io::Result<T> {
    let result = body(action);
    let off = action.set(false);
    let value = result?;
    off?;
    Ok(value)
}

#[derive(Debug, Clone)]
pub struct LockIn {
    pub readings: Vec<Reading>,
    pub estimate: Option<Estimate>,
    /// How much the action changed the target's own CPU use. `None` if the target's CPU time
    /// can't be read (and for a placebo, which has no target).
    pub first_stage: Option<FirstStage>,
}

impl LockIn {
    /// A precise positive saving. The first stage does not enter here: the saving is the effect
    /// of the action, randomized, so it is valid even when it works through other processes (a
    /// paused GUI app mostly saves the compositor's CPU, not its own).
    pub fn usable(&self) -> bool {
        self.estimate
            .is_some_and(|e| e.resolved(LOCKIN_MAX_RATIO) && e.saving_w > 0.0)
    }

    /// Watts saved per CPU of the target's own work removed (κ = ρ/π in the design). Only with a
    /// strong first stage: dividing by a small, noisy CPU change gives nonsense.
    pub fn watts_per_cpu(&self) -> Option<f64> {
        let f = self.first_stage.filter(|f| f.strong())?;
        Some(self.estimate?.saving_w / f.cpu_drop)
    }
}

/// Applies the action in a pseudo-random on/off pattern of short slots and compares power.
pub fn lockin(
    meter: &mut dyn Meter,
    action: &mut dyn Action,
    slots: usize,
    slot: Duration,
    settle: Duration,
    seed: u64,
    progress: &mut dyn FnMut(&[bool], &[f64]),
) -> io::Result<LockIn> {
    let codes = stats::prbs(slots, seed);
    let (powers, readings) = guarded(action, |action| {
        action.set(false)?;
        sleep(settle);
        let mut powers = Vec::with_capacity(slots);
        let mut readings = Vec::with_capacity(slots);
        for (i, &code) in codes.iter().enumerate() {
            action.set(code)?;
            let (before, start) = (action.cpu_seconds(), Instant::now());
            let (watts, conditions) = mean_power(meter, slot)?;
            let target_cpus = before
                .zip(action.cpu_seconds())
                .map(|(a, b)| (b - a) / start.elapsed().as_secs_f64());
            powers.push(watts);
            readings.push(Reading {
                applied: code,
                watts,
                target_cpus,
                conditions,
            });
            progress(&codes[..=i], &powers);
        }
        Ok((powers, readings))
    })?;
    let estimate = stats::lockin_estimate(&codes, &powers);
    let cpu: Option<Vec<f64>> = readings.iter().map(|r: &Reading| r.target_cpus).collect();
    let first_stage = cpu.and_then(|c| stats::first_stage(&codes, &c));
    Ok(LockIn {
        readings,
        estimate,
        first_stage,
    })
}

/// Mean power without and with the action over one pair of blocks.
pub type Pair = (f64, f64);

/// What `switchback` reports while it runs.
#[derive(Debug, Clone, Copy)]
pub enum Progress<'a> {
    /// About one second of power. `settling` seconds are shown but never used in the result.
    Second {
        applied: bool,
        settling: bool,
        watts: f64,
        pl1_w: Option<f64>,
    },
    /// A pair was completed: every pair so far.
    Pairs(&'a [Pair]),
}

#[derive(Debug, Clone)]
pub struct Switchback {
    /// Mean power without and with the action, one entry per pair of blocks.
    pub pairs: Vec<(f64, f64)>,
    /// Every block, in the order it was measured.
    pub readings: Vec<Reading>,
    pub estimate: Option<Estimate>,
}

/// Alternates blocks with and without the action, in random order within each pair, and
/// discards the start of every block while power settles.
pub fn switchback(
    meter: &mut dyn Meter,
    action: &mut dyn Action,
    pairs: usize,
    block: Duration,
    discard: Duration,
    seed: u64,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<Switchback> {
    assert!(discard < block, "discard must be shorter than the block");
    let mut rng = Rng::new(seed);
    let (results, readings) = guarded(action, |action| {
        let mut readings = Vec::with_capacity(pairs * 2);
        let mut results = Vec::with_capacity(pairs);
        for _ in 0..pairs {
            let mut powers = [0.0; 2];
            let order = if rng.coin() {
                [false, true]
            } else {
                [true, false]
            };
            for applied in order {
                action.set(applied)?;
                let second = |settling| {
                    move |watts, c: Conditions| Progress::Second {
                        applied,
                        settling,
                        watts,
                        pl1_w: c.pl1_w,
                    }
                };
                if !discard.is_zero() {
                    let report = second(true);
                    watched_power(meter, discard, &mut |w, c| progress(report(w, c)))?;
                }
                let report = second(false);
                let (watts, conditions) =
                    watched_power(meter, block - discard, &mut |w, c| progress(report(w, c)))?;
                powers[applied as usize] = watts;
                readings.push(Reading {
                    applied,
                    watts,
                    target_cpus: None,
                    conditions,
                });
            }
            results.push((powers[0], powers[1]));
            progress(Progress::Pairs(&results));
        }
        Ok((results, readings))
    })?;
    let diffs: Vec<f64> = results.iter().map(|(off, on)| off - on).collect();
    let estimate = stats::paired_estimate(&diffs);
    Ok(Switchback {
        pairs: results,
        readings,
        estimate,
    })
}

/// Idle floor calibration: one-second power readings; accepted only if they are steady.
#[derive(Debug, Clone)]
pub struct Calibration {
    pub watts: Vec<f64>,
    pub mean_w: f64,
    pub cv: f64,
}

pub const CALIBRATION_MAX_CV: f64 = 0.05;

impl Calibration {
    pub fn accepted(&self) -> bool {
        self.cv < CALIBRATION_MAX_CV
    }
}

pub fn calibrate(
    meter: &mut dyn Meter,
    seconds: usize,
    progress: &mut dyn FnMut(&[f64], usize),
) -> io::Result<Calibration> {
    let mut watts = Vec::with_capacity(seconds);
    for _ in 0..seconds {
        watts.push(mean_power(meter, Duration::from_secs(1))?.0);
        progress(&watts, seconds);
    }
    Ok(calibration_from(watts))
}

pub fn calibration_from(watts: Vec<f64>) -> Calibration {
    let n = watts.len().max(1) as f64;
    let mean_w = watts.iter().sum::<f64>() / n;
    let var = watts.iter().map(|w| (w - mean_w).powi(2)).sum::<f64>() / n;
    let cv = if mean_w > 0.0 {
        var.sqrt() / mean_w
    } else {
        f64::INFINITY
    };
    Calibration { watts, mean_w, cv }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Power is 10 W, minus `effect` while the action is applied, plus a little noise.
    struct World {
        applied: bool,
        joules: f64,
        at: Instant,
        rng: Rng,
        /// CPU seconds the target has used.
        cpu: f64,
    }

    /// The effect on power, and whether the target's CPU use really drops when the action is on.
    #[derive(Clone)]
    struct Shared(Arc<Mutex<World>>, f64, bool);

    impl Shared {
        fn new(effect: f64) -> Shared {
            Shared::with_cpu(effect, true)
        }

        fn with_cpu(effect: f64, responds: bool) -> Shared {
            Shared(
                Arc::new(Mutex::new(World {
                    applied: false,
                    joules: 0.0,
                    at: Instant::now(),
                    rng: Rng::new(3),
                    cpu: 0.0,
                })),
                effect,
                responds,
            )
        }
        fn advance(&self, w: &mut World) {
            let dt = w.at.elapsed().as_secs_f64();
            let noise = (w.rng.next_u64() as f64 / u64::MAX as f64 - 0.5) * 0.2;
            w.joules += dt * (10.0 + noise - if w.applied { self.1 } else { 0.0 });
            let busy = if self.2 && w.applied { 0.02 } else { 1.0 };
            w.cpu += dt * (busy + noise * 0.1);
            w.at = Instant::now();
        }
    }

    impl Meter for Shared {
        fn joules(&mut self) -> io::Result<f64> {
            let mut w = self.0.lock().unwrap();
            self.advance(&mut w);
            Ok(w.joules)
        }
    }

    impl Action for Shared {
        fn set(&mut self, applied: bool) -> io::Result<()> {
            let mut w = self.0.lock().unwrap();
            self.advance(&mut w);
            w.applied = applied;
            Ok(())
        }

        fn cpu_seconds(&mut self) -> Option<f64> {
            let mut w = self.0.lock().unwrap();
            self.advance(&mut w);
            Some(w.cpu)
        }
    }

    #[test]
    fn lockin_recovers_the_effect_and_leaves_the_action_off() {
        let world = Shared::new(4.0);
        let (mut meter, mut action) = (world.clone(), world.clone());
        let mut seen = 0;
        let r = lockin(
            &mut meter,
            &mut action,
            64,
            Duration::from_millis(8),
            Duration::ZERO,
            1,
            &mut |_, p| seen = p.len(),
        )
        .unwrap();
        let e = r.estimate.unwrap();
        assert!((e.saving_w - 4.0).abs() < 1.0, "{e:?}");
        assert!(r.usable());
        assert_eq!(seen, 64);
        assert!(!world.0.lock().unwrap().applied);
    }

    #[test]
    fn first_stage_gates_watts_per_cpu_but_not_the_saving() {
        let run = |responds: bool| {
            let world = Shared::with_cpu(4.0, responds);
            // Any fixed noise has a small chance of looking like an effect, and the default seed
            // is such a case (F = 9.5). Over 200 patterns F behaved as it should with no effect.
            world.0.lock().unwrap().rng = Rng::new(4);
            let (mut meter, mut action) = (world.clone(), world.clone());
            lockin(
                &mut meter,
                &mut action,
                96,
                Duration::from_millis(8),
                Duration::ZERO,
                1,
                &mut |_, _| {},
            )
            .unwrap()
        };
        let real = run(true);
        let first = real
            .first_stage
            .expect("the target's CPU time was readable");
        assert!(first.strong() && first.cpu_drop > 0.8, "{first:?}");
        assert!(real.usable());
        let kappa = real.watts_per_cpu().unwrap();
        assert!((kappa - 4.0 / 0.98).abs() < 1.0, "{kappa}");

        // The power effect is just as real, but it doesn't run through the target's own CPU
        // (think of a GUI app whose drawing happens in the compositor). The saving still counts;
        // only the per-CPU figure is withheld.
        let flat = run(false);
        assert!(flat.estimate.unwrap().saving_w > 3.0);
        assert!(
            !flat.first_stage.unwrap().strong(),
            "{:?}",
            flat.first_stage
        );
        assert!(flat.usable());
        assert_eq!(flat.watts_per_cpu(), None);
    }

    #[test]
    fn placebo_lockin_finds_nothing() {
        let world = Shared::new(4.0);
        let mut meter = world.clone();
        let r = lockin(
            &mut meter,
            &mut Placebo,
            64,
            Duration::from_millis(8),
            Duration::ZERO,
            2,
            &mut |_, _| {},
        )
        .unwrap();
        assert!(r.estimate.unwrap().saving_w.abs() < 1.0);
        assert!(!r.usable());
    }

    #[test]
    fn switchback_recovers_the_effect() {
        let world = Shared::new(2.5);
        let (mut meter, mut action) = (world.clone(), world.clone());
        let (mut settling, mut kept, mut done) = (0, 0, 0);
        let r = switchback(
            &mut meter,
            &mut action,
            6,
            Duration::from_millis(40),
            Duration::from_millis(10),
            4,
            &mut |p| match p {
                Progress::Second { settling: true, .. } => settling += 1,
                Progress::Second { .. } => kept += 1,
                Progress::Pairs(p) => done = p.len(),
            },
        )
        .unwrap();
        let e = r.estimate.unwrap();
        assert_eq!((settling, kept, done), (12, 12, 6));
        assert_eq!(r.pairs.len(), 6);
        assert!(
            e.lo_w < 2.5 + 0.5 && e.hi_w > 2.5 - 0.5 && e.lo_w > 1.0,
            "{e:?}"
        );
        assert!(!world.0.lock().unwrap().applied);
    }

    #[test]
    fn a_limit_that_binds_for_part_of_the_run_makes_the_run_power_limited() {
        let block = |applied, watts, pl1_w| Reading {
            applied,
            watts,
            target_cpus: None,
            conditions: Conditions {
                pl1_w,
                temp_c: None,
            },
        };
        // thermald lowered the limit in the middle and put it back before the end.
        let run = [
            block(false, 14.8, Some(28.0)),
            block(true, 3.0, Some(15.0)),
            block(false, 14.9, Some(28.0)),
        ];
        let (mean, range, regime) = run_regime(&run);
        assert!((mean.unwrap() - 14.85).abs() < 1e-9);
        assert_eq!((range, regime), (Some((15.0, 28.0)), Regime::Binding));
        assert_eq!(run_regime(&run[..1]).2, Regime::Headroom);
        let unreadable = [run[0], block(false, 14.8, None)];
        assert_eq!(run_regime(&unreadable).2, Regime::Unknown);
    }

    #[test]
    fn conditions_keep_the_worst_seen() {
        let c = |pl1, t| Conditions {
            pl1_w: Some(pl1),
            temp_c: Some(t),
        };
        assert_eq!(c(28.0, 60.0).merge(c(15.0, 90.0)), c(15.0, 90.0));
        assert_eq!(c(28.0, 60.0).merge(Conditions::default()).pl1_w, None);
    }

    #[test]
    fn suspend_and_counter_resets_stop_a_measurement() {
        assert!(check_interval(0.0, 15.0).is_ok());
        // A reset during suspend can look like plausible power, so watts alone can't catch it.
        let e = check_interval(30.0, 600.0).unwrap_err();
        assert!(e.to_string().contains("suspended"), "{e}");
        assert!(check_interval(0.0, 5000.0).is_err());
    }

    struct Failing(u32);
    impl Meter for Failing {
        fn joules(&mut self) -> io::Result<f64> {
            self.0 += 1;
            if self.0 > 3 {
                Err(io::ErrorKind::InvalidData.into())
            } else {
                Ok(self.0 as f64)
            }
        }
    }

    #[test]
    fn a_failed_reading_still_switches_the_action_off() {
        let world = Shared::new(1.0);
        let mut action = world.clone();
        let r = lockin(
            &mut Failing(0),
            &mut action,
            10,
            Duration::from_millis(1),
            Duration::ZERO,
            1,
            &mut |_, _| {},
        );
        assert!(r.is_err());
        assert!(!world.0.lock().unwrap().applied);
    }

    #[test]
    fn calibration_needs_steady_power() {
        assert!(calibration_from(vec![2.0, 2.02, 1.98, 2.01]).accepted());
        assert!(!calibration_from(vec![2.0, 3.0, 2.0, 3.0]).accepted());
        assert!(!calibration_from(vec![0.0, 0.0]).accepted());
    }
}
