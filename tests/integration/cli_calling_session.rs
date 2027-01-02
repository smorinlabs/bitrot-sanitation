//! Which session a command is credited to when an agent runs inside another
//! agent (design §10.2), through the real binary and the real database.

use assert_cmd::Command;
use bitrot_sanitation_core::session_env::KNOWN_AGENTS;
use predicates::str::contains;
use serde_json::Value;

use crate::support;
use crate::support::brot::Sandbox;

const CLAUDE: (&str, &str) = ("CLAUDE_CODE_SESSION_ID", "c1");
const CODEX: (&str, &str) = ("CODEX_THREAD_ID", "x1");
const IN_GOOSE: (&str, &str) = ("GOOSE_TERMINAL", "1");
const GOOSE: (&str, &str) = ("AGENT_SESSION_ID", "g1");

fn brot(sb: &Sandbox, env: &[(&str, &str)], args: &[&str]) -> Command {
    let mut cmd = sb.cmd(args);
    cmd.env_remove("GOOSE_TERMINAL").envs(env.iter().copied());
    cmd
}

fn json(sb: &Sandbox, env: &[(&str, &str)], args: &[&str]) -> Value {
    let out = brot(sb, env, args)
        .args(["-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&out).unwrap()
}

/// Register a new scratch file in the sandbox.
fn register(sb: &Sandbox, name: &str, env: &[(&str, &str)], extra: &[&str]) -> Command {
    let file = sb.dir.join(name);
    std::fs::write(&file, "x").unwrap();
    let mut args = vec!["object", "register", file.to_str().unwrap()];
    args.extend(["--type", "file"]);
    args.extend(extra);
    brot(sb, env, &args)
}

/// `harness:id` of every session in the database.
fn sessions(sb: &Sandbox) -> Vec<String> {
    let doc = json(sb, &[], &["session", "list"]);
    let mut found: Vec<String> = doc["sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("{doc}"))
        .iter()
        .map(|s| {
            format!(
                "{}:{}",
                s["harness"].as_str().unwrap(),
                s["harness_session_id"].as_str().unwrap()
            )
        })
        .collect();
    found.sort();
    found
}

#[test]
fn the_test_isolation_list_covers_every_known_agent() {
    for agent in KNOWN_AGENTS {
        assert!(support::SESSION_ENV.contains(&agent.env_var), "{agent:?}");
    }
}

#[test]
fn every_known_agent_is_credited_with_what_it_registers() {
    let sb = Sandbox::new("calling-every-agent");
    let mut expected = Vec::new();
    for (n, agent) in KNOWN_AGENTS.iter().enumerate() {
        let id = format!("s{n}");
        register(
            &sb,
            &format!("{}.txt", agent.slug),
            &[IN_GOOSE, (agent.env_var, &id)],
            &[],
        )
        .assert()
        .success()
        .stdout(contains("(agent)"));
        expected.push(format!("{}:{id}", agent.slug));
    }
    expected.sort();
    assert_eq!(sessions(&sb), expected);
}

/// `brot` has no hooks for these agents, and no compiled `Harness` variant.
#[test]
fn an_agent_without_hooks_can_track_and_clean_what_it_made() {
    let sb = Sandbox::new("calling-lifecycle");
    let droid = [("FACTORY_SESSION_ID", "d1")];
    for name in ["a.txt", "b.txt"] {
        register(&sb, name, &droid, &[]).assert().success();
    }
    for args in [
        &["session", "current"][..],
        &["session", "report", "--offline"],
        &["handoff", "list"],
        &["doctor", "--fix"],
        &["reconcile", "--local-only"],
        &["object", "clean", "obj_1", "--yes"],
        &["object", "restore", "obj_1"],
        &["handoff", "complete", "obj_2", "--reason", "done"],
    ] {
        brot(&sb, &droid, args).assert().success();
    }
    brot(&sb, &droid, &["sweep", "--offline", "--yes"])
        .assert()
        .success()
        .stdout(contains("2 swept"));
    assert!(!sb.dir.join("a.txt").exists() && !sb.dir.join("b.txt").exists());
    assert_eq!(sessions(&sb), ["droid:d1"]);
}

#[test]
fn a_nested_agent_is_never_credited_to_the_agent_that_started_it() {
    let sb = Sandbox::new("calling-nested");
    let nested = [CLAUDE, IN_GOOSE, GOOSE];
    register(&sb, "a.txt", &nested, &[])
        .assert()
        .code(4)
        .stderr(contains("BROT402"))
        .stderr(contains("multiple harness sessions are present"))
        // `sweep` refuses an agent's --session, so only this form always
        // works. An agent cannot guess `droid` from `FACTORY_SESSION_ID`, and
        // a wrong name would start a second session, so the values are exact.
        .stderr(contains("BROT_SESSION=claude-code:c1"))
        .stderr(contains("BROT_SESSION=goose:g1"));
    register(&sb, "a.txt", &nested, &["--session", "goose:g1"])
        .assert()
        .success();
    assert_eq!(sessions(&sb), ["goose:g1"]);
}

#[test]
fn an_agent_session_id_outside_goose_is_some_other_programs() {
    let sb = Sandbox::new("calling-not-goose");
    register(&sb, "a.txt", &[CLAUDE, GOOSE], &[])
        .assert()
        .success();
    assert_eq!(sessions(&sb), ["claude-code:c1"]);
}

/// The outer agent declares its own session, so the other variable can only
/// belong to an agent it started.
#[test]
fn a_declared_outer_session_settles_which_agent_is_calling() {
    let sb = Sandbox::new("calling-declared");
    let env = [
        CLAUDE,
        CODEX,
        ("PROGRAM_LINEAGE_APP", "claude-code"),
        ("PROGRAM_LINEAGE_ID", "c1"),
    ];
    let current = json(&sb, &env, &["session", "current"]);
    assert_eq!(current["session"]["harness"], "codex", "{current}");
    assert_eq!(current["session"]["harness_session_id"], "x1");
    assert_eq!(current["caller"]["via"], "CODEX_THREAD_ID");
    assert!(
        current["ambient_harnesses"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "one session is calling, so there is nothing to confirm: {current}"
    );
    register(&sb, "a.txt", &env, &[]).assert().success();
    register(
        &sb,
        "b.txt",
        &env,
        &["--on-behalf-of", "user", "--session", "claude-code:c1"],
    )
    .assert()
    .code(4);
    assert_eq!(sessions(&sb), ["codex:x1"]);
}

/// A command that answers for "my session" must not answer for the parent's.
#[test]
fn a_report_on_my_session_first_asks_which_session_that_is() {
    let sb = Sandbox::new("calling-reads");
    register(&sb, "parent.txt", &[CLAUDE], &[])
        .assert()
        .success();
    let nested = [CLAUDE, CODEX];
    for args in [
        &["status", "--offline"][..],
        &["session", "report", "--offline"],
        &["object", "list"],
        &["blocker", "list"],
        &["handoff", "list"],
        &["reconcile", "--dry-run", "--local-only"],
        &["sweep", "--dry-run", "--offline"],
    ] {
        brot(&sb, &nested, args)
            .assert()
            .code(4)
            .stderr(contains("multiple harness sessions are present"));
        // The remedy the message names.
        let named = [CLAUDE, CODEX, ("BROT_SESSION", "codex:x1")];
        brot(&sb, &named, args).assert().success();
    }
    // An explicit scope does not depend on who is calling.
    for args in [
        &["status", "--offline", "--all"][..],
        &["status", "--offline", "--explain", "obj_1"],
        &["session", "report", "--offline", "--all"],
        &["object", "list", "--all"],
        &["blocker", "list", "--all"],
        &["reconcile", "--dry-run", "--local-only", "--all"],
    ] {
        brot(&sb, &nested, args).assert().success();
    }
}

/// An ID can hold a space, and the message must still paste as one value.
#[test]
fn a_suggested_session_pastes_into_a_shell_as_one_value() {
    let sb = Sandbox::new("calling-quoted");
    let env = [CLAUDE, ("CODEX_THREAD_ID", "odd 'value")];
    let pasted = r"BROT_SESSION='codex:odd '\''value'";
    brot(&sb, &env, &["object", "list"])
        .assert()
        .code(4)
        .stderr(contains("BROT_SESSION=claude-code:c1 or "))
        .stderr(contains(pasted));
    brot(&sb, &env, &["session", "current"])
        .assert()
        .success()
        .stdout(contains(pasted));
    assert_eq!(
        json(&sb, &env, &["session", "current"])["ambient_sessions"],
        serde_json::json!(["claude-code:c1", "codex:odd 'value"])
    );
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", &format!("{pasted}; printf %s \"$BROT_SESSION\"")])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"codex:odd 'value");
}

/// A watch acts later for the session that created it.
#[test]
fn a_watch_is_never_created_for_a_guessed_session() {
    let sb = Sandbox::new("calling-watch");
    register(&sb, "a.txt", &[CLAUDE], &[]).assert().success();
    let pid = std::process::id().to_string();
    let create = ["watch", "create", "--pid", &pid, "--dry-run"];
    for args in [&create[..], &["watch", "cancel", "watch_1"]] {
        brot(&sb, &[CLAUDE, CODEX], args)
            .assert()
            .code(4)
            .stderr(contains("multiple harness sessions are present"));
    }
    let named = [CLAUDE, CODEX, ("BROT_SESSION", "codex:x1")];
    brot(&sb, &named, &create).assert().success();
    brot(&sb, &[CLAUDE, CODEX], &["watch", "list"])
        .assert()
        .success();
}

#[test]
fn commands_that_need_no_caller_run_with_several_sessions() {
    let sb = Sandbox::new("calling-neutral");
    register(&sb, "parent.txt", &[CLAUDE], &[])
        .assert()
        .success();
    let nested = [CLAUDE, CODEX];
    for args in [
        &["session", "list"][..],
        &["session", "view", "ses_1"],
        &["object", "view", "obj_1"],
        &["quarantine", "list"],
        &["maintain", "--dry-run"],
        &["db", "export"],
        &["config", "view"],
        &["rule", "list"],
        &["check", "list"],
        &["skill", "list"],
    ] {
        brot(&sb, &nested, args).assert().success();
    }
    brot(&sb, &nested, &["session", "current"])
        .assert()
        .success()
        .stdout(contains("BROT_SESSION=claude-code:c1"))
        .stdout(contains("BROT_SESSION=codex:x1"));
    let current = json(&sb, &nested, &["session", "current"]);
    assert_eq!(
        current["ambient_harnesses"],
        serde_json::json!(["CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID"])
    );
    assert_eq!(
        current["ambient_sessions"],
        serde_json::json!(["claude-code:c1", "codex:x1"])
    );
    assert_eq!(current["caller"]["attributed"], false, "{current}");
    assert!(current["session"].is_null(), "{current}");
    assert!(current["integration"].is_null(), "{current}");
}

/// `doctor` is how an agent finds out what is wrong and migrates the
/// database, so it runs, and it does not claim the parent's objects.
#[test]
fn doctor_runs_with_several_sessions_and_reports_none_as_the_callers() {
    let sb = Sandbox::new("calling-doctor");
    let nested = [CLAUDE, CODEX];
    brot(&sb, &nested, &["doctor", "--fix"]).assert().success();
    assert!(sb.db.exists());
    register(&sb, "parent.txt", &[CLAUDE], &[])
        .assert()
        .success();
    std::fs::remove_file(sb.dir.join("parent.txt")).unwrap();
    for args in [&["doctor"][..], &["doctor", "--fix"]] {
        brot(&sb, &nested, args)
            .assert()
            .success()
            .stdout(contains("unresolved-attribution"));
        assert_eq!(
            json(&sb, &[], &["object", "view", "obj_1"])["object"]["status"],
            "active"
        );
    }
}
