//! `verify`, `lockin`, `lockin selftest` and `calibrate`: the commands that measure.

use std::io;
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

use avowatt_core::actuator::{self, Pause, Refusal, Target};
use avowatt_core::experiment::{self, LockIn, PackageMeter, Placebo};
use avowatt_core::limits;
use avowatt_core::rapl;
use avowatt_core::sampler::{Sampler, sanitize};
use avowatt_core::stats::Estimate;
use avowatt_core::store::{self, Effect, Method, PowerSource};
use avowatt_core::sys;

use crate::Options;
use crate::show::{self, Board};

const SETTLE: Duration = Duration::from_secs(2);
/// Stricter than the advisor's 25%: the E0 gate from the design.
const SELFTEST_MAX_RATIO: f64 = 0.20;

fn meter() -> Result<PackageMeter, String> {
    let domains = rapl::packages(&crate::powercap());
    if domains.is_empty() {
        return Err("no RAPL package energy counter found on this machine".into());
    }
    PackageMeter::new(domains).map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => {
            "the RAPL energy counter is root-only: run with sudo".to_string()
        }
        _ => format!("can't read the energy counter: {e}"),
    })
}

/// Draws the lock-in picture as slots arrive, or logs progress when not on a terminal.
fn lockin_view(name: &str, total: usize, slot_ms: u64, seed: u64) -> impl FnMut(&[bool], &[f64]) {
    let mut board = Board::new();
    let name = name.to_string();
    move |codes, powers| {
        if board.live() {
            let lines = show::lockin_frame(&board, &name, codes, powers, total, slot_ms, seed);
            board.draw(&lines);
        } else {
            show::log(&name, powers.len(), total);
        }
    }
}

fn open_target(pid: u32) -> Result<Target, String> {
    let uid = actuator::acting_uid().ok_or_else(|| Refusal::NoUser.to_string())?;
    Target::open(Path::new("/proc"), pid, Some(uid))
        .map_err(|r| format!("won't act on pid {pid}: {r}"))
}

fn seed(o: &Options) -> u64 {
    o.seed
        .unwrap_or_else(|| store::now() ^ u64::from(std::process::id()) << 32)
}

pub fn describe(e: &Estimate) -> String {
    format!(
        "{:+.2} W (95% interval {:+.2} to {:+.2} W, n={})",
        e.saving_w, e.lo_w, e.hi_w, e.n
    )
}

fn save(name: &str, method: Method, estimate: Estimate) {
    let effect = Effect {
        name: name.to_string(),
        method,
        action: "pause".into(),
        estimate,
        power_source: PowerSource::detect(Path::new("/sys/class/power_supply")),
        measured_at: store::now(),
    };
    let dir = store::dir();
    match store::record_effect(&dir, effect) {
        Ok(()) => println!(
            "Saved to {}; avowatt advise will use it.",
            dir.join("effects.json").display()
        ),
        Err(e) => println!("Not saved ({e}), so avowatt advise won't use it."),
    }
}

fn regime_note(mean_w: f64) -> String {
    let pl1 = limits::effective_pl1(&limits::read(&crate::powercap()));
    let regime = limits::regime(Some(mean_w), pl1);
    match pl1 {
        Some(pl1) => format!(
            "Mean power without the action {mean_w:.2} W, power limit (PL1) {pl1:.1} W: {}.",
            regime.label()
        ),
        None => format!("Mean power without the action {mean_w:.2} W; power limit unreadable."),
    }
}

pub fn verify(o: &Options) -> Result<(), String> {
    let pid = o.pid.expect("parser requires --pid");
    let target = open_target(pid)?;
    let mut meter = meter()?;
    let raw_name = target.name.clone();
    let name = sanitize(&raw_name);
    let minutes = (o.pairs as u64 * 2 * o.block) as f64 / 60.0;
    eprintln!(
        "Pausing {name} (pid {pid}) in {} random pairs of {}s blocks with and without the pause, about {minutes:.0} min.\n\
         The first {}s of every block are discarded. It is resumed at the end, or if avowatt stops.",
        o.pairs, o.block, o.discard
    );
    let mut pause = Pause::new(target, &actuator::self_watchdog())
        .map_err(|e| format!("can't start the watchdog: {e}"))?;
    let seed = seed(o);
    let mut board = Board::new();
    let mut view = |pairs: &[(f64, f64)], total: usize| {
        if board.live() {
            let lines = show::verify_frame(&board, pairs, total, o.block, seed);
            board.draw(&lines);
        } else {
            show::log("pairs", pairs.len(), total);
        }
    };
    view(&[], o.pairs);
    let result = experiment::switchback(
        &mut meter,
        &mut pause,
        o.pairs,
        Duration::from_secs(o.block),
        Duration::from_secs(o.discard),
        seed,
        &mut view,
    );
    drop(pause);
    let r =
        result.map_err(|e| format!("measurement stopped: {e} (the process may have exited)"))?;
    let e = r.estimate.ok_or("not enough data")?;
    let off: f64 = r.pairs.iter().map(|p| p.0).sum::<f64>() / r.pairs.len() as f64;
    println!("\navowatt verify: pausing {name} (pid {pid})");
    println!("Change in CPU package power: saving {}", describe(&e));
    println!(
        "{}",
        if e.lo_w > 0.0 {
            "Pausing it lowered package power."
        } else if e.hi_w < 0.0 {
            "Pausing it raised package power."
        } else {
            "No change detected: the interval includes zero."
        }
    );
    println!("{}", regime_note(off));
    println!(
        "Measured: package power from RAPL. Holds for this machine and this moment's workload."
    );
    save(&raw_name, Method::Verify, e);
    Ok(())
}

fn print_lockin(label: &str, r: &LockIn) {
    match r.estimate {
        Some(e) => println!("{label}: saving {}", describe(&e)),
        None => println!("{label}: not enough steady slots"),
    }
    if let Some(f) = r.first_stage {
        let big = if f.f.is_finite() {
            format!("{:.0}", f.f)
        } else {
            "very large".into()
        };
        println!(
            "  first stage: pausing cut the target's CPU use by {:.0}% of one CPU (F = {big}, {})",
            f.cpu_drop * 100.0,
            if f.strong() { "strong" } else { "weak" }
        );
        match r.watts_per_cpu() {
            Some(k) => println!("  that is {k:.1} W per CPU of the target's own work"),
            None => println!(
                "  its own CPU use barely changed, so any effect works through other processes \
                 (or is noise); no watts-per-CPU figure"
            ),
        }
    }
}

pub fn lockin(o: &Options) -> Result<(), String> {
    let pid = o.pid.expect("parser requires --pid");
    let target = open_target(pid)?;
    let mut meter = meter()?;
    let raw_name = target.name.clone();
    let name = sanitize(&raw_name);
    let slots = (o.seconds * 1000 / o.slot_ms) as usize;
    eprintln!(
        "Pausing {name} (pid {pid}) in a random pattern of {}ms slots for {}s.",
        o.slot_ms, o.seconds
    );
    let mut pause = Pause::new(target, &actuator::self_watchdog())
        .map_err(|e| format!("can't start the watchdog: {e}"))?;
    let seed = seed(o);
    let result = experiment::lockin(
        &mut meter,
        &mut pause,
        slots,
        Duration::from_millis(o.slot_ms),
        SETTLE,
        seed,
        &mut lockin_view(&name, slots, o.slot_ms, seed),
    );
    drop(pause);
    let r =
        result.map_err(|e| format!("measurement stopped: {e} (the process may have exited)"))?;
    println!("\navowatt lockin: {name} (pid {pid})");
    print_lockin("Predicted change in package power", &r);
    if r.usable() {
        println!(
            "Precise enough to use as a prediction. Confirm with: sudo avowatt verify --pid {pid}"
        );
        save(
            &raw_name,
            Method::Lockin,
            r.estimate.expect("usable implies an estimate"),
        );
    } else {
        println!(
            "Not precise enough to use (needs a positive saving with an interval within ±{:.0}% of it). \
             Light processes need longer runs, or use avowatt verify.",
            experiment::LOCKIN_MAX_RATIO * 100.0
        );
    }
    Ok(())
}

struct Spinner(Child);

impl Drop for Spinner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// CPU used by every other process over one second, in percent of one CPU.
fn other_load_percent() -> f64 {
    let mut sampler = Sampler::new(Path::new("/proc"), &crate::powercap());
    std::thread::sleep(Duration::from_secs(1));
    let tick = sampler.tick();
    let (me, hz) = (std::process::id(), sys::clock_ticks_per_second());
    tick.processes
        .iter()
        .filter(|p| p.id.0 != me)
        .map(|p| p.ticks as f64 / hz / tick.seconds * 100.0)
        .sum()
}

pub fn selftest() -> Result<(), String> {
    let mut meter = meter()?;
    let load = other_load_percent();
    if load > 30.0 {
        eprintln!(
            "Warning: other programs are using {load:.0}% of a CPU. They change the CPU's speed and power, \
             so the self-test may fail. Close them for a clean result."
        );
    }
    let spinner = Spinner(
        Command::new("/proc/self/exe")
            .arg("__spin")
            .spawn()
            .map_err(|e| format!("can't start the test load: {e}"))?,
    );
    // Not pinned: the scheduler puts it on an idle physical core. Pinning can land it on the SMT
    // sibling of a busy core, where pausing it saves little.
    let pid = spinner.0.id();
    let target = Target::open(Path::new("/proc"), pid, Some(sys::effective_uid()))
        .map_err(|r| r.to_string())?;
    let slot = Duration::from_millis(250);
    eprintln!(
        "Lock-in self-test: one busy loop, 60s paused in a random pattern, then 60s placebo."
    );
    let mut pause = Pause::new(target, &actuator::self_watchdog()).map_err(|e| e.to_string())?;
    let real = experiment::lockin(
        &mut meter,
        &mut pause,
        240,
        slot,
        SETTLE,
        42,
        &mut lockin_view("real", 240, 250, 42),
    )
    .map_err(|e| e.to_string())?;
    drop(pause);
    let placebo = experiment::lockin(
        &mut meter,
        &mut Placebo,
        240,
        slot,
        SETTLE,
        42,
        &mut lockin_view("placebo", 240, 250, 42),
    )
    .map_err(|e| e.to_string())?;
    drop(spinner);
    print_lockin("real", &real);
    print_lockin("placebo", &placebo);
    let real_ok = real
        .estimate
        .is_some_and(|e| e.saving_w > 0.0 && e.resolved(SELFTEST_MAX_RATIO))
        && real.first_stage.is_some_and(|f| f.strong());
    let placebo_ok = placebo.estimate.is_some_and(|e| e.covers_zero());
    println!(
        "real effect resolved within ±{:.0}% with a strong first stage: {}\nplacebo interval includes zero: {}",
        SELFTEST_MAX_RATIO * 100.0,
        if real_ok { "PASS" } else { "FAIL" },
        if placebo_ok { "PASS" } else { "FAIL" }
    );
    if real_ok && placebo_ok {
        Ok(())
    } else {
        Err("self-test failed: lock-in is not reliable on this machine right now (other load, or a noisy counter)".into())
    }
}

pub fn calibrate(seconds: usize) -> Result<(), String> {
    let mut meter = meter()?;
    let source = PowerSource::detect(Path::new("/sys/class/power_supply"));
    eprintln!("Measuring idle power for {seconds}s. Leave the machine alone.");
    let mut board = Board::new();
    let mut view = |watts: &[f64], total: usize| {
        if board.live() {
            let lines = show::calibrate_frame(&board, watts, total);
            board.draw(&lines);
        } else {
            show::log("seconds", watts.len(), total);
        }
    };
    let c = experiment::calibrate(&mut meter, seconds, &mut view).map_err(|e| e.to_string())?;
    println!(
        "Idle package power {:.2} W, varying by {:.1}% (accepted below {:.0}%).",
        c.mean_w,
        c.cv * 100.0,
        experiment::CALIBRATION_MAX_CV * 100.0
    );
    if !c.accepted() {
        return Err("power wasn't steady enough to use as the idle floor; close other programs and try again".into());
    }
    let dir = store::dir();
    let mut floors = store::load_floors(&dir);
    floors.set(source, c.mean_w);
    store::save_floors(&dir, &floors)
        .map_err(|e| format!("couldn't save the floor to {}: {e}", dir.display()))?;
    println!(
        "Saved as the {} floor. Energy above it is shared among processes.",
        match source {
            PowerSource::Ac => "mains",
            PowerSource::Battery => "battery",
        }
    );
    Ok(())
}
