//! P03-TS04 (adapter half): `SystemLiveness` against this test's own child
//! process and a temporary file.
use crate::support;

use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use bitrot_sanitation::adapters::SystemLiveness;
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::LivenessPort;

/// Whether `ps` and `sleep` can run here; the test skips otherwise.
fn have_tools() -> bool {
    let ok = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    ok("ps", &["-o", "pid=", "-p", &std::process::id().to_string()]) && ok("sleep", &["0"])
}

#[test]
fn a_child_process_is_seen_running_then_gone() {
    if !have_tools() {
        println!("skipped: `ps` or `sleep` is not available");
        return;
    }
    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let pid = i64::from(child.id());
    let liveness = SystemLiveness::default();
    let first = liveness.process_started(pid).unwrap();
    let started = first.expect("the child is running");
    assert!(!started.is_empty());
    assert_eq!(
        liveness.process_started(pid).unwrap().as_deref(),
        Some(started.as_str()),
        "the start time is stable"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(liveness.process_started(pid).unwrap(), None);
    assert!(liveness.process_started(0).is_err());
}

#[test]
fn transcript_mtime_and_absence() {
    let dir = support::temp_dir("liveness");
    let path = dir.join("t.jsonl");
    let liveness = SystemLiveness::default();
    assert_eq!(liveness.modified(&path).unwrap(), None);
    std::fs::write(&path, "{}\n").unwrap();
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let got = liveness.modified(&path).unwrap().unwrap();
    let want = jiff::Timestamp::try_from(old).unwrap();
    assert!(
        (got.as_second() - want.as_second()).abs() <= 1,
        "{got} vs {want}"
    );
}

#[test]
fn only_muse_and_opencode_have_native_lists() {
    let liveness = SystemLiveness::default();
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Antigravity,
        Harness::Borg1,
        Harness::Pi,
        Harness::DeepSeekHarness,
        Harness::Other,
    ] {
        assert_eq!(liveness.natively_listed(h, "x").unwrap(), None);
    }
    for h in [Harness::Muse, Harness::OpenCode] {
        assert!(liveness.natively_listed(h, "x").is_err(), "{h}");
    }
}
