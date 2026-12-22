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

/// Package zones from `intel-rapl` only: the mmio interface reports the same energy again.
pub fn packages(powercap_root: &Path) -> Vec<Domain> {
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
            if !name.starts_with("package") {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_wraps() {
        assert_eq!(wrap_delta(10, 25, 100), 15);
        assert_eq!(wrap_delta(90, 5, 100), 15);
    }
}
