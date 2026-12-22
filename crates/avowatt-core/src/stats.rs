//! Randomization and confidence intervals for the intervention engines.

/// Small seeded generator (SplitMix64), so every run can be reproduced from its seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`. `n` must be positive.
    pub fn below(&mut self, n: usize) -> usize {
        (((self.next_u64() >> 32) * n as u64) >> 32) as usize
    }

    pub fn coin(&mut self) -> bool {
        self.next_u64() >> 63 == 1
    }
}

/// Maximal-length pseudo-random binary sequence (9-bit LFSR, x^9 + x^5 + 1, period 511).
/// Balanced and nearly uncorrelated with any shifted copy of itself, which is what lock-in needs.
pub fn prbs(len: usize, seed: u64) -> Vec<bool> {
    let mut state = (seed % 511) as u16 + 1;
    (0..len)
        .map(|_| {
            let bit = ((state >> 8) ^ (state >> 4)) & 1;
            state = ((state << 1) | bit) & 0x1FF;
            bit == 1
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Estimate {
    /// Watts saved by the action (positive means the action lowered power).
    pub saving_w: f64,
    pub lo_w: f64,
    pub hi_w: f64,
    pub n: usize,
}

impl Estimate {
    pub fn half_width(&self) -> f64 {
        (self.hi_w - self.lo_w) / 2.0
    }

    /// The interval is narrow enough, relative to the effect, to act on.
    pub fn resolved(&self, max_ratio: f64) -> bool {
        self.saving_w != 0.0 && self.half_width() <= max_ratio * self.saving_w.abs()
    }

    pub fn covers_zero(&self) -> bool {
        self.lo_w <= 0.0 && self.hi_w >= 0.0
    }
}

fn mean(v: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = v.fold((0.0, 0usize), |(s, n), x| (s + x, n + 1));
    (n > 0).then(|| sum / n as f64)
}

fn percentile_interval(mut v: Vec<f64>) -> Option<(f64, f64)> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let at = |q: f64| v[((q * v.len() as f64) as usize).min(v.len() - 1)];
    Some((at(0.025), at(0.975)))
}

/// Slots used by lock-in: the first slot and every slot right after a code change are
/// dropped, because power is still moving between levels there.
pub fn steady_slots(codes: &[bool], powers: &[f64]) -> Vec<(bool, f64)> {
    (1..codes.len().min(powers.len()))
        .filter(|&i| codes[i] == codes[i - 1])
        .map(|i| (codes[i], powers[i]))
        .collect()
}

/// Did the action change what the target was doing? Compares the target's CPU use (in CPUs,
/// per slot) between slots with and without the action, over the same steady slots lock-in uses.
/// This is the "first stage" of an instrument: if pausing doesn't change the target's CPU use,
/// the power effect can't be put down to the target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirstStage {
    /// How many CPUs' worth of work the action removed from the target.
    pub cpu_drop: f64,
    /// F statistic of with versus without. Above about 10 is the usual bar for a strong instrument.
    pub f: f64,
}

pub const FIRST_STAGE_MIN_F: f64 = 10.0;

impl FirstStage {
    pub fn strong(&self) -> bool {
        self.cpu_drop > 0.0 && self.f >= FIRST_STAGE_MIN_F
    }
}

pub fn first_stage(codes: &[bool], cpu: &[f64]) -> Option<FirstStage> {
    let slots = steady_slots(codes, cpu);
    let group = |applied: bool| -> Vec<f64> {
        slots
            .iter()
            .filter(|s| s.0 == applied)
            .map(|s| s.1)
            .collect()
    };
    let (off, on) = (group(false), group(true));
    if off.len() < 2 || on.len() < 2 {
        return None;
    }
    let m = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let (m_off, m_on) = (m(&off), m(&on));
    let n = (off.len() + on.len()) as f64;
    let grand = (m_off * off.len() as f64 + m_on * on.len() as f64) / n;
    let between =
        off.len() as f64 * (m_off - grand).powi(2) + on.len() as f64 * (m_on - grand).powi(2);
    let within: f64 = off.iter().map(|x| (x - m_off).powi(2)).sum::<f64>()
        + on.iter().map(|x| (x - m_on).powi(2)).sum::<f64>();
    let f = if within > 0.0 {
        between / (within / (n - 2.0))
    } else if between > 0.0 {
        f64::INFINITY
    } else {
        0.0
    };
    Some(FirstStage {
        cpu_drop: m_off - m_on,
        f,
    })
}

fn slot_saving(slots: &[(bool, f64)]) -> Option<f64> {
    let off = mean(slots.iter().filter(|s| !s.0).map(|s| s.1))?;
    let on = mean(slots.iter().filter(|s| s.0).map(|s| s.1))?;
    Some(off - on)
}

/// Lock-in effect with a moving-block bootstrap interval (blocks of 1/8 of the run keep the
/// slow drift from heat and frequency inside each block).
pub fn lockin_estimate(codes: &[bool], powers: &[f64], reps: usize, seed: u64) -> Option<Estimate> {
    let slots = steady_slots(codes, powers);
    let saving_w = slot_saving(&slots)?;
    let n = slots.len();
    let size = (n / 8).max(1);
    let mut rng = Rng::new(seed);
    let mut sample = Vec::with_capacity(n + size);
    let stats: Vec<f64> = (0..reps)
        .filter_map(|_| {
            sample.clear();
            while sample.len() < n {
                let start = rng.below(n - size + 1);
                sample.extend_from_slice(&slots[start..start + size]);
            }
            slot_saving(&sample[..n])
        })
        .collect();
    let (lo_w, hi_w) = percentile_interval(stats)?;
    Some(Estimate {
        saving_w,
        lo_w,
        hi_w,
        n,
    })
}

/// Mean of paired differences with a bootstrap interval over pairs.
pub fn paired_estimate(diffs: &[f64], reps: usize, seed: u64) -> Option<Estimate> {
    let saving_w = mean(diffs.iter().copied())?;
    let mut rng = Rng::new(seed);
    let stats = (0..reps)
        .map(|_| {
            (0..diffs.len())
                .map(|_| diffs[rng.below(diffs.len())])
                .sum::<f64>()
                / diffs.len() as f64
        })
        .collect();
    let (lo_w, hi_w) = percentile_interval(stats)?;
    Some(Estimate {
        saving_w,
        lo_w,
        hi_w,
        n: diffs.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_stage_sees_a_real_drop_and_not_a_flat_line() {
        let codes = prbs(200, 5);
        let wobble = |i: usize| (i * 7 % 5) as f64 * 0.01;
        let drops: Vec<f64> = codes
            .iter()
            .enumerate()
            .map(|(i, &paused)| if paused { 0.02 } else { 1.0 } + wobble(i))
            .collect();
        let strong = first_stage(&codes, &drops).unwrap();
        assert!((strong.cpu_drop - 0.98).abs() < 0.05, "{strong:?}");
        assert!(strong.strong() && strong.f > 1000.0);

        let flat: Vec<f64> = (0..200).map(|i| 1.0 + wobble(i)).collect();
        let weak = first_stage(&codes, &flat).unwrap();
        assert!(!weak.strong() && weak.f < FIRST_STAGE_MIN_F, "{weak:?}");

        // CPU use that goes UP when the action is applied is not a first stage either.
        let backwards: Vec<f64> = drops.iter().map(|d| 1.0 - d).collect();
        assert!(!first_stage(&codes, &backwards).unwrap().strong());
        assert_eq!(first_stage(&codes[..3], &flat[..3]), None, "too few slots");
    }

    #[test]
    fn prbs_is_maximal_length_and_balanced() {
        let s = prbs(1022, 3);
        assert_eq!(s[..511], s[511..], "period 511");
        assert_eq!(s[..511].iter().filter(|&&b| b).count(), 256);
        for shift in 1..511 {
            assert_ne!(
                s[..511],
                s[shift..shift + 511],
                "period is not shorter than 511"
            );
        }
        assert_ne!(prbs(50, 1), prbs(50, 2), "seed changes the phase");
    }

    #[test]
    fn rng_is_reproducible_and_in_range() {
        let (mut a, mut b) = (Rng::new(9), Rng::new(9));
        for _ in 0..1000 {
            let x = a.below(7);
            assert_eq!(x, b.below(7));
            assert!(x < 7);
        }
    }

    fn noisy(codes: &[bool], effect: f64, seed: u64) -> Vec<f64> {
        let mut rng = Rng::new(seed);
        codes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let noise = (rng.next_u64() as f64 / u64::MAX as f64 - 0.5) * 2.0;
                let drift = i as f64 * 0.01;
                10.0 + drift + noise - if c { effect } else { 0.0 }
            })
            .collect()
    }

    #[test]
    fn recovers_a_known_effect_despite_drift_and_noise() {
        let codes = prbs(240, 5);
        let e = lockin_estimate(&codes, &noisy(&codes, 3.0, 1), 2000, 1).unwrap();
        assert!(e.lo_w < 3.0 && 3.0 < e.hi_w, "{e:?}");
        assert!(e.resolved(0.25), "{e:?}");
    }

    #[test]
    fn placebo_interval_covers_zero_about_95_percent_of_the_time() {
        let covered = (0..200)
            .filter(|&k| {
                let codes = prbs(240, k);
                lockin_estimate(&codes, &noisy(&codes, 0.0, 1000 + k), 500, k)
                    .unwrap()
                    .covers_zero()
            })
            .count();
        assert!(covered >= 180, "covered {covered} of 200");
    }

    #[test]
    fn transition_slots_are_dropped() {
        let codes = [false, true, true, false, false];
        let kept = steady_slots(&codes, &[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(kept, vec![(true, 3.0), (false, 5.0)]);
    }

    #[test]
    fn needs_both_states() {
        assert!(lockin_estimate(&[true; 20], &[1.0; 20], 100, 1).is_none());
        assert!(paired_estimate(&[], 100, 1).is_none());
    }

    #[test]
    fn paired_interval_brackets_the_mean() {
        let e = paired_estimate(&[1.0, 1.2, 0.8, 1.1, 0.9, 1.0], 2000, 1).unwrap();
        assert!((e.saving_w - 1.0).abs() < 1e-9);
        assert!(e.lo_w < 1.0 && e.hi_w > 1.0 && e.lo_w > 0.7 && e.hi_w < 1.3);
    }
}
