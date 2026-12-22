mod doctor;
mod hud;
mod live;
mod measure;
mod show;
mod text;

use std::path::Path;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

use avowatt_core::sampler::{Sampler, Sort, sanitize};

const USAGE: &str = "\
avowatt: find which processes use the most CPU, memory, disk and energy

usage:
  avowatt [live]    [--sort KEY] [--seconds N]            live view (default), q quits
  avowatt top       [--sort KEY] [--seconds N] [--rows N] [--json]
  avowatt advise    [--seconds N] [--finite NAME]...      recommendations
  avowatt doctor                                          what this machine supports
  avowatt verify    --pid PID [--pairs N] [--block S] [--discard S] [--seed N]
                    [--out FILE]                          measure what pausing PID saves
  avowatt lockin    --pid PID [--seconds N] [--slot-ms N] [--seed N]
                    (verify and lockin: --throttle PERCENT limits PID to that much of a CPU
                    with cgroup cpu.max instead of pausing it; --out FILE saves every
                    reading as JSON)
  avowatt lockin    selftest                              check the method on a test load
  avowatt calibrate --idle [--seconds N]                  measure the idle power floor
  avowatt record    DIR [--seconds N]                     save samples to a new directory
  avowatt replay    DIR [--sort KEY] [--rows N] [--json]  the top table from a recording
  avowatt --help | --version

KEY is cpu, mem, io or energy. Energy, verify, lockin and calibrate need read access to the
RAPL energy counter, which is root-only by default: run them with sudo.";

/// Fewer lock-in slots than this often leave a batch with only paused or only running slots, and
/// then there is no interval: at 24 slots that happened in 73% of simulated runs.
const MIN_SLOTS: u64 = 60;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Command {
    Live,
    Top,
    Advise,
    Doctor,
    Verify,
    Lockin,
    Selftest,
    Calibrate,
    Record,
    Replay,
    Help,
    Version,
}

#[derive(Debug, PartialEq)]
pub struct Options {
    command: Command,
    sort: Sort,
    seconds: u64,
    rows: usize,
    json: bool,
    finite: Vec<String>,
    pub pid: Option<u32>,
    pub pairs: usize,
    pub block: u64,
    pub discard: u64,
    pub slot_ms: u64,
    pub seed: Option<u64>,
    /// Limit the target to this percent of one CPU instead of pausing it.
    pub throttle: Option<u32>,
    /// Where to save every reading of a measurement.
    pub out: Option<std::path::PathBuf>,
    idle: bool,
    dir: Option<std::path::PathBuf>,
}

fn number<T: std::str::FromStr + PartialOrd>(
    flag: &str,
    value: &str,
    lo: T,
    hi: T,
) -> Result<T, String> {
    value
        .parse()
        .ok()
        .filter(|n| *n >= lo && *n <= hi)
        .ok_or_else(|| format!("invalid value for {flag}: {value}"))
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut args = args.into_iter().peekable();
    let command = match args.peek().map(String::as_str) {
        Some("live") => Command::Live,
        Some("top") => Command::Top,
        Some("advise") => Command::Advise,
        Some("doctor") => Command::Doctor,
        Some("verify") => Command::Verify,
        Some("lockin") => Command::Lockin,
        Some("calibrate") => Command::Calibrate,
        Some("record") => Command::Record,
        Some("replay") => Command::Replay,
        Some("-h" | "--help" | "help") => Command::Help,
        Some("-V" | "--version") => Command::Version,
        Some(other) if !other.starts_with("--") => return Err(format!("unknown command: {other}")),
        _ => Command::Live,
    };
    if args
        .peek()
        .is_some_and(|a| !a.starts_with("--") || command != Command::Live)
    {
        args.next();
    }
    let mut o = Options {
        command,
        sort: Sort::Cpu,
        seconds: match command {
            Command::Advise => 15,
            Command::Lockin => 60,
            Command::Calibrate | Command::Record => 60,
            Command::Live => 0,
            _ => 5,
        },
        rows: 15,
        json: false,
        finite: Vec::new(),
        pid: None,
        pairs: 12,
        block: 60,
        discard: 10,
        slot_ms: 250,
        seed: None,
        throttle: None,
        out: None,
        idle: false,
        dir: None,
    };
    if matches!(command, Command::Record | Command::Replay) {
        o.dir = args.next_if(|a| !a.starts_with("--")).map(Into::into);
        if o.dir.is_none() {
            return Err("a directory is required".into());
        }
    }
    if command == Command::Lockin && args.peek().map(String::as_str) == Some("selftest") {
        args.next();
        o.command = Command::Selftest;
    }
    while let Some(flag) = args.next() {
        let allowed: &[&str] = match o.command {
            Command::Live => &["--sort", "--seconds"],
            Command::Top => &["--sort", "--seconds", "--rows", "--json"],
            Command::Advise => &["--seconds", "--finite"],
            Command::Verify => &[
                "--pid",
                "--pairs",
                "--block",
                "--discard",
                "--seed",
                "--throttle",
                "--out",
            ],
            Command::Lockin => &[
                "--pid",
                "--seconds",
                "--slot-ms",
                "--seed",
                "--throttle",
                "--out",
            ],
            Command::Calibrate => &["--idle", "--seconds"],
            Command::Record => &["--seconds"],
            Command::Replay => &["--sort", "--rows", "--json"],
            Command::Doctor | Command::Selftest | Command::Help | Command::Version => &[],
        };
        if !allowed.contains(&flag.as_str()) {
            return Err(format!("unexpected argument: {flag}"));
        }
        match flag.as_str() {
            "--json" => {
                o.json = true;
                continue;
            }
            "--idle" => {
                o.idle = true;
                continue;
            }
            _ => {}
        }
        let value = args.next().ok_or(format!("{flag} needs a value"))?;
        let v = value.as_str();
        match flag.as_str() {
            "--sort" => {
                o.sort = match v {
                    "cpu" => Sort::Cpu,
                    "mem" => Sort::Memory,
                    "io" => Sort::Io,
                    "energy" => Sort::Energy,
                    _ => return Err(format!("invalid value for --sort: {v}")),
                }
            }
            "--seconds" if o.command == Command::Record => {
                o.seconds = number(&flag, v, 1, 7 * 86_400)?
            }
            "--seconds" => o.seconds = number(&flag, v, 1, 3600)?,
            "--rows" => o.rows = number(&flag, v, 0, usize::MAX)?,
            "--out" => o.out = Some(value.into()),
            "--finite" => o.finite.push(value),
            "--pid" => o.pid = Some(number(&flag, v, 1, u32::MAX)?),
            "--pairs" => o.pairs = number(&flag, v, 2, 100)?,
            "--block" => o.block = number(&flag, v, 2, 600)?,
            "--discard" => o.discard = number(&flag, v, 0, 599)?,
            "--slot-ms" => o.slot_ms = number(&flag, v, 50, 5000)?,
            "--seed" => o.seed = Some(number(&flag, v, 0, u64::MAX)?),
            "--throttle" => o.throttle = Some(number(&flag, v, 1, 99)?),
            _ => unreachable!("flag list and match agree"),
        }
    }
    match o.command {
        Command::Verify | Command::Lockin if o.pid.is_none() => Err("--pid is required".into()),
        Command::Verify if o.discard >= o.block => Err("--discard must be shorter than --block".into()),
        Command::Lockin if o.seconds * 1000 / o.slot_ms < MIN_SLOTS => {
            Err(format!("--seconds is too short for that --slot-ms (need at least {MIN_SLOTS} slots)"))
        }
        Command::Calibrate if !o.idle => Err(
            "calibrate needs --idle, to confirm the machine is idle: close other programs and don't touch it while it measures"
                .into(),
        ),
        _ => Ok(o),
    }
}

/// The cgroup v2 mount. `AVOWATT_CGROUP` points elsewhere, for tests.
pub fn cgroup_root() -> std::path::PathBuf {
    std::env::var_os("AVOWATT_CGROUP").map_or_else(|| "/sys/fs/cgroup".into(), Into::into)
}

/// Where the RAPL counters live. `AVOWATT_POWERCAP` points elsewhere, for tests with a fake counter.
pub fn powercap() -> std::path::PathBuf {
    std::env::var_os("AVOWATT_POWERCAP").map_or_else(|| "/sys/class/powercap".into(), Into::into)
}

fn hidden(args: &[String]) -> Option<ExitCode> {
    match args.first().map(String::as_str) {
        Some("__restore") => {
            let pid = args.get(1)?.parse().ok()?;
            let start = args.get(2)?.parse().ok()?;
            let _ = avowatt_core::actuator::watchdog_main(Path::new("/proc"), pid, start);
            Some(ExitCode::SUCCESS)
        }
        Some("__unthrottle") => {
            let (leaf, original) = (args.get(1)?, args.get(2)?);
            let _ =
                avowatt_core::actuator::cgroup_watchdog_main(Path::new(leaf), Path::new(original));
            Some(ExitCode::SUCCESS)
        }
        Some("__spin") => loop {
            std::hint::black_box(0u64.wrapping_add(1));
        },
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = hidden(&args) {
        return code;
    }
    let o = match parse(args) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("avowatt: {msg}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match o.command {
        Command::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Command::Version => {
            println!("avowatt {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Doctor => {
            print!("{}", doctor::report(Path::new("/proc"), Path::new("/sys")));
            Ok(())
        }
        Command::Verify => measure::verify(&o),
        Command::Lockin => measure::lockin(&o),
        Command::Selftest => measure::selftest(),
        Command::Calibrate => measure::calibrate(o.seconds as usize),
        Command::Live => {
            let sampler = Sampler::new(Path::new("/proc"), &powercap());
            live::run(
                sampler,
                o.sort,
                (o.seconds > 0).then(|| Duration::from_secs(o.seconds)),
            )
            .map_err(|e| e.to_string())
        }
        Command::Top | Command::Advise => {
            snapshot(&o);
            Ok(())
        }
        Command::Record => record(&o),
        Command::Replay => replay(&o),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("avowatt: {e}");
            ExitCode::FAILURE
        }
    }
}

fn record(o: &Options) -> Result<(), String> {
    use avowatt_core::recording::{Manifest, Writer};
    use avowatt_core::store::PowerSource;
    let dir = o.dir.as_deref().expect("parser requires a directory");
    let mut sampler = Sampler::new(Path::new("/proc"), &powercap());
    let manifest = Manifest::describe(
        &sampler,
        &powercap(),
        PowerSource::detect(Path::new("/sys/class/power_supply")),
    );
    let mut writer = Writer::create(dir, &manifest)
        .map_err(|e| format!("can't start a recording in {}: {e}", dir.display()))?;
    eprintln!(
        "Recording {}s into {} (Ctrl-C stops it early; everything up to then is kept).",
        o.seconds,
        dir.display()
    );
    if manifest.energy != avowatt_core::sampler::EnergyStatus::Available {
        eprintln!("{}", text::energy_note(manifest.energy));
    }
    for _ in 0..o.seconds {
        sleep(Duration::from_secs(1));
        writer
            .push(&sampler.tick())
            .map_err(|e| format!("can't write the recording: {e}"))?;
    }
    eprintln!("Done. Look at it with: avowatt replay {}", dir.display());
    Ok(())
}

fn replay(o: &Options) -> Result<(), String> {
    let dir = o.dir.as_deref().expect("parser requires a directory");
    let r = avowatt_core::recording::Recording::open(dir)?;
    let m = &r.manifest;
    eprintln!(
        "Recording made by avowatt {} on kernel {}, {} intervals.",
        sanitize(&m.tool_version),
        sanitize(&m.kernel),
        r.ticks.len()
    );
    let mut summary = r.summarize();
    summary.collapse_kernel_threads();
    summary.sort(o.sort);
    print!(
        "{}",
        if o.json {
            text::json(&summary, m.energy, o.rows)
        } else {
            text::table(&summary, m.energy, o.rows)
        }
    );
    Ok(())
}

fn snapshot(o: &Options) {
    let mut sampler = Sampler::new(Path::new("/proc"), &powercap());
    sampler.set_finite_jobs(o.finite.clone());
    let ticks: Vec<_> = (0..o.seconds)
        .map(|_| {
            sleep(Duration::from_secs(1));
            sampler.tick()
        })
        .collect();
    let mut summary = sampler.summarize(&ticks);
    let status = sampler.energy_status();
    let out = if o.command == Command::Advise {
        summary.sort(Sort::Cpu);
        text::advice(&summary, &sampler.advice(&summary))
    } else {
        summary.collapse_kernel_threads();
        summary.sort(o.sort);
        if o.json {
            text::json(&summary, status, o.rows)
        } else {
            text::table(&summary, status, o.rows)
        }
    };
    print!("{out}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Options, String> {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn defaults_to_live() {
        assert_eq!(p("").unwrap().command, Command::Live);
        let o = p("--sort mem").unwrap();
        assert_eq!((o.command, o.sort), (Command::Live, Sort::Memory));
        assert_eq!(p("live --sort io").unwrap().sort, Sort::Io);
    }

    #[test]
    fn top_and_advise_flags() {
        let o = p("top --json --seconds 2 --rows 3").unwrap();
        assert_eq!((o.json, o.seconds, o.rows), (true, 2, 3));
        assert_eq!(
            p("advise --finite a --finite b").unwrap().finite,
            vec!["a", "b"]
        );
    }

    #[test]
    fn measurement_commands() {
        let o = p("verify --pid 42 --pairs 4 --block 20 --discard 5 --seed 9").unwrap();
        assert_eq!(
            (o.pid, o.pairs, o.block, o.discard, o.seed),
            (Some(42), 4, 20, 5, Some(9))
        );
        let o = p("verify --pid 1").unwrap();
        assert_eq!(
            (o.pairs, o.block, o.discard),
            (12, 60, 10),
            "defaults from the design"
        );
        assert_eq!(p("lockin --pid 3").unwrap().seconds, 60);
        assert!(p("lockin --pid 5 --seconds 15 --slot-ms 250").is_ok());
        assert_eq!(p("lockin --pid 3").unwrap().throttle, None);
        assert_eq!(
            p("verify --pid 3 --throttle 50").unwrap().throttle,
            Some(50)
        );
        assert_eq!(p("lockin selftest").unwrap().command, Command::Selftest);
        assert_eq!(p("calibrate --idle").unwrap().command, Command::Calibrate);
        assert_eq!(p("doctor").unwrap().command, Command::Doctor);
        let o = p("record run1 --seconds 86400").unwrap();
        assert_eq!(
            (o.command, o.dir.as_deref(), o.seconds),
            (Command::Record, Some(Path::new("run1")), 86_400)
        );
        let o = p("replay run1 --sort energy --json").unwrap();
        assert_eq!(
            (o.command, o.sort, o.json),
            (Command::Replay, Sort::Energy, true)
        );
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            "frob",
            "top --sort x",
            "top --seconds 0",
            "top --rows",
            "advise --json",
            "live x",
            "verify",
            "verify --pid 0",
            "verify --pid 5 --block 10 --discard 10",
            "lockin",
            "lockin --pid 5 --seconds 14 --slot-ms 250",
            "top --out x",
            "calibrate",
            "doctor --json",
            "verify --pid 5 --pairs 1",
            "lockin selftest --pid 3",
            "lockin --pid 3 --throttle 0",
            "lockin --pid 3 --throttle 100",
            "top --throttle 50",
            "record",
            "record --seconds 5",
            "replay run1 --seconds 5",
            "top --seconds 86400",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn help_and_version() {
        assert_eq!(p("--help").unwrap().command, Command::Help);
        assert_eq!(p("--version").unwrap().command, Command::Version);
    }
}
