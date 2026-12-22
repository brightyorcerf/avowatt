//! Runs the real binary.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn avowatt() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_avowatt"));
    c.env("AVOWATT_STATE_DIR", temp("state"));
    c
}

fn run(args: &[&str]) -> Output {
    avowatt().args(args).output().unwrap()
}

/// Inside cargo's per-target scratch folder, so tests leave nothing in /tmp.
fn temp(tag: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{tag}-{}", std::process::id()))
}

fn state(pid: u32) -> char {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    s[s.rfind(')').unwrap() + 2..].chars().next().unwrap()
}

fn wait_for(pid: u32, want: char) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if state(pid) == want {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn start_time(pid: u32) -> String {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    s[s.rfind(')').unwrap() + 2..]
        .split_whitespace()
        .nth(19)
        .unwrap()
        .to_string()
}

fn sleeper() -> Child {
    Command::new("sleep").arg("60").spawn().unwrap()
}

/// A powercap tree with one package counter that never moves.
fn fake_powercap() -> PathBuf {
    let root = temp("cap");
    let zone = root.join("intel-rapl:0");
    fs::create_dir_all(&zone).unwrap();
    fs::write(zone.join("name"), "package-0\n").unwrap();
    fs::write(zone.join("energy_uj"), "1000\n").unwrap();
    fs::write(zone.join("max_energy_range_uj"), "262143328850\n").unwrap();
    root
}

#[test]
fn help_version_and_exit_codes() {
    let o = run(&["--help"]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("avowatt verify"));
    assert!(String::from_utf8_lossy(&run(&["--version"]).stdout).starts_with("avowatt 0."));
    let bad = run(&["frobnicate"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown command"));
}

#[test]
fn top_json_is_valid_and_says_why_energy_is_missing() {
    let o = avowatt()
        .args(["top", "--json", "--seconds", "1", "--rows", "3"])
        .env("AVOWATT_POWERCAP", temp("none"))
        .output()
        .unwrap();
    assert!(o.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert!(doc["energy"].is_null());
    assert!(
        doc["energy_missing_reason"]
            .as_str()
            .unwrap()
            .contains("no RAPL")
    );
    assert!(doc["processes"].as_array().unwrap().len() <= 3);
}

#[test]
fn top_with_a_fake_counter_shows_energy_rows() {
    let o = avowatt()
        .args(["top", "--json", "--seconds", "2", "--rows", "1000"])
        .env("AVOWATT_POWERCAP", fake_powercap())
        .output()
        .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let e = &doc["energy"];
    assert_eq!(e["source"], "rapl-package");
    assert_eq!(e["measured_j"], 0.0);
    assert!(
        doc["processes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["energy_j"].is_number())
    );
}

#[test]
fn doctor_reports_without_root() {
    let o = run(&["doctor"]);
    assert!(o.status.success());
    let out = String::from_utf8_lossy(&o.stdout);
    for label in [
        "kernel",
        "package energy",
        "effective PL1",
        "pausing processes",
    ] {
        assert!(out.contains(label), "missing {label}: {out}");
    }
}

#[test]
fn verify_refuses_other_users_and_itself() {
    if unsafe_is_root() {
        return;
    }
    let o = run(&["verify", "--pid", "1"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("won't act on pid 1"));
}

fn unsafe_is_root() -> bool {
    fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .is_some_and(|l| l.split_whitespace().nth(1) == Some("0"))
}

#[test]
fn restore_helper_resumes_when_its_input_closes() {
    let mut target = sleeper();
    let pid = target.id();
    Command::new("kill")
        .args(["-STOP", &pid.to_string()])
        .status()
        .unwrap();
    assert!(wait_for(pid, 'T'));
    let mut helper = avowatt()
        .args(["__restore", &pid.to_string(), &start_time(pid)])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state(pid), 'T', "must not resume before its input closes");
    helper.stdin.take().unwrap().write_all(b"").unwrap();
    helper.wait().unwrap();
    assert!(wait_for(pid, 'S'));
    target.kill().unwrap();
    target.wait().unwrap();
}

#[test]
fn restore_helper_ignores_a_reused_pid() {
    let mut target = sleeper();
    let pid = target.id();
    Command::new("kill")
        .args(["-STOP", &pid.to_string()])
        .status()
        .unwrap();
    let wrong = (start_time(pid).parse::<u64>().unwrap() + 1).to_string();
    let mut helper = avowatt()
        .args(["__restore", &pid.to_string(), &wrong])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    drop(helper.stdin.take());
    helper.wait().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        state(pid),
        'T',
        "a different start time is a different process"
    );
    target.kill().unwrap();
    target.wait().unwrap();
}

#[test]
fn verify_killed_mid_run_leaves_the_target_running() {
    let mut target = sleeper();
    let pid = target.id();
    let mut v = avowatt()
        .args([
            "verify",
            "--pid",
            &pid.to_string(),
            "--pairs",
            "20",
            "--block",
            "2",
            "--discard",
            "1",
            "--seed",
            "1",
        ])
        .env("AVOWATT_POWERCAP", fake_powercap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_for(pid, 'T'), "verify never paused the target");
    v.kill().unwrap();
    v.wait().unwrap();
    assert!(
        wait_for(pid, 'S'),
        "target left paused after avowatt was killed"
    );
    target.kill().unwrap();
    target.wait().unwrap();
}

#[test]
fn verify_completes_and_records_with_a_fake_counter() {
    let mut target = sleeper();
    let pid = target.id();
    let dir = temp("verify-state");
    let o = avowatt()
        .args([
            "verify",
            "--pid",
            &pid.to_string(),
            "--pairs",
            "2",
            "--block",
            "2",
            "--discard",
            "1",
            "--seed",
            "1",
        ])
        .env("AVOWATT_POWERCAP", fake_powercap())
        .env("AVOWATT_STATE_DIR", &dir)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(out.contains("No change detected"), "{out}");
    assert_eq!(state(pid), 'S');
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("effects.json")).unwrap()).unwrap();
    assert_eq!(saved[0]["name"], "sleep");
    assert_eq!(saved[0]["method"], "verify");
    target.kill().unwrap();
    target.wait().unwrap();
    let _ = fs::remove_dir_all(dir);
}
