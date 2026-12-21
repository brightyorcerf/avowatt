use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use avowatt_core::procfs::{self, CpuTotals, ProcSample};
use avowatt_core::{accounting, advice, rapl};

unsafe extern "C" {
    fn sysconf(name: i32) -> i64;
}
const SC_CLK_TCK: i32 = 2;
const SC_PAGESIZE: i32 = 30;

const USAGE: &str = "usage: avowatt top [--sort cpu|mem|io|energy] [--seconds N] [--rows N]\n       avowatt advise [--seconds N]";

#[derive(Default)]
struct Usage {
    comm: String,
    pid: u32,
    start_time: u64,
    kernel_thread: bool,
    ticks: u64,
    rss_pages: u64,
    io_bytes: Option<u64>,
}

struct Options {
    advise: bool,
    sort: String,
    seconds: u64,
    rows: usize,
}

fn options() -> Result<Options, String> {
    let mut args = std::env::args().skip(1);
    let advise = match args.next().as_deref() {
        Some("top") => false,
        Some("advise") => true,
        _ => return Err(USAGE.into()),
    };
    let seconds = if advise { 15 } else { 5 };
    let mut o = Options {
        advise,
        sort: "cpu".into(),
        seconds,
        rows: 15,
    };
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--sort" if ["cpu", "mem", "io", "energy"].contains(&value.as_str()) => o.sort = value,
            "--seconds" => o.seconds = value.parse().ok().filter(|&n| n > 0).ok_or(USAGE)?,
            "--rows" => o.rows = value.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE.into()),
        }
    }
    Ok(o)
}

/// Process names are untrusted: keep escape sequences away from the terminal.
fn sanitize(s: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars()
        .map(|c| if c.is_control() || bidi(c) { '?' } else { c })
        .collect()
}

fn totals() -> CpuTotals {
    fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| procfs::parse_cpu_totals(&s))
        .unwrap_or_default()
}

fn by_identity() -> HashMap<(u32, u64), ProcSample> {
    procfs::sample_all(Path::new("/proc"))
        .into_iter()
        .map(|p| ((p.pid, p.start_time), p))
        .collect()
}

fn print_advice(list: &[Usage], hz: f64, page: f64, elapsed: f64) {
    println!("Recommendations from {elapsed:.0}s of observation:\n");
    let mut found = false;
    for u in list
        .iter()
        .filter(|u| !u.kernel_thread && u.pid != std::process::id())
    {
        let large = u.rss_pages as f64 * page >= advice::LARGE_MEMORY_BYTES as f64;
        let observed = advice::Observed {
            cpu_percent: u.ticks as f64 / hz / elapsed * 100.0,
            io_bytes_per_s: u.io_bytes.map(|b| b as f64 / elapsed),
            private_bytes: large
                .then(|| procfs::private_bytes(Path::new("/proc"), u.pid, u.start_time))
                .flatten(),
        };
        for line in advice::advise(&observed) {
            found = true;
            println!("  {} (pid {}) {line}", sanitize(&u.comm), u.pid);
        }
    }
    if !found {
        println!("  Nothing to recommend.");
    }
    let hidden = list
        .iter()
        .filter(|u| !u.kernel_thread && u.io_bytes.is_none())
        .count();
    if hidden > 0 {
        println!("\n{hidden} processes belong to other users, so only their CPU use was checked.");
    }
}

fn main() {
    let o = match options() {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };
    // SAFETY: sysconf takes an integer and returns an integer.
    let (hz, page) = unsafe { (sysconf(SC_CLK_TCK) as f64, sysconf(SC_PAGESIZE) as f64) };

    let domains = rapl::packages(Path::new("/sys/class/powercap"));
    let read_energy = || {
        domains
            .iter()
            .map(|d| d.read_uj().ok())
            .collect::<Option<Vec<u64>>>()
    };
    let mut energy = read_energy().filter(|e| !e.is_empty());
    let has_energy = energy.is_some();

    let mut usage: HashMap<(u32, u64), Usage> = HashMap::new();
    let mut previous = by_identity();
    let mut cpu_before = totals();
    let (mut task_ticks, mut irq_ticks, mut joules, mut elapsed) = (0, 0, 0.0, 0.0);
    let mut floor_w = f64::INFINITY;
    let mut clock = Instant::now();

    for _ in 0..o.seconds {
        sleep(Duration::from_secs(1));
        let current = by_identity();
        let cpu_now = totals();
        let dt = clock.elapsed().as_secs_f64();
        clock = Instant::now();
        if let (Some(before), Some(after)) = (&energy, read_energy()) {
            let j: f64 = domains
                .iter()
                .zip(before.iter().zip(&after))
                .map(|(d, (&a, &b))| d.delta_joules(a, b))
                .sum();
            joules += j;
            floor_w = floor_w.min(j / dt);
            energy = Some(after);
        }
        elapsed += dt;
        task_ticks += cpu_now.task_ticks.saturating_sub(cpu_before.task_ticks);
        irq_ticks += cpu_now.irq_ticks.saturating_sub(cpu_before.irq_ticks);
        cpu_before = cpu_now;

        for (id, p) in &current {
            let Some(old) = previous.get(id) else {
                continue;
            };
            let u = usage.entry(*id).or_default();
            u.pid = p.pid;
            u.start_time = p.start_time;
            u.kernel_thread = p.kernel_thread;
            u.comm = p.comm.clone();
            u.ticks += p.cpu_ticks.saturating_sub(old.cpu_ticks);
            u.rss_pages = p.rss_pages.unwrap_or(0);
            if let (Some((r1, w1)), Some((r0, w0))) = (p.io_bytes, old.io_bytes) {
                *u.io_bytes.get_or_insert(0) += r1.saturating_sub(r0) + w1.saturating_sub(w0);
            }
        }
        previous = current;
    }

    let list: Vec<Usage> = usage.into_values().collect();
    if o.advise {
        print_advice(&list, hz, page, elapsed);
        return;
    }
    let ticks: Vec<u64> = list.iter().map(|u| u.ticks).collect();
    let split = has_energy
        .then(|| accounting::split(joules, floor_w, elapsed, task_ticks, irq_ticks, &ticks));

    let visible_io = list.iter().filter(|u| u.io_bytes.is_some()).count();
    let total_processes = list.len();
    let mut rows: Vec<(Usage, Option<f64>)> = list
        .into_iter()
        .enumerate()
        .map(|(i, u)| (u, split.as_ref().map(|s| s.process_j[i])))
        .collect();
    match o.sort.as_str() {
        "mem" => rows.sort_by_key(|r| std::cmp::Reverse(r.0.rss_pages)),
        "io" => rows.sort_by_key(|r| std::cmp::Reverse(r.0.io_bytes)),
        _ => rows.sort_by_key(|r| std::cmp::Reverse(r.0.ticks)),
    }

    println!(
        "{:>8}  {:<20} {:>7} {:>10} {:>10} {:>9}",
        "PID", "NAME", "CPU%", "RSS MB", "IO KB/s", "ENERGY J"
    );
    for (u, j) in rows.iter().take(o.rows) {
        let io = u.io_bytes.map_or("n/a".into(), |b| {
            format!("{:.1}", b as f64 / 1024.0 / elapsed)
        });
        println!(
            "{:>8}  {:<20} {:>7.1} {:>10.1} {:>10} {:>9}",
            u.pid,
            sanitize(&u.comm),
            u.ticks as f64 / hz / elapsed * 100.0,
            u.rss_pages as f64 * page / 1e6,
            io,
            j.map_or("n/a".into(), |j| format!("{j:.2}")),
        );
    }
    println!("\nI/O visible for {visible_io} of {total_processes} processes.");
    match split {
        Some(s) => println!(
            "CPU package energy over {elapsed:.1}s: {:.2} J = baseline {:.2} (provisional floor) + processes {:.2} + irq {:.2} + unattributed {:.2} + residual {:+.2}\nPer-process energy is an estimate (cputime-v1 split of measured energy).",
            s.measured_j,
            s.baseline_j,
            s.process_j.iter().sum::<f64>(),
            s.irq_j,
            s.unattributed_j,
            s.residual_j
        ),
        None if domains.is_empty() => println!("No RAPL package domain found: energy not shown."),
        None => println!("RAPL energy is root-only: run with sudo to see energy."),
    }
}
