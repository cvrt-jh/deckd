//! `deckpanel-check` host CLI: exit codes and output.

use std::path::PathBuf;
use std::process::{Command, Output};

const HA_URL: &str = "http://10.0.9.11:8123";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_deckpanel-check"))
        .args(args)
        .output()
        .expect("run deckpanel-check")
}

#[test]
fn check_cli_ok_and_error() {
    let good = fixture("good.toml");
    let out = run(&[good.to_str().expect("utf8 path"), "--ha-url", HA_URL]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.starts_with("config OK: "), "{stdout}");
    assert!(stdout.contains(" pages, "), "{stdout}");

    let shell = fixture("shell.toml");
    let out = run(&[shell.to_str().expect("utf8 path"), "--ha-url", HA_URL]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(!stdout.contains("config OK"), "{stdout}");
    assert!(!stdout.trim().is_empty(), "errors are printed");
}

#[test]
fn check_cli_usage_and_missing_file() {
    assert_eq!(run(&[]).status.code(), Some(2));
    assert_eq!(run(&["x.toml", "--url", HA_URL]).status.code(), Some(2));
    let missing = fixture("does-not-exist.toml");
    let out = run(&[missing.to_str().expect("utf8 path"), "--ha-url", HA_URL]);
    assert_eq!(out.status.code(), Some(1));
}
