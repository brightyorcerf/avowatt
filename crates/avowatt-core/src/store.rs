//! Results kept between runs: the calibrated idle floor and measured action effects.
//!
//! Stored in `/var/lib/avowatt` (written only by root runs, which energy needs anyway, and
//! readable by everyone), or in `$AVOWATT_STATE_DIR` if set.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::stats::Estimate;

pub fn dir() -> PathBuf {
    std::env::var_os("AVOWATT_STATE_DIR")
        .map_or_else(|| PathBuf::from("/var/lib/avowatt"), PathBuf::from)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PowerSource {
    Ac,
    Battery,
}

impl PowerSource {
    /// From `/sys/class/power_supply`: on battery only if a mains supply reports offline.
    pub fn detect(supply_root: &Path) -> PowerSource {
        let offline = fs::read_dir(supply_root)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let p = e.path();
                let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
                let online = fs::read_to_string(p.join("online")).unwrap_or_default();
                kind.trim() == "Mains" && online.trim() == "0"
            });
        if offline {
            PowerSource::Battery
        } else {
            PowerSource::Ac
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Floors {
    pub ac_w: Option<f64>,
    pub battery_w: Option<f64>,
}

impl Floors {
    pub fn get(&self, source: PowerSource) -> Option<f64> {
        match source {
            PowerSource::Ac => self.ac_w,
            PowerSource::Battery => self.battery_w,
        }
    }

    pub fn set(&mut self, source: PowerSource, watts: f64) {
        match source {
            PowerSource::Ac => self.ac_w = Some(watts),
            PowerSource::Battery => self.battery_w = Some(watts),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    /// Lock-in: a fast prediction.
    Lockin,
    /// Switchback: the measured outcome.
    Verify,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Effect {
    /// Process name the action was measured on.
    pub name: String,
    pub method: Method,
    pub action: String,
    pub estimate: Estimate,
    pub power_source: PowerSource,
    /// Seconds since the Unix epoch.
    pub measured_at: u64,
}

fn load<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes through a fresh temporary file, then renames it into place. The state dir may be
/// writable by others (setup-access makes it group-writable) while avowatt runs as root, so the
/// temporary file is created with O_EXCL and O_NOFOLLOW: anything already at that name,
/// including a planted symlink, makes the save fail instead of redirecting the write.
fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    fs::create_dir_all(path.parent().expect("state files live in a directory"))?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let written = file
        .write_all(&serde_json::to_vec_pretty(value)?)
        .and_then(|()| file.sync_all());
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(tmp, path)
}

pub fn load_floors(dir: &Path) -> Floors {
    load(&dir.join("floor.json"))
}

pub fn save_floors(dir: &Path, floors: &Floors) -> io::Result<()> {
    save(&dir.join("floor.json"), floors)
}

pub fn load_effects(dir: &Path) -> Vec<Effect> {
    load(&dir.join("effects.json"))
}

/// Keeps the latest result per (name, method, action).
pub fn record_effect(dir: &Path, effect: Effect) -> io::Result<()> {
    let mut all = load_effects(dir);
    all.retain(|e| {
        !(e.name == effect.name && e.method == effect.method && e.action == effect.action)
    });
    all.push(effect);
    save(&dir.join("effects.json"), &all)
}

/// The latest result for a process name and method, across all actions.
pub fn best_effect<'a>(effects: &'a [Effect], name: &str, method: Method) -> Option<&'a Effect> {
    effects
        .iter()
        .filter(|e| e.name == name && e.method == method)
        .max_by_key(|e| e.measured_at)
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avowatt-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn effect(name: &str, method: Method, saving: f64, at: u64) -> Effect {
        Effect {
            name: name.into(),
            method,
            action: "pause".into(),
            estimate: Estimate {
                saving_w: saving,
                lo_w: saving - 1.0,
                hi_w: saving + 1.0,
                n: 12,
            },
            power_source: PowerSource::Ac,
            measured_at: at,
        }
    }

    #[test]
    fn saving_never_writes_through_a_planted_symlink() {
        // The state dir can be group-writable (setup-access), and avowatt writes it as root:
        // a symlink planted at the temporary name must not redirect that write.
        let dir = std::env::temp_dir().join(format!("avowatt-symlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        fs::write(&victim, "precious").unwrap();
        let tmp = format!("floor.tmp.{}", std::process::id());
        std::os::unix::fs::symlink(&victim, dir.join(tmp)).unwrap();
        assert!(save_floors(&dir, &Floors::default()).is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
        assert!(!dir.join("floor.json").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn effects_round_trip_and_replace_older_ones() {
        let d = temp("fx");
        assert!(load_effects(&d).is_empty());
        record_effect(&d, effect("make", Method::Verify, 3.0, 1)).unwrap();
        record_effect(&d, effect("make", Method::Lockin, 5.0, 2)).unwrap();
        record_effect(&d, effect("make", Method::Verify, 4.0, 3)).unwrap();
        let all = load_effects(&d);
        assert_eq!(all.len(), 2);
        assert_eq!(
            best_effect(&all, "make", Method::Verify)
                .unwrap()
                .estimate
                .saving_w,
            4.0
        );
        assert!(best_effect(&all, "cc1", Method::Verify).is_none());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn floors_per_power_source_and_corrupt_files() {
        let d = temp("floor");
        let mut f = load_floors(&d);
        assert_eq!(f.get(PowerSource::Ac), None);
        f.set(PowerSource::Battery, 1.2);
        save_floors(&d, &f).unwrap();
        assert_eq!(load_floors(&d).get(PowerSource::Battery), Some(1.2));
        fs::write(d.join("floor.json"), "{not json").unwrap();
        assert_eq!(load_floors(&d).get(PowerSource::Battery), None);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn detects_battery_only_from_an_offline_mains_supply() {
        let d = temp("supply");
        assert_eq!(
            PowerSource::detect(&d),
            PowerSource::Ac,
            "desktops have no supply entries"
        );
        fs::create_dir_all(d.join("AC")).unwrap();
        fs::write(d.join("AC/type"), "Mains\n").unwrap();
        fs::write(d.join("AC/online"), "0\n").unwrap();
        assert_eq!(PowerSource::detect(&d), PowerSource::Battery);
        fs::write(d.join("AC/online"), "1\n").unwrap();
        assert_eq!(PowerSource::detect(&d), PowerSource::Ac);
        fs::remove_dir_all(d).unwrap();
    }
}
