//! Runs the real binary.

use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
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

/// A stopped avowatt can't resume its target, and its watchdog only acts once avowatt is gone.
#[test]
fn ctrl_z_does_not_leave_the_target_paused() {
    let mut target = sleeper();
    let pid = target.id();
    let mut v = avowatt()
        .args(["verify", "--pid", &pid.to_string(), "--pairs", "20"])
        .args(["--block", "2", "--discard", "1", "--seed", "1"])
        .env("AVOWATT_POWERCAP", fake_powercap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    assert!(wait_for(pid, 'T'), "verify never paused the target");
    Command::new("kill")
        .args(["-TSTP", &v.id().to_string()])
        .status()
        .unwrap();
    let resumed = wait_for(pid, 'S');
    v.kill().unwrap();
    v.wait().unwrap();
    target.kill().unwrap();
    target.wait().unwrap();
    assert!(resumed, "target stayed paused after Ctrl-Z");
}

#[test]
fn advise_does_not_print_escape_codes_from_the_results_file() {
    let mut busy = Command::new(env!("CARGO_BIN_EXE_avowatt"))
        .arg("__spin")
        .spawn()
        .unwrap();
    let dir = temp("planted-state");
    fs::create_dir_all(&dir).unwrap();
    let planted = serde_json::json!([{
        "name": "avowatt", "method": "verify", "action": "limit to \u{1b}[31mX",
        "estimate": {"saving_w": 5.0, "lo_w": 4.0, "hi_w": 6.0, "n": 6},
        "power_source": "ac", "measured_at": 1,
    }]);
    let sources = ["ac", "battery"].map(|s| {
        let mut e = planted[0].clone();
        e["power_source"] = s.into();
        e
    });
    let json = serde_json::to_vec(&sources.to_vec()).unwrap();
    fs::write(dir.join("effects.json"), json).unwrap();
    let o = avowatt()
        .args(["advise", "--seconds", "2"])
        .env("AVOWATT_STATE_DIR", &dir)
        .output()
        .unwrap();
    busy.kill().unwrap();
    busy.wait().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("limiting it to ?[31mX"), "{out}");
    assert!(!out.contains('\u{1b}'), "{out:?}");
}

#[test]
fn verify_completes_and_records_with_a_fake_counter() {
    let mut target = sleeper();
    let pid = target.id();
    let dir = temp("verify-state");
    fs::create_dir_all(&dir).unwrap();
    let raw = dir.join("raw.json");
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
            "--out",
            raw.to_str().unwrap(),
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
    let doc: serde_json::Value = serde_json::from_slice(&fs::read(&raw).unwrap()).unwrap();
    assert_eq!(doc["readings"].as_array().unwrap().len(), 4, "{doc}");
    assert_eq!(doc["seed"], 1);
    assert!(doc["readings"][0]["watts"].is_number());
    assert!(doc["readings"][0]["applied"].is_boolean());
    let again = avowatt()
        .args(["verify", "--pid", &pid.to_string(), "--out"])
        .arg(&raw)
        .env("AVOWATT_POWERCAP", fake_powercap())
        .output()
        .unwrap();
    assert!(!again.status.success(), "--out must not overwrite a file");
    assert_eq!(state(pid), 'S');
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("effects.json")).unwrap()).unwrap();
    assert_eq!(saved[0]["name"], "sleep");
    assert_eq!(saved[0]["method"], "verify");
    target.kill().unwrap();
    target.wait().unwrap();
    let _ = fs::remove_dir_all(dir);
}

fn helper(name: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../packaging")
            .join(name),
    );
    c
}

/// A fake /sys with one powercap zone, owned by us, as the kernel would make it (root-only).
fn fake_sysfs(tag: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let sys = temp(tag);
    let zone = sys.join("devices/virtual/powercap/intel-rapl/intel-rapl:0");
    fs::create_dir_all(&zone).unwrap();
    fs::write(zone.join("energy_uj"), "5\n").unwrap();
    fs::set_permissions(zone.join("energy_uj"), fs::Permissions::from_mode(0o400)).unwrap();
    (sys, zone)
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn my_group() -> String {
    let out = Command::new("id").arg("-gn").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn powercap_grant_opens_a_real_counter_to_the_group() {
    let (sys, zone) = fake_sysfs("grant");
    let out = helper("powercap-grant")
        .env("AVOWATT_SYSFS", &sys)
        .env("AVOWATT_GROUP", my_group())
        .arg(&zone)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(mode(&zone.join("energy_uj")), 0o440);
    fs::remove_dir_all(&sys).unwrap();
}

#[test]
fn powercap_grant_refuses_anything_that_is_not_a_powercap_counter() {
    use std::os::unix::fs::PermissionsExt;
    let (sys, zone) = fake_sysfs("refuse");
    // A file elsewhere, and a zone whose energy_uj is a link to it.
    let outside = temp("refuse-outside");
    fs::create_dir_all(&outside).unwrap();
    let target = outside.join("energy_uj");
    fs::write(&target, "x").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    let linked = sys.join("devices/virtual/powercap/intel-rapl/intel-rapl:1");
    fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(&target, linked.join("energy_uj")).unwrap();

    for bad in [&outside, &linked] {
        let out = helper("powercap-grant")
            .env("AVOWATT_SYSFS", &sys)
            .env("AVOWATT_GROUP", my_group())
            .arg(bad)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{bad:?} was accepted");
        assert!(String::from_utf8_lossy(&out.stderr).contains("refusing"));
    }
    assert_eq!(mode(&target), 0o600, "the outside file was left alone");
    assert_eq!(
        mode(&zone.join("energy_uj")),
        0o400,
        "the real counter was left alone"
    );
    fs::remove_dir_all(&sys).unwrap();
    fs::remove_dir_all(&outside).unwrap();
}

#[test]
fn setup_access_needs_root() {
    if Command::new("id").arg("-u").output().unwrap().stdout == b"0\n" {
        return;
    }
    let out = helper("setup-access").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("with sudo"));
}

#[test]
fn lockin_reports_a_weak_first_stage_and_saves_nothing_imprecise() {
    // `sleep` uses no CPU whether paused or not, so pausing it changes nothing about it, and the
    // fake counter shows no change in power either.
    let mut target = sleeper();
    let dir = temp("lockin-state");
    let o = avowatt()
        .args([
            "lockin",
            "--pid",
            &target.id().to_string(),
            "--seconds",
            "6",
            "--slot-ms",
            "100",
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
    assert!(
        out.contains("first stage: pausing cut the target's CPU use by 0%"),
        "{out}"
    );
    assert!(out.contains("weak"), "{out}");
    assert!(out.contains("no watts-per-CPU figure"), "{out}");
    assert!(out.contains("Not precise enough to use"), "{out}");
    assert!(
        !dir.join("effects.json").exists(),
        "an imprecise result must not be saved"
    );
    assert_eq!(state(target.id()), 'S');
    target.kill().unwrap();
    target.wait().unwrap();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn throttle_explains_that_it_needs_root() {
    if unsafe_is_root() {
        return;
    }
    let mut target = sleeper();
    let o = avowatt()
        .args([
            "lockin",
            "--pid",
            &target.id().to_string(),
            "--throttle",
            "50",
        ])
        .env("AVOWATT_POWERCAP", fake_powercap())
        .output()
        .unwrap();
    target.kill().unwrap();
    target.wait().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(err.contains("needs root"), "{err}");
}

#[test]
fn record_then_replay_gives_the_top_table_back() {
    let dir = temp("recording");
    let _ = std::fs::remove_dir_all(&dir);
    let rec = avowatt()
        .args(["record", dir.to_str().unwrap(), "--seconds", "2"])
        .env("AVOWATT_POWERCAP", fake_powercap())
        .output()
        .unwrap();
    assert!(
        rec.status.success(),
        "{}",
        String::from_utf8_lossy(&rec.stderr)
    );
    let lines = std::fs::read_to_string(dir.join("ticks.jsonl")).unwrap();
    assert_eq!(lines.lines().count(), 2);

    let again = avowatt()
        .args(["record", dir.to_str().unwrap(), "--seconds", "1"])
        .output()
        .unwrap();
    assert!(!again.status.success(), "must not overwrite a recording");

    let o = run(&["replay", dir.to_str().unwrap(), "--json", "--rows", "1000"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["energy"]["source"], "rapl-package");
    let me = std::process::id();
    assert!(
        doc["processes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pid"] == me),
        "the test process was running during the recording"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
