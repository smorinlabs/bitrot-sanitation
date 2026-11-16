//! P06-TS02 against the real `SystemProcess`: a check command runs as an
//! argument vector with no shell, with null stdin and bounded output, is
//! killed (with its process group) at its timeout, and its exit maps to
//! exists, gone, or unknown. Stub scripts under the test's temp directory
//! only; no cloud CLI, no network.
#![cfg(unix)]
mod support;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bitrot_sanitation::command::SystemProcess;
use bitrot_sanitation_core::cloud::existence;
use bitrot_sanitation_core::ports::{CHECK_OUTPUT_LIMIT, CommandExit, CommandPort};
use bitrot_sanitation_core::types::Existence;

fn stub(dir: &Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
    path.to_str().expect("utf-8 path").to_owned()
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

const T: Duration = Duration::from_secs(10);

#[test]
fn arguments_arrive_literally_with_no_shell() {
    let dir = support::temp_dir("cmd-argv");
    let out = dir.join("args.txt");
    let marker = dir.join("marker");
    let program = stub(&dir, "check", "printf '%s\\n' \"$@\" > \"$1\"");
    // Each of these would do something if a shell saw it.
    let tricky = format!(
        "a b;touch {m}|touch {m} && touch {m} $(touch {m}) `touch {m}` > {m} * ~ $HOME",
        m = marker.display()
    );
    let run = SystemProcess::default().run(
        &argv(&[&program, out.to_str().unwrap(), &tricky, "", "*"]),
        T,
    );
    assert_eq!(run.exit, CommandExit::Code(0), "{run:?}");
    let got = std::fs::read_to_string(&out).unwrap();
    assert_eq!(
        got,
        format!("{}\n{tricky}\n\n*\n", out.display()),
        "every argument arrives as one literal word"
    );
    assert!(!marker.exists(), "no shell ran the metacharacters");
}

#[test]
fn exit_codes_map_to_exists_gone_and_unknown() {
    let dir = support::temp_dir("cmd-exit");
    let cases = [
        ("0", Existence::Exists),
        ("1", Existence::Gone),
        ("2", Existence::Unknown(String::new())),
        ("127", Existence::Unknown(String::new())),
    ];
    for (code, expected) in cases {
        let p = stub(&dir, &format!("exit{code}"), &format!("exit {code}"));
        let run = SystemProcess::default().run(&argv(&[&p]), T);
        assert_eq!(run.exit, CommandExit::Code(code.parse().unwrap()));
        let got = existence(&run, T);
        match expected {
            Existence::Unknown(_) => assert!(matches!(got, Existence::Unknown(_)), "{code}"),
            e => assert_eq!(got, e, "{code}"),
        }
    }
    let killed = stub(&dir, "killed", "kill -9 $$");
    let run = SystemProcess::default().run(&argv(&[&killed]), T);
    assert_eq!(run.exit, CommandExit::Signal(Some(9)));
    assert!(matches!(existence(&run, T), Existence::Unknown(_)));
    let missing = dir.join("no-such-program");
    let run = SystemProcess::default().run(&argv(&[missing.to_str().unwrap()]), T);
    assert!(matches!(run.exit, CommandExit::NotStarted(_)), "{run:?}");
    assert!(matches!(existence(&run, T), Existence::Unknown(_)));
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn the_timeout_kills_the_command_and_its_process_group() {
    let dir = support::temp_dir("cmd-timeout");
    let pid_file: PathBuf = dir.join("grandchild.pid");
    let p = stub(
        &dir,
        "slow",
        &format!(
            "[ \"$1\" = warm ] && exit 0\nsleep 30 &\necho $! > '{}'\nsleep 30",
            pid_file.display()
        ),
    );
    // The first exec of a newly written executable can take longer than
    // the timeout (about 0.8 s on macOS, the system's check of the new
    // file), so the stub would be killed before it ran. Run it once first.
    let warm = SystemProcess::default().run(&argv(&[&p, "warm"]), T);
    assert_eq!(warm.exit, CommandExit::Code(0), "{warm:?}");
    let start = Instant::now();
    let run = SystemProcess::default().run(&argv(&[&p]), Duration::from_millis(500));
    let took = start.elapsed();
    assert_eq!(run.exit, CommandExit::TimedOut);
    assert!(
        took < Duration::from_secs(5),
        "killed at the timeout, took {took:?}"
    );
    assert!(matches!(
        existence(&run, Duration::from_millis(500)),
        Existence::Unknown(_)
    ));
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let pid = pid.trim();
    let deadline = Instant::now() + Duration::from_secs(3);
    while alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !alive(pid),
        "the background grandchild {pid} was killed with the group"
    );
}

#[test]
fn a_signal_kills_the_command_and_a_pending_one_starts_none() {
    let dir = support::temp_dir("cmd-cancel");
    let started = dir.join("started");
    let p = stub(
        &dir,
        "slow",
        &format!("touch '{}'\nsleep 30", started.display()),
    );
    // The "signal" arrives once the stub has started (its marker exists),
    // however long a loaded machine takes to get there; the run's own
    // timeout bounds the wait.
    let marker = started.clone();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None::<Instant>));
    let at = std::sync::Arc::clone(&seen);
    let later = SystemProcess::with_cancel(std::sync::Arc::new(move || {
        let mut at = at.lock().unwrap();
        if at.is_none() && marker.exists() {
            *at = Some(Instant::now());
        }
        at.is_some()
    }));
    let run = later.run(&argv(&[&p]), Duration::from_secs(60));
    let ended = Instant::now();
    assert_eq!(run.exit, CommandExit::Interrupted, "{run:?}");
    assert!(started.exists(), "it ran until the signal");
    let signalled = seen.lock().unwrap().expect("the signal was sent");
    assert!(
        ended - signalled < Duration::from_secs(5),
        "killed soon after the signal"
    );

    std::fs::remove_file(&started).unwrap();
    let pending = SystemProcess::with_cancel(std::sync::Arc::new(|| true));
    let run = pending.run(&argv(&[&p]), Duration::from_secs(30));
    assert_eq!(run.exit, CommandExit::Cancelled, "not a run: never started");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!started.exists(), "nothing was started");
}

#[test]
fn stdin_is_null_and_output_is_captured_and_bounded() {
    let dir = support::temp_dir("cmd-output");
    // `cat` with a null stdin ends at once instead of waiting for input.
    let p = stub(
        &dir,
        "chatty",
        "cat\nhead -c 10000 /dev/zero | tr '\\0' 'x'\necho to-stderr >&2\nexit 1",
    );
    let run = SystemProcess::default().run(&argv(&[&p]), T);
    assert_eq!(run.exit, CommandExit::Code(1));
    assert_eq!(run.stdout.len(), CHECK_OUTPUT_LIMIT);
    assert!(run.truncated);
    assert_eq!(run.stderr, "to-stderr\n");
}

/// Review F16: a group kill that fails (the `kill` program exits non-zero)
/// is not taken as success: the run ends `kill-failed`, which is unknown,
/// within a bounded wait.
#[test]
fn a_failed_group_kill_is_unknown_and_bounded() {
    let dir = support::temp_dir("cmd-killfail");
    let p = stub(&dir, "slow", "sleep 30");
    let bad_kill = stub(&dir, "kill", "exit 1");
    let runner = SystemProcess::default().with_kill_programs(vec![bad_kill.into()]);
    let start = Instant::now();
    let run = runner.run(&argv(&[&p]), Duration::from_millis(300));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(
        matches!(run.exit, CommandExit::KillFailed(_)),
        "{:?}",
        run.exit
    );
    assert!(matches!(
        existence(&run, Duration::from_millis(300)),
        Existence::Unknown(_)
    ));
}

/// P06 review m3: the adapter reports which signal is pending, so the
/// operation it stops exits with that signal's status.
#[test]
fn the_adapter_reports_the_pending_signals_code() {
    use bitrot_sanitation_core::ErrorCode;
    let dir = support::temp_dir("cmd-signal-code");
    let p = stub(&dir, "never", "exit 0");
    for code in [
        ErrorCode::Interrupted,
        ErrorCode::Terminated,
        ErrorCode::HangUp,
    ] {
        let port = SystemProcess::with_signal(std::sync::Arc::new(move || Some(code)));
        assert_eq!(port.run(&argv(&[&p]), T).exit, CommandExit::Cancelled);
        assert_eq!(port.signal(), Some(code));
    }
    let quiet = SystemProcess::with_signal(std::sync::Arc::new(|| None));
    assert_eq!(quiet.run(&argv(&[&p]), T).exit, CommandExit::Code(0));
    assert_eq!(quiet.signal(), None);
}
