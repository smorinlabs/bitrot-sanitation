//! P06: cloud registration flags, `object clean`, and where check commands
//! run, through the whole front end (`Harness`: a TTY, so `human`, unless
//! a test says otherwise).

use bitrot_sanitation_core::ports::CommandExit;

use crate::CliError;
use crate::tests_support::{Harness, INFO};

const DELETE: &str =
    r#"["gcloud","run","services","delete","api","--project","my-proj","--region","us-central1"]"#;
const CHECK: &str = r#"["/opt/stub/check-api","a b;c|$(touch x)"]"#;

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).expect("JSON output")
}

/// `object register --type cloud` from the five flags, as a human.
fn register(h: &Harness, extra: &[&str]) -> String {
    let mut args = vec![
        "brot",
        "object",
        "register",
        "--type",
        "cloud",
        "--provider",
        "gcp",
        "--account",
        "my-proj",
        "--region",
        "us-central1",
        "--resource-type",
        "run.service",
        "--resource-id",
        "api",
        "--delete-command",
        DELETE,
    ];
    args.extend_from_slice(extra);
    h.ok(&args)
}

/// The P06 deliverable, in every format; nothing runs and the status stays.
#[test]
fn deliverable_clean_prints_the_delete_command_and_runs_nothing() {
    let h = Harness::new();
    assert_eq!(
        register(&h, &["--check-command", CHECK]),
        "obj_1  cloud  gcp/my-proj/us-central1/run.service/api  active  (human)\n"
    );
    // Through the P05 pipeline: a print-only plan, the same in a dry run
    // but for the outcome (`planned`, not `printed`).
    let plan = "  mode: not applicable\n  \
                policy: auto\n  \
                risk: low\n  \
                run: gcloud run services delete api --project my-proj --region us-central1\n  \
                set by: human at 2026-11-12T09:00:00.000Z\n  \
                then: brot object mark-cleaned obj_1\n";
    assert_eq!(
        h.ok(&["brot", "object", "clean", "obj_1"]),
        format!("obj_1 printed\n{plan}")
    );
    let dry_out = h.ok(&["brot", "object", "clean", "obj_1", "--dry-run"]);
    assert!(
        dry_out.starts_with(&format!(
            "obj_1 planned\n{plan}plan_fingerprint:\n  sha256:"
        )),
        "{dry_out}"
    );
    assert_eq!(
        h.ok(&["brot", "object", "clean", "obj_1", "-o", "name"]),
        "obj_1\n"
    );
    let doc = json(&h.ok(&["brot", "object", "clean", "obj_1", "-o", "json"]));
    insta::assert_json_snapshot!("cloud_clean", doc);
    let line = h.ok(&["brot", "object", "clean", "obj_1", "-o", "jsonl"]);
    assert_eq!(line.lines().count(), 1);
    assert_eq!(
        json(&line),
        doc["clean"]["objects"][0],
        "one line per object"
    );
    assert!(h.command.calls().is_empty(), "nothing was run");
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "-o", "json"]));
    assert_eq!(v["object"]["status"], "active", "clean changed nothing");
    assert_eq!(v["object"]["history"].as_array().unwrap().len(), 2);
}

/// `object view` shows both commands, in every format.
#[test]
fn view_shows_the_commands() {
    let h = Harness::new();
    register(&h, &["--check-command", CHECK, "--check-timeout", "45s"]);
    let table = h.ok(&["brot", "object", "view", "obj_1"]);
    assert!(
        table.contains(
            "  delete command: gcloud run services delete api --project my-proj --region us-central1\n"
        ),
        "{table}"
    );
    assert!(
        table.contains(
            "  check command: /opt/stub/check-api 'a b;c|$(touch x)'  (timeout 45000 ms)\n"
        ),
        "{table}"
    );
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]));
    insta::assert_json_snapshot!("cloud_object_view", v);
    assert_eq!(
        h.ok(&["brot", "object", "view", "obj_1", "-o", "name"]),
        "obj_1\n"
    );
    let line = h.ok(&["brot", "object", "view", "obj_1", "-o", "jsonl"]);
    assert_eq!(json(&line)["object"]["check_timeout_ms"], 45000);
}

/// A stored command is printed without terminal control characters.
#[test]
fn table_output_replaces_control_characters_in_commands() {
    let h = Harness::new();
    h.ok(&[
        "brot",
        "object",
        "register",
        "gcp/p/r/t/x",
        "--type",
        "cloud",
        "--delete-command",
        "[\"gcloud\",\"\\u001b[2Jdelete\",\"a\\nb\"]",
        "--check-command",
        "[\"/opt/check\\u0007\"]",
    ]);
    for args in [
        &["brot", "object", "clean", "obj_1"][..],
        &["brot", "object", "view", "obj_1"],
    ] {
        let out = h.ok(args);
        assert!(
            !out.chars().any(|c| c.is_control() && c != '\n'),
            "{args:?}: {out:?}"
        );
        assert!(out.contains("cannot be shown on one line"), "{out}");
        assert!(
            out.lines()
                .filter(|l| l.contains("delete command:") || l.contains("check command:"))
                .all(|l| !l.contains("[2J")),
            "no part of the command is shown: {out}"
        );
    }
    let clean = h.ok(&["brot", "object", "clean", "obj_1"]);
    assert_eq!(
        clean.lines().count(),
        7,
        "an argument's newline cannot add a line"
    );
}

/// P06-TS01 through the front end: an agent (no TTY, a session) cannot set
/// or change a check command: exit 4, `BROT402`, nothing written.
#[test]
fn only_a_human_sets_or_changes_a_check_command() {
    let mut h = Harness::new();
    h.env.stdin_tty = false;
    let agent = ["--session", "claude-code:s1"];
    let fail = |h: &Harness, args: &[&str]| match h.run_with(args, &INFO).0 {
        Err(CliError::Failure { error, .. }) => (error.code.as_str(), error.code.exit().code()),
        other => panic!("{args:?} did not fail: {other:?}"),
    };
    let mut args = vec![
        "brot",
        "object",
        "register",
        "gcp/p/r/t/x",
        "--type",
        "cloud",
        "--delete-command",
        DELETE,
        "--check-command",
        CHECK,
    ];
    args.extend_from_slice(&agent);
    assert_eq!(fail(&h, &args), ("BROT402", 4));
    assert_eq!(h.ok(&["brot", "object", "list", "--all", "-o", "name"]), "");
    // The same agent may register it with a delete command only.
    h.ok(&[
        "brot",
        "object",
        "register",
        "gcp/p/r/t/x",
        "--type",
        "cloud",
        "--delete-command",
        DELETE,
        "--session",
        "claude-code:s1",
    ]);
    for change in [&["--check-command", CHECK][..], &["--check-timeout", "5s"]] {
        let mut args = vec!["brot", "object", "update", "obj_1"];
        args.extend_from_slice(change);
        args.extend_from_slice(&agent);
        assert_eq!(fail(&h, &args), ("BROT402", 4), "{change:?}");
    }
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "-o", "json"]));
    assert!(v["object"].get("check_command").is_none());
    // A human (TTY, --as-human) may.
    h.env.stdin_tty = true;
    h.ok(&[
        "brot",
        "object",
        "update",
        "obj_1",
        "--check-command",
        CHECK,
    ]);
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "-o", "json"]));
    assert_eq!(v["object"]["check_command"][0], "/opt/stub/check-api");
}

#[test]
fn registration_and_update_flags_are_checked() {
    let h = Harness::new();
    for bad in [
        // A shell string is not an argument vector.
        &[
            "--provider",
            "gcp",
            "--account",
            "p",
            "--region",
            "r",
            "--resource-type",
            "t",
            "--resource-id",
            "x",
            "--delete-command",
            "gcloud run services delete x",
        ][..],
        // `/` would split the locator differently.
        &[
            "--provider",
            "g/cp",
            "--account",
            "p",
            "--region",
            "r",
            "--resource-type",
            "t",
            "--resource-id",
            "x",
            "--delete-command",
            DELETE,
        ],
        // Missing flags.
        &[
            "--provider",
            "gcp",
            "--account",
            "p",
            "--delete-command",
            DELETE,
        ],
        // A positional locator and the flags.
        &[
            "gcp/p/r/t/x",
            "--provider",
            "gcp",
            "--account",
            "p",
            "--region",
            "r",
            "--resource-type",
            "t",
            "--resource-id",
            "x",
            "--delete-command",
            DELETE,
        ],
        // A check program must be an absolute path (review F2).
        &[
            "gcp/p/r/t/x",
            "--delete-command",
            DELETE,
            "--check-command",
            r#"["check-api"]"#,
        ],
        &[
            "gcp/p/r/t/x",
            "--delete-command",
            DELETE,
            "--check-command",
            r#"["./check"]"#,
        ],
        // A new cloud object needs a delete command.
        &["gcp/p/r/t/x"],
        &[
            "gcp/p/r/t/x",
            "--delete-command",
            DELETE,
            "--check-timeout",
            "10s",
        ],
        &[
            "gcp/p/r/t/x",
            "--delete-command",
            DELETE,
            "--check-command",
            CHECK,
            "--check-timeout",
            "1h",
        ],
    ] {
        let mut args = vec!["brot", "object", "register", "--type", "cloud"];
        args.extend_from_slice(bad);
        assert_eq!(h.err(&args), "BROT201", "{bad:?}");
    }
    assert_eq!(
        h.err(&["brot", "object", "register", "--type", "file"]),
        "BROT201",
        "no locator"
    );
    assert_eq!(
        h.err(&[
            "brot",
            "object",
            "register",
            "tmp/out.csv",
            "--type",
            "file",
            "--delete-command",
            DELETE
        ]),
        "BROT201"
    );
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
    ]);
    assert_eq!(h.err(&["brot", "object", "update", "obj_1"]), "BROT201");
    register(&h, &[]);
    assert_eq!(
        h.err(&[
            "brot",
            "object",
            "update",
            "obj_2",
            "--status",
            "keep",
            "--check-command",
            CHECK
        ]),
        "BROT201"
    );
    assert!(h.command.calls().is_empty());
}

/// Where check commands run: `mark-cleaned` and an on-demand `blocker
/// evaluate` and `doctor --fix` do; the session-start refresh and a
/// report-only `doctor` do not.
#[test]
fn check_commands_run_only_where_fr_cloud_6_says() {
    let h = Harness::new();
    h.command
        .answer("/opt/stub/check-api", CommandExit::Code(0));
    register(&h, &["--check-command", CHECK]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
    ]);
    h.ok(&[
        "brot",
        "blocker",
        "add",
        "obj_2",
        "--condition",
        "cloud-gone",
        "--ref",
        "gcp/my-proj/us-central1/run.service/api",
    ]);
    assert_eq!(
        h.ok(&[
            "brot",
            "blocker",
            "evaluate",
            "--trigger",
            "session-start",
            "--all"
        ]),
        "no checked blockers to evaluate in scope\n"
    );
    h.ok(&["brot", "doctor", "--all"]);
    assert!(
        h.command.calls().is_empty(),
        "refresh and report-only doctor run none"
    );

    let out = h.ok(&["brot", "blocker", "evaluate", "--all"]);
    assert!(out.starts_with("blk_1  obj_2  cloud-gone"), "{out}");
    assert!(out.contains("false"), "{out}");
    assert_eq!(h.command.calls().len(), 1);
    assert_eq!(
        h.err(&["brot", "object", "mark-cleaned", "obj_1"]),
        "BROT503"
    );
    assert_eq!(h.command.calls().len(), 2);
    h.command
        .answer("/opt/stub/check-api", CommandExit::Code(1));
    h.ok(&["brot", "doctor", "--fix", "--all"]);
    assert_eq!(
        h.command.calls().len(),
        3,
        "once for the object and its blocker"
    );
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "-o", "json"]));
    assert_eq!(v["object"]["status"], "gone");
    let runs: Vec<&serde_json::Value> = v["object"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["action"] == "check-run")
        .collect();
    assert_eq!(runs.len(), 3, "every run is logged");
    assert_eq!(
        runs.iter()
            .map(|r| r["detail"]["purpose"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["blocker-evaluate", "mark-cleaned", "doctor"]
    );
    assert_eq!(
        h.command.calls()[0][1],
        "a b;c|$(touch x)",
        "passed literally"
    );
    let notices: Vec<String> = h
        .warnings
        .borrow()
        .iter()
        .filter(|w| w.starts_with("running the check command of obj_1: "))
        .cloned()
        .collect();
    assert_eq!(notices.len(), 3, "one notice per run: {notices:?}");
    assert!(notices[0].contains("(set by: human at "), "{notices:?}");
}

/// Round 2: `-q` treats the pre-run notice the same way in `doctor --fix`,
/// `object mark-cleaned` and `blocker evaluate`: it drops it in all three.
#[test]
fn quiet_drops_the_pre_run_notice_everywhere() {
    for quiet in [false, true] {
        let h = Harness::new();
        h.command
            .answer("/opt/stub/check-api", CommandExit::Code(0));
        register(&h, &["--check-command", CHECK]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "tmp/out.csv",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "blocker",
            "add",
            "obj_2",
            "--condition",
            "cloud-gone",
            "--ref",
            "gcp/my-proj/us-central1/run.service/api",
        ]);
        let q: &[&str] = if quiet { &["-q"] } else { &[] };
        for cmd in [
            &["brot", "blocker", "evaluate", "--all"][..],
            &["brot", "doctor", "--fix", "--all"],
        ] {
            let mut args = cmd.to_vec();
            args.extend_from_slice(q);
            h.ok(&args);
        }
        let mut args = vec!["brot", "object", "mark-cleaned", "obj_1"];
        args.extend_from_slice(q);
        let _ = h.run_with(&args, &INFO);
        let notices = h
            .warnings
            .borrow()
            .iter()
            .filter(|w| w.starts_with("running the check command"))
            .count();
        assert_eq!(h.command.calls().len(), 3, "quiet={quiet}");
        assert_eq!(notices, if quiet { 0 } else { 3 }, "quiet={quiet}");
    }
}
