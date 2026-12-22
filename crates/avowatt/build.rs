//! Records the git commit in the binary, so a saved measurement names the code that made it.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=..");
    println!("cargo:rerun-if-changed=../../.git/logs/HEAD");
    let described = Command::new("git")
        .args(["describe", "--always", "--dirty", "--abbrev=12"])
        .args(["--exclude", "*"])
        .output();
    if let Ok(o) = described
        && o.status.success()
    {
        println!(
            "cargo:rustc-env=AVOWATT_COMMIT={}",
            String::from_utf8_lossy(&o.stdout).trim()
        );
    }
}
