use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Domain {
    pub name: String,
    path: PathBuf,
    max_range_uj: u64,
}

impl Domain {
    pub fn read_uj(&self) -> io::Result<u64> {
        let s = fs::read_to_string(self.path.join("energy_uj"))?;
        s.trim()
            .parse()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
    }

    pub fn delta_joules(&self, before: u64, after: u64) -> f64 {
        wrap_delta(before, after, self.max_range_uj) as f64 / 1e6
    }
}

pub fn wrap_delta(before: u64, after: u64, max_range: u64) -> u64 {
    if after >= before {
        after - before
    } else {
        max_range.saturating_sub(before) + after
    }
}

/// Top-level zones from `intel-rapl` only (the mmio interface reports the same energy again)
/// whose name passes `wanted`.
fn top_level(powercap_root: &Path, wanted: impl Fn(&str) -> bool) -> Vec<Domain> {
    let Ok(entries) = fs::read_dir(powercap_root) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| {
            let path = e.ok()?.path();
            let zone = path.file_name()?.to_str()?.strip_prefix("intel-rapl:")?;
            if zone.contains(':') {
                return None;
            }
            let name = fs::read_to_string(path.join("name"))
                .ok()?
                .trim()
                .to_string();
            if !wanted(&name) {
                return None;
            }
            let max = fs::read_to_string(path.join("max_energy_range_uj")).ok()?;
            Some(Domain {
                name,
                max_range_uj: max.trim().parse().ok()?,
                path,
            })
        })
        .collect()
}

pub fn packages(powercap_root: &Path) -> Vec<Domain> {
    top_level(powercap_root, |n| n.starts_with("package"))
}

/// The platform (psys) zone, if the machine has one.
pub fn platform(powercap_root: &Path) -> Option<Domain> {
    top_level(powercap_root, |n| n == "psys").into_iter().next()
}

/// The platform zone covers the whole system, packages included, so it can't read lower than
/// they do. Some firmware exposes the counter without feeding it real data; this catches that.
/// A small margin allows for the two counters updating at slightly different moments.
pub fn platform_plausible(platform_w: f64, packages_w: f64) -> bool {
    platform_w >= packages_w * 0.9
}

/// What a RAPL domain covers. Package is what avowatt measures; the others are for context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The whole CPU chip.
    Package,
    /// The CPU cores, a part of the package.
    Cores,
    /// Everything else on the chip, such as the integrated graphics. A part of the package.
    Uncore,
    /// Memory.
    Memory,
    /// The whole platform. It contains the package, so it is the closest to what the battery
    /// loses.
    Platform,
    Other,
}

impl Role {
    fn from_name(name: &str) -> Role {
        match name {
            n if n.starts_with("package") => Role::Package,
            "core" => Role::Cores,
            "uncore" => Role::Uncore,
            "dram" => Role::Memory,
            "psys" => Role::Platform,
            _ => Role::Other,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Role::Package => "the whole CPU chip (what avowatt measures)",
            Role::Cores => "the CPU cores, part of the package",
            Role::Uncore => "the rest of the chip, such as graphics, part of the package",
            Role::Memory => "memory",
            Role::Platform => "the whole platform, closest to battery drain",
            Role::Other => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    pub name: String,
    pub role: Role,
    /// 0 for a top-level zone, 1 for a zone inside it.
    pub depth: usize,
    /// Whether the zone's power limit is enforced. Says nothing about its energy counter.
    pub enabled: Option<bool>,
    /// Whether this user can read its energy counter.
    pub readable: bool,
}

/// Every `intel-rapl` zone in tree order. The `intel-rapl-mmio` copy of the package is left out,
/// because it reports the same energy again.
pub fn topology(powercap_root: &Path) -> Vec<Zone> {
    let Ok(entries) = fs::read_dir(powercap_root) else {
        return Vec::new();
    };
    let mut zones: Vec<(Vec<u32>, Zone)> = entries
        .filter_map(|e| {
            let path = e.ok()?.path();
            let id = path.file_name()?.to_str()?.strip_prefix("intel-rapl:")?;
            let key: Vec<u32> = id
                .split(':')
                .map(|n| n.parse().ok())
                .collect::<Option<_>>()?;
            let name = fs::read_to_string(path.join("name"))
                .ok()?
                .trim()
                .to_string();
            Some((
                key.clone(),
                Zone {
                    role: Role::from_name(&name),
                    name,
                    depth: key.len() - 1,
                    enabled: fs::read_to_string(path.join("enabled"))
                        .ok()
                        .map(|s| s.trim() == "1"),
                    readable: fs::File::open(path.join("energy_uj")).is_ok(),
                },
            ))
        })
        .collect();
    zones.sort_by(|a, b| a.0.cmp(&b.0));
    zones.into_iter().map(|(_, z)| z).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_zone(root: &Path, id: &str, name: &str, enabled: &str) {
        let dir = root.join(format!("intel-rapl:{id}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("name"), format!("{name}\n")).unwrap();
        fs::write(dir.join("enabled"), format!("{enabled}\n")).unwrap();
        fs::write(dir.join("energy_uj"), "1\n").unwrap();
    }

    #[test]
    fn topology_is_a_tree_in_order_without_the_mmio_copy() {
        let root = std::env::temp_dir().join(format!("avowatt-topology-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (id, name, on) in [
            ("1", "psys", "0"),
            ("0:1", "uncore", "0"),
            ("0", "package-0", "1"),
            ("0:0", "core", "0"),
            ("0:10", "dram", "1"),
        ] {
            fake_zone(&root, id, name, on);
        }
        fs::create_dir_all(root.join("intel-rapl-mmio:0")).unwrap();
        fs::write(root.join("intel-rapl-mmio:0/name"), "package-0\n").unwrap();
        fs::write(root.join("intel-rapl:0/energy_uj"), "1\n").unwrap();

        let tree = topology(&root);
        let shape: Vec<_> = tree
            .iter()
            .map(|z| (z.name.as_str(), z.depth, z.role))
            .collect();
        assert_eq!(
            shape,
            [
                ("package-0", 0, Role::Package),
                ("core", 1, Role::Cores),
                ("uncore", 1, Role::Uncore),
                ("dram", 1, Role::Memory),
                ("psys", 0, Role::Platform),
            ]
        );
        assert_eq!(tree[0].enabled, Some(true));
        assert_eq!(tree[1].enabled, Some(false));
        assert!(tree[0].readable);

        for id in ["0", "1"] {
            fs::write(
                root.join(format!("intel-rapl:{id}/max_energy_range_uj")),
                "100\n",
            )
            .unwrap();
        }
        assert_eq!(platform(&root).unwrap().name, "psys");
        assert_eq!(packages(&root).len(), 1, "psys is not a package");
        fs::remove_dir_all(&root).unwrap();
        assert!(topology(&root).is_empty());
    }

    #[test]
    fn platform_power_below_the_package_is_not_real() {
        // Measured on the development laptop: psys 0.44 W while the package drew 14.77 W.
        assert!(!platform_plausible(0.44, 14.77));
        assert!(platform_plausible(21.0, 14.77));
        assert!(
            platform_plausible(14.0, 14.77),
            "counters update at different moments"
        );
    }

    #[test]
    fn counter_wraps() {
        assert_eq!(wrap_delta(10, 25, 100), 15);
        assert_eq!(wrap_delta(90, 5, 100), 15);
    }
}
