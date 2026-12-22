//! Package power limits, read from both powercap interfaces.

use std::fs;
use std::path::Path;

/// Share of PL1 above which the package counts as held back by its power limit.
pub const BINDING_FRACTION: f64 = 0.95;

#[derive(Debug, Clone, PartialEq)]
pub struct ZoneLimit {
    /// For example `intel-rapl:0` or `intel-rapl-mmio:0`.
    pub zone: String,
    pub enabled: Option<bool>,
    /// PL1. `None` means unreadable (root-only on current kernels), never zero.
    pub long_term_w: Option<f64>,
    /// PL2.
    pub short_term_w: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Regime {
    /// Mean package power at or above 95% of PL1.
    Binding,
    Headroom,
    #[default]
    Unknown,
}

impl Regime {
    pub fn label(self) -> &'static str {
        match self {
            Regime::Binding => "power-limited",
            Regime::Headroom => "below power limit",
            Regime::Unknown => "power limit unknown",
        }
    }
}

fn read_w(path: &Path) -> Option<f64> {
    let uw: f64 = fs::read_to_string(path).ok()?.trim().parse().ok()?;
    Some(uw / 1e6)
}

fn constraint(zone: &Path, name: &str) -> Option<f64> {
    (0..4).find_map(|i| {
        let n = fs::read_to_string(zone.join(format!("constraint_{i}_name"))).ok()?;
        (n.trim() == name).then(|| read_w(&zone.join(format!("constraint_{i}_power_limit_uw"))))?
    })
}

/// Package zones of `intel-rapl` and `intel-rapl-mmio`, sorted by name.
pub fn read(powercap_root: &Path) -> Vec<ZoneLimit> {
    let Ok(entries) = fs::read_dir(powercap_root) else {
        return Vec::new();
    };
    let mut zones: Vec<ZoneLimit> = entries
        .filter_map(|e| {
            let path = e.ok()?.path();
            let zone = path.file_name()?.to_str()?.to_string();
            let index = zone
                .strip_prefix("intel-rapl-mmio:")
                .or(zone.strip_prefix("intel-rapl:"))?;
            if index.contains(':') {
                return None;
            }
            let name = fs::read_to_string(path.join("name")).ok()?;
            if !name.trim().starts_with("package") {
                return None;
            }
            Some(ZoneLimit {
                enabled: fs::read_to_string(path.join("enabled"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u8>().ok())
                    .map(|v| v != 0),
                long_term_w: constraint(&path, "long_term"),
                short_term_w: constraint(&path, "short_term"),
                zone,
            })
        })
        .collect();
    zones.sort_by(|a, b| a.zone.cmp(&b.zone));
    zones
}

/// The PL1 that actually applies: the lowest enabled one. Unknown if any of them is unreadable.
pub fn effective_pl1(zones: &[ZoneLimit]) -> Option<f64> {
    let active: Vec<_> = zones.iter().filter(|z| z.enabled != Some(false)).collect();
    if active.is_empty() {
        return None;
    }
    active
        .iter()
        .map(|z| z.long_term_w)
        .collect::<Option<Vec<f64>>>()?
        .into_iter()
        .reduce(f64::min)
}

pub fn regime(mean_w: Option<f64>, pl1_w: Option<f64>) -> Regime {
    match (mean_w, pl1_w) {
        (Some(w), Some(pl1)) if pl1 > 0.0 && w >= BINDING_FRACTION * pl1 => Regime::Binding,
        (Some(_), Some(pl1)) if pl1 > 0.0 => Regime::Headroom,
        _ => Regime::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(root: &Path, dir: &str, name: &str, pl1_uw: Option<u64>, enabled: &str) {
        let z = root.join(dir);
        fs::create_dir_all(&z).unwrap();
        fs::write(z.join("name"), format!("{name}\n")).unwrap();
        fs::write(z.join("enabled"), enabled).unwrap();
        fs::write(z.join("constraint_0_name"), "long_term\n").unwrap();
        fs::write(z.join("constraint_1_name"), "short_term\n").unwrap();
        fs::write(z.join("constraint_1_power_limit_uw"), "40000000\n").unwrap();
        if let Some(uw) = pl1_uw {
            fs::write(z.join("constraint_0_power_limit_uw"), format!("{uw}\n")).unwrap();
        }
    }

    fn tree(tag: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("avowatt-limits-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn reads_both_interfaces_like_the_dev_machine() {
        let root = tree("dev");
        zone(&root, "intel-rapl:0", "package-0", Some(200_000_000), "1");
        zone(&root, "intel-rapl:0:0", "core", Some(1), "1");
        zone(
            &root,
            "intel-rapl-mmio:0",
            "package-0",
            Some(19_000_000),
            "1",
        );
        zone(&root, "intel-rapl:1", "psys", Some(1), "1");
        let z = read(&root);
        assert_eq!(z.len(), 2);
        assert_eq!(z[0].zone, "intel-rapl-mmio:0");
        assert_eq!(
            (z[0].long_term_w, z[0].short_term_w),
            (Some(19.0), Some(40.0))
        );
        assert_eq!(effective_pl1(&z), Some(19.0));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unreadable_or_disabled_limits() {
        let root = tree("odd");
        zone(&root, "intel-rapl:0", "package-0", None, "1");
        zone(
            &root,
            "intel-rapl-mmio:0",
            "package-0",
            Some(19_000_000),
            "1",
        );
        assert_eq!(
            effective_pl1(&read(&root)),
            None,
            "one unreadable limit could be the lower one"
        );
        zone(&root, "intel-rapl:0", "package-0", None, "0");
        assert_eq!(
            effective_pl1(&read(&root)),
            Some(19.0),
            "disabled limits do not apply"
        );
        assert_eq!(effective_pl1(&[]), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn regime_thresholds() {
        assert_eq!(regime(Some(9.6), Some(10.0)), Regime::Binding);
        assert_eq!(regime(Some(9.4), Some(10.0)), Regime::Headroom);
        assert_eq!(regime(None, Some(10.0)), Regime::Unknown);
        assert_eq!(regime(Some(9.0), None), Regime::Unknown);
    }
}
