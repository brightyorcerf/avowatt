/// Splits one window of measured package energy. Every row is shown and they sum to `measured_j`.
#[derive(Debug)]
pub struct Split {
    pub measured_j: f64,
    pub baseline_j: f64,
    pub process_j: Vec<f64>,
    pub irq_j: f64,
    pub unattributed_j: f64,
    pub residual_j: f64,
}

pub fn split(
    measured_j: f64,
    floor_w: f64,
    seconds: f64,
    task_ticks: u64,
    irq_ticks: u64,
    process_ticks: &[u64],
) -> Split {
    let dynamic = (measured_j - floor_w * seconds).max(0.0);
    let baseline_j = measured_j - dynamic;
    let all = (task_ticks + irq_ticks) as f64;
    let share = |ticks: f64| {
        if all > 0.0 {
            dynamic * ticks / all
        } else {
            0.0
        }
    };
    let process_j: Vec<f64> = process_ticks.iter().map(|&t| share(t as f64)).collect();
    let observed: u64 = process_ticks.iter().sum();
    let irq_j = share(irq_ticks as f64);
    let unattributed_j = share(task_ticks.saturating_sub(observed) as f64);
    let residual_j =
        measured_j - baseline_j - process_j.iter().sum::<f64>() - irq_j - unattributed_j;
    Split {
        measured_j,
        baseline_j,
        process_j,
        irq_j,
        unattributed_j,
        residual_j,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(s: &Split) -> f64 {
        s.baseline_j + s.process_j.iter().sum::<f64>() + s.irq_j + s.unattributed_j + s.residual_j
    }

    #[test]
    fn rows_sum_to_measured() {
        let s = split(20.0, 4.0, 2.0, 90, 10, &[50, 25]);
        assert!((total(&s) - 20.0).abs() < 1e-9);
        assert!((s.process_j[0] - 6.0).abs() < 1e-9);
        assert!((s.unattributed_j - 1.8).abs() < 1e-9);
    }

    #[test]
    fn below_floor_attributes_nothing() {
        let s = split(3.0, 4.0, 1.0, 100, 0, &[100]);
        assert_eq!((s.baseline_j, s.process_j[0]), (3.0, 0.0));
    }

    #[test]
    fn tick_skew_shows_as_negative_residual() {
        let s = split(10.0, 0.0, 1.0, 100, 0, &[60, 50]);
        assert_eq!(s.unattributed_j, 0.0);
        assert!(s.residual_j < 0.0);
        assert!((total(&s) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn no_cpu_time_leaves_energy_in_residual() {
        let s = split(5.0, 0.0, 1.0, 0, 0, &[]);
        assert_eq!(s.residual_j, 5.0);
    }
}
