//! Measuring what an action saves: lock-in (fast predictor) and switchback (outcome).

use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::rapl::Domain;
use crate::stats::{self, Estimate, Rng};

/// Above this a reading is a counter reset, not real power.
const MAX_PLAUSIBLE_WATTS: f64 = 2000.0;
const BOOTSTRAP_REPS: usize = 2000;
/// Lock-in result is usable only when the interval half-width is at most this share of the effect.
pub const LOCKIN_MAX_RATIO: f64 = 0.25;

/// Cumulative energy in joules.
pub trait Meter {
    fn joules(&mut self) -> io::Result<f64>;
}

/// Something that can be switched on (applied) and off.
pub trait Action {
    fn set(&mut self, applied: bool) -> io::Result<()>;
}

impl Action for crate::actuator::Pause {
    fn set(&mut self, applied: bool) -> io::Result<()> {
        crate::actuator::Pause::set(self, applied)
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
    total: f64,
}

impl PackageMeter {
    pub fn new(domains: Vec<Domain>) -> io::Result<PackageMeter> {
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
            total: 0.0,
        })
    }
}

impl Meter for PackageMeter {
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
        if delta / seconds > MAX_PLAUSIBLE_WATTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "energy counter reset (suspend?)",
            ));
        }
        self.last = now;
        self.at = Instant::now();
        self.total += delta;
        Ok(self.total)
    }
}

fn mean_power(meter: &mut dyn Meter, length: Duration) -> io::Result<f64> {
    let (j0, t0) = (meter.joules()?, Instant::now());
    sleep(length);
    let (j1, t1) = (meter.joules()?, Instant::now());
    Ok((j1 - j0) / (t1 - t0).as_secs_f64())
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
    pub codes: Vec<bool>,
    pub powers: Vec<f64>,
    pub slot: Duration,
    pub estimate: Option<Estimate>,
}

impl LockIn {
    pub fn usable(&self) -> bool {
        self.estimate
            .is_some_and(|e| e.resolved(LOCKIN_MAX_RATIO) && e.saving_w > 0.0)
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
    let powers = guarded(action, |action| {
        action.set(false)?;
        sleep(settle);
        let mut powers = Vec::with_capacity(slots);
        for (i, &code) in codes.iter().enumerate() {
            action.set(code)?;
            powers.push(mean_power(meter, slot)?);
            progress(&codes[..=i], &powers);
        }
        Ok(powers)
    })?;
    let estimate = stats::lockin_estimate(&codes, &powers, BOOTSTRAP_REPS, seed);
    Ok(LockIn {
        codes,
        powers,
        slot,
        estimate,
    })
}

/// Mean power without and with the action over one pair of blocks.
pub type Pair = (f64, f64);

#[derive(Debug, Clone)]
pub struct Switchback {
    /// Mean power without and with the action, one entry per pair of blocks.
    pub pairs: Vec<(f64, f64)>,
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
    progress: &mut dyn FnMut(&[Pair], usize),
) -> io::Result<Switchback> {
    assert!(discard < block, "discard must be shorter than the block");
    let mut rng = Rng::new(seed);
    let results = guarded(action, |action| {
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
                sleep(discard);
                powers[applied as usize] = mean_power(meter, block - discard)?;
            }
            results.push((powers[0], powers[1]));
            progress(&results, pairs);
        }
        Ok(results)
    })?;
    let diffs: Vec<f64> = results.iter().map(|(off, on)| off - on).collect();
    let estimate = stats::paired_estimate(&diffs, BOOTSTRAP_REPS, seed);
    Ok(Switchback {
        pairs: results,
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
        watts.push(mean_power(meter, Duration::from_secs(1))?);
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
    }

    #[derive(Clone)]
    struct Shared(Arc<Mutex<World>>, f64);

    impl Shared {
        fn new(effect: f64) -> Shared {
            Shared(
                Arc::new(Mutex::new(World {
                    applied: false,
                    joules: 0.0,
                    at: Instant::now(),
                    rng: Rng::new(3),
                })),
                effect,
            )
        }
        fn advance(&self, w: &mut World) {
            let dt = w.at.elapsed().as_secs_f64();
            let noise = (w.rng.next_u64() as f64 / u64::MAX as f64 - 0.5) * 0.2;
            w.joules += dt * (10.0 + noise - if w.applied { self.1 } else { 0.0 });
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
        let r = switchback(
            &mut meter,
            &mut action,
            6,
            Duration::from_millis(40),
            Duration::from_millis(10),
            4,
            &mut |_, _| {},
        )
        .unwrap();
        let e = r.estimate.unwrap();
        assert_eq!(r.pairs.len(), 6);
        assert!(
            e.lo_w < 2.5 + 0.5 && e.hi_w > 2.5 - 0.5 && e.lo_w > 1.0,
            "{e:?}"
        );
        assert!(!world.0.lock().unwrap().applied);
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
