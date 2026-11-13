//! P01-TS02: behavior of the built `brot` binary (R7.9, R4.6, R7.8).
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::str::{contains, starts_with};

fn brot() -> Command {
    let mut cmd = cargo_bin_cmd!("brot");
    cmd.timeout(Duration::from_secs(10))
        .env_remove("BROT_OUTPUT");
    cmd
}

#[test]
fn bare_invocation_prints_help_to_stdout() {
    brot()
        .assert()
        .success()
        .stdout(starts_with("Track what coding agents create"))
        .stderr("");
}

#[test]
fn help_flag_prints_help_to_stdout() {
    brot()
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("Usage: brot"))
        .stderr("");
}

#[test]
fn version_prints_name_and_semver() {
    let expected = format!("brot {}\n", env!("CARGO_PKG_VERSION"));
    brot()
        .arg("--version")
        .assert()
        .success()
        .stdout(expected.clone());
    brot().arg("-V").assert().success().stdout(expected);
}

#[test]
fn version_json_has_version_commit_built() {
    let out = brot()
        .args(["--version", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys.len(), 3);
    for key in ["version", "commit", "built"] {
        assert!(value[key].is_string(), "{key} missing in {value}");
    }
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    let built = value["built"].as_str().unwrap();
    assert!(
        built.len() == 20 && built.ends_with('Z'),
        "built is not RFC 3339 UTC: {built}"
    );
}

#[test]
fn unknown_command_is_exit_2_with_json_envelope() {
    let out = brot()
        .args(["nope", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(value["error"]["code"], "BROT201");
    assert!(value["error"]["message"].as_str().unwrap().contains("nope"));
}

#[test]
fn unknown_command_is_human_readable_by_default() {
    brot()
        .arg("nope")
        .assert()
        .code(2)
        .stdout("")
        .stderr(starts_with("error[BROT201]: "));
}

#[test]
fn output_env_selects_envelope_format() {
    brot()
        .arg("nope")
        .env("BROT_OUTPUT", "json")
        .assert()
        .code(2)
        .stderr(starts_with("{\"error\":"));
}
