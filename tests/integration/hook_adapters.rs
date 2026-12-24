//! P04-TS02: every captured (and every documented) hook payload under
//! `tests/fixtures/hooks/` parses to the expected `HookEvent`, and every
//! stdout output is harness-correct.
//!
//! - The parsed events are `insta` snapshots, one per harness directory, so
//!   a mapping change shows up in review.
//! - The fixture list is read from disk, not hand-written: a new capture is
//!   covered the moment it lands. Files that are not payloads are skipped by
//!   name: `*.env.json` (what the capture hook saw besides the payload),
//!   Muse `plugin-hook-test/` (a replay of a hand-written fixture), and
//!   OpenCode `plugin-setup-context.json` (the plugin's `ctx` keys).
//! - Each payload's environment view comes from its sibling `.env.json`.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::hook::output::{HookOutput, is_post_compact, render};
use bitrot_sanitation_core::hook::{
    EventKind, FileChange, HookEnv, IgnoreReason, Parsed, ToolUse, WritePath, parse,
};
use bitrot_sanitation_core::model::{Harness, StartSource};
use serde_json::{Value, json};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks")
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn is_payload(rel: &str) -> bool {
    rel.ends_with(".json")
        && !rel.ends_with(".env.json")
        && !rel.contains("/plugin-hook-test/")
        && !rel.ends_with("/plugin-setup-context.json")
}

/// `PostToolUseFailure` → `post-tool-use-failure`.
fn kebab(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The event name the T4 plugin passes for an OpenCode plugin input (the
/// contract this lane defines; design §10.3). Inputs the plugin does not
/// forward keep their native dotted name, which `brot` ignores.
fn opencode_event(rel: &str, payload: &Value) -> String {
    let file = rel.rsplit('/').next().unwrap();
    if file.starts_with("tool.execute.after.") {
        "tool-after".to_owned()
    } else if file.starts_with("session.hook.fork") {
        "session-forked".to_owned()
    } else if file.starts_with("tool.execute.before.") {
        "pre-tool".to_owned()
    } else if file.starts_with("shell.create.before") {
        "shell.create.before".to_owned()
    } else {
        match payload["type"].as_str().unwrap() {
            "session.created" => "session-created".to_owned(),
            "session.deleted" => "session-deleted".to_owned(),
            "session.compaction.ended" => "post-compact".to_owned(),
            t if t.starts_with("session.execution.") && t != "session.execution.started" => {
                "execution-ended".to_owned()
            }
            other => other.to_owned(),
        }
    }
}

fn env_for(path: &Path) -> HookEnv {
    let env = PathBuf::from(format!(
        "{}.env.json",
        path.to_str().unwrap().trim_end_matches(".json")
    ));
    let Ok(text) = std::fs::read_to_string(&env) else {
        return HookEnv::default();
    };
    let v: Value = serde_json::from_str(&text).unwrap();
    HookEnv {
        muse_session_id: v["env_values"]["MUSE_SESSION_ID"]
            .as_str()
            .map(str::to_owned),
    }
}

struct Case {
    event: String,
    parsed: Parsed,
}

/// Every payload of one harness directory, keyed by its relative path.
fn cases(harness: Harness) -> BTreeMap<String, Case> {
    let dir = root().join(harness.as_str());
    let mut files = Vec::new();
    walk(&dir, &mut files);
    let mut out = BTreeMap::new();
    for path in files {
        let rel = path
            .strip_prefix(&dir)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        if !is_payload(&format!("/{rel}")) {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        let map_native = |raw: &str| match kebab(raw).as_str() {
            "pre-tool-use" => "pre-tool".to_owned(),
            other => other.to_owned(),
        };
        let event = match harness {
            Harness::OpenCode => opencode_event(&rel, &payload),
            Harness::Antigravity => payload["hookEventName"]
                .as_str()
                .map(map_native)
                .unwrap_or_else(|| {
                    let prefix = rel.rsplit('/').next().unwrap().split('.').next().unwrap();
                    map_native(prefix)
                }),
            Harness::Pi => match payload["type"].as_str().unwrap() {
                "session_start" => "session-start".to_owned(),
                "session_shutdown" => "session-end".to_owned(),
                "tool_call" => "pre-tool".to_owned(),
                "tool_result" => "post-tool-use".to_owned(),
                "session_compact" => "post-compact".to_owned(),
                other => other.to_owned(),
            },
            Harness::DeepSeekHarness => {
                let prefix = rel.rsplit('/').next().unwrap().split('.').next().unwrap();
                map_native(prefix)
            }
            _ => map_native(payload["hook_event_name"].as_str().unwrap()),
        };
        let parsed = parse(harness, &event, &bytes, &env_for(&path))
            .unwrap_or_else(|e| panic!("{rel} ({event}) must parse: {e}"));
        out.insert(rel, Case { event, parsed });
    }
    assert!(!out.is_empty(), "no fixtures for {harness}");
    out
}

fn snapshot(cases: &BTreeMap<String, Case>) -> Value {
    Value::Object(
        cases
            .iter()
            .map(|(k, c)| (k.clone(), json!({ "event": c.event, "parsed": c.parsed })))
            .collect(),
    )
}

fn event<'c>(
    cases: &'c BTreeMap<String, Case>,
    rel: &str,
) -> &'c bitrot_sanitation_core::hook::HookEvent {
    match &cases[rel].parsed {
        Parsed::Event(e) => e,
        Parsed::Ignored(i) => panic!("{rel} was ignored: {i:?}"),
    }
}

fn ignored(cases: &BTreeMap<String, Case>, rel: &str) -> IgnoreReason {
    match &cases[rel].parsed {
        Parsed::Ignored(i) => i.reason.clone(),
        Parsed::Event(e) => panic!("{rel} was not ignored: {e:?}"),
    }
}

fn tool(cases: &BTreeMap<String, Case>, rel: &str) -> ToolUse {
    match &event(cases, rel).kind {
        EventKind::ToolUsed { tool } => tool.clone(),
        other => panic!("{rel} is not a tool use: {other:?}"),
    }
}

#[test]
fn claude_code_fixtures() {
    let c = cases(Harness::ClaudeCode);
    // P17 capture (Claude Code 2.1.330, headless `-p`): resume keeps the ID,
    // fork and /clear get a new one; compaction and /clear send the start
    // with their source. /clear ends the old session first (reason clear).
    for (file, want, id) in [
        ("SessionStart.resume.json", StartSource::Resume, "1"),
        ("SessionStart.fork.json", StartSource::Fork, "5"),
        ("SessionStart.compact.json", StartSource::Compact, "1"),
        ("SessionStart.clear.json", StartSource::Clear, "6"),
    ] {
        let e = event(&c, file);
        assert_eq!(
            e.session,
            format!("00000000-0000-4000-8000-00000000000{id}"),
            "{file}"
        );
        assert!(
            matches!(&e.kind, EventKind::SessionStart { source, .. } if *source == want),
            "{file}: {:?}",
            e.kind
        );
    }
    assert!(matches!(
        &event(&c, "SessionEnd.clear.json").kind,
        EventKind::SessionEnd { reason } if reason == "clear"
    ));
    assert!(matches!(
        event(&c, "PostCompact.manual.json").kind,
        EventKind::Compacted
    ));
    let parent = "00000000-0000-4000-8000-000000000001";
    let start = event(&c, "SessionStart.json");
    assert_eq!(start.session, parent);
    assert_eq!(
        start.kind,
        EventKind::SessionStart {
            source: StartSource::Startup,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert!(start.transcript.is_some());
    match tool(&c, "PostToolUse.bash-worktree.json") {
        ToolUse::Shell {
            command,
            failed,
            output,
            ..
        } => {
            assert_eq!(command, "git worktree add wt/x-fix -b x-fix");
            assert!(!failed);
            assert!(output.unwrap().contains("Preparing worktree"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUseFailure.bash-false.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    // V3 closed (D5): `tool_response.type`.
    assert!(matches!(
        tool(&c, "PostToolUse.write-create.json"),
        ToolUse::FileWrite {
            change: FileChange::Created,
            path: WritePath::Absolute(_)
        }
    ));
    assert!(matches!(
        tool(&c, "PostToolUse.write-update.json"),
        ToolUse::FileWrite {
            change: FileChange::Modified,
            ..
        }
    ));
    // A tool inside a subagent: the parent stays the session (D13).
    let inner = event(&c, "PostToolUse.bash-ls.json");
    assert_eq!(
        (inner.session.as_str(), inner.subagent.as_deref()),
        (parent, Some("a0000000000000001"))
    );
    assert_eq!(
        event(&c, "SubagentStart.delegated.json").kind,
        EventKind::SubagentStart {
            child: "a0000000000000001".to_owned(),
            agent_type: Some("general-purpose".to_owned())
        }
    );
    assert_eq!(
        ignored(&c, "PostToolUse.agent.json"),
        IgnoreReason::UntrackedTool("Agent".to_owned())
    );
    assert_eq!(ignored(&c, "Stop.json"), IgnoreReason::UnknownEvent);
    insta::assert_json_snapshot!("claude_code", snapshot(&c));
}

#[test]
fn muse_fixtures() {
    let c = cases(Harness::Muse);
    let root_session = "00000000-0000-7000-8000-000000000003";
    let child = "00000000-0000-7000-8000-000000000010";
    // D2: the child is in `session_id`, the parent only in MUSE_SESSION_ID.
    let start = event(&c, "SubagentStart.delegated.json");
    assert_eq!(start.session, root_session);
    assert!(matches!(&start.kind, EventKind::SubagentStart { child: c, .. } if c == child));
    assert!(matches!(
        &event(&c, "SubagentStop.delegated.json").kind,
        EventKind::SubagentStop { child: c } if c == child
    ));
    // D3: reminder observers are filtered.
    for kind in ["goal", "skill", "todo", "verify"] {
        for ev in ["SubagentStart", "SubagentStop"] {
            assert_eq!(
                ignored(&c, &format!("{ev}.reminder-{kind}.json")),
                IgnoreReason::ReminderObserver(format!("{kind}-reminder"))
            );
        }
    }
    // D4: lowercase tools, a JSON-encoded bash response, relative paths.
    match tool(&c, "PostToolUse.bash-worktree.json") {
        ToolUse::Shell {
            command,
            failed,
            output,
            cwd,
            ..
        } => {
            assert_eq!(command, "git worktree add wt/x-fix -b x-fix");
            assert!(!failed);
            assert!(output.unwrap().contains("Preparing worktree"));
            assert_eq!(cwd.unwrap(), Path::new("/Users/USER/src/demo"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUseFailure.bash-false.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    match tool(&c, "PostToolUse.write-create.json") {
        ToolUse::FileWrite { path, change } => {
            assert_eq!(
                path,
                WritePath::Absolute("/Users/USER/src/demo/notes.txt".into())
            );
            assert_eq!(change, FileChange::Unknown, "no guessing (D5)");
        }
        other => panic!("{other:?}"),
    }
    // A tool inside the subagent: normalized to parent plus child.
    let inner = event(&c, "PostToolUse.bash-ls.json");
    assert_eq!(
        (inner.session.as_str(), inner.subagent.as_deref()),
        (root_session, Some(child))
    );
    // D6: no transcript; D17: resume keeps the session ID.
    assert_eq!(event(&c, "SessionStart.json").transcript, None);
    let resume = event(&c, "echo-provider/SessionStart.resume.json");
    assert_eq!(
        resume.kind,
        EventKind::SessionStart {
            source: StartSource::Resume,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        ignored(&c, "PostToolUse.workflow.json"),
        IgnoreReason::UntrackedTool("workflow".to_owned())
    );
    assert!(matches!(
        &event(&c, "PreToolUse.bash-worktree.json").kind,
        EventKind::PreToolUse { command, cwd }
            if command == "git worktree add wt/x-fix -b x-fix"
                && cwd.as_deref() == Some(Path::new("/Users/USER/src/demo"))
    ));
    // P17 interactive capture (Muse 1.4.25): /compact sends only PostCompact
    // (manual); /clear ends the old session with reason "other", then starts
    // a new ID with source clear; a /fork session starts with source fork
    // when first resumed, with no parent field.
    assert!(matches!(
        event(&c, "PostCompact.manual.json").kind,
        EventKind::Compacted
    ));
    assert!(matches!(
        &event(&c, "SessionEnd.before-clear.json").kind,
        EventKind::SessionEnd { reason } if reason == "other"
    ));
    for (file, want) in [
        ("SessionStart.clear.json", StartSource::Clear),
        ("SessionStart.fork.json", StartSource::Fork),
    ] {
        assert!(
            matches!(&event(&c, file).kind, EventKind::SessionStart { source, forked_from: None, .. } if *source == want),
            "{file}"
        );
    }
    insta::assert_json_snapshot!("muse", snapshot(&c));
}

#[test]
fn muse_subagent_without_the_parent_variable_links_nothing() {
    let bytes = std::fs::read(root().join("muse/SubagentStart.delegated.json")).unwrap();
    let parsed = parse(Harness::Muse, "subagent-start", &bytes, &HookEnv::default()).unwrap();
    assert!(
        matches!(&parsed, Parsed::Ignored(i) if i.reason == IgnoreReason::NoParentSession),
        "{parsed:?}"
    );
}

#[test]
fn opencode_fixtures() {
    let c = cases(Harness::OpenCode);
    // The child's `session.created`: a subagent start from the parent.
    let created = event(&c, "session.created.json");
    assert_eq!(created.session, "ses_FAKE1000000000000000000000");
    assert!(matches!(
        &created.kind,
        EventKind::SubagentStart { child, .. } if child == "ses_FAKE2000000000000000000000"
    ));
    // D10: `shell`, and a non-zero exit is still `completed`.
    assert!(matches!(
        tool(&c, "tool.execute.after.shell-false.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert!(matches!(
        tool(&c, "tool.execute.after.shell-worktree.json"),
        ToolUse::Shell { failed: false, .. }
    ));
    // A relative path with no base stays relative; no guess on creation.
    assert_eq!(
        tool(&c, "tool.execute.after.write-create.json"),
        ToolUse::FileWrite {
            path: WritePath::Relative("notes.txt".into()),
            change: FileChange::Unknown
        }
    );
    assert_eq!(
        event(&c, "fork/session.hook.fork.json").kind,
        EventKind::SessionStart {
            source: StartSource::Fork,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    // The plugin may add the parent it asked OpenCode for (P04 contract), or
    // forward a raw `session.forked` event envelope.
    for raw in [
        br#"{"sessionID":"ses_FORK","forkedFrom":"ses_ORIG","directory":"/Users/USER/src/demo"}"#.as_slice(),
        br#"{"type":"session.forked","location":{"directory":"/Users/USER/src/demo"},"data":{"sessionID":"ses_FORK","parentID":"ses_ORIG"}}"#.as_slice(),
    ] {
        let with_parent =
            bitrot_sanitation_core::hook::opencode::parse("session-forked", raw).unwrap();
        assert!(matches!(
            with_parent,
            Parsed::Event(bitrot_sanitation_core::hook::HookEvent {
                ref session,
                cwd: Some(ref cwd),
                kind: EventKind::SessionStart {
                    source: StartSource::Fork,
                    forked_from: Some(ref p),
                    ..
                },
                ..
            }) if session == "ses_FORK" && p == "ses_ORIG" && cwd == Path::new("/Users/USER/src/demo")
        ));
    }
    assert_eq!(
        event(&c, "session.execution.succeeded.json").kind,
        EventKind::ExecutionEnded {
            reason: "succeeded".to_owned()
        }
    );
    // Live v2.5.1 captures: root session.created, session.deleted,
    // session.execution.interrupted (reason: "user"), session.compaction.ended
    // -> post-compact, tool.execute.before -> pre-tool (without input.workdir),
    // and tool.execute.after with OPENCODE_SESSION_ID.
    let v251_root = event(&c, "session.created.root-v251.json");
    assert_eq!(v251_root.session, "ses_FAKE8000000000000000000000");
    assert_eq!(
        v251_root.cwd.as_deref(),
        Some(Path::new("/Users/USER/src/demo"))
    );
    assert_eq!(
        v251_root.kind,
        EventKind::SessionStart {
            source: StartSource::Startup,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "session.deleted.json").kind,
        EventKind::SessionEnd {
            reason: "deleted".to_owned()
        }
    );
    assert_eq!(
        event(&c, "session.execution.interrupted.user.json").kind,
        EventKind::ExecutionEnded {
            reason: "user".to_owned()
        }
    );
    assert_eq!(
        event(&c, "session.compaction.ended.json").kind,
        EventKind::Compacted
    );
    assert_eq!(
        ignored(&c, "session.compaction.started.json"),
        IgnoreReason::UnknownEvent
    );
    assert_eq!(
        ignored(&c, "session.tool.failed.guard-deny-v251.json"),
        IgnoreReason::UnknownEvent
    );
    assert!(matches!(
        &event(&c, "tool.execute.before.shell-v251.json").kind,
        EventKind::PreToolUse { command, cwd }
            if command.contains("OPENCODE|BROT") && cwd.is_none()
    ));
    assert!(matches!(
        tool(&c, "tool.execute.after.shell-env-v251.json"),
        ToolUse::Shell {
            failed: false,
            output: Some(ref out),
            cwd: None,
            ..
        } if out.contains("OPENCODE_SESSION_ID=ses_FAKE6000000000000000000000")
    ));
    // Not forwarded by the plugin: ignored, never an error.
    assert_eq!(
        ignored(&c, "location.shutdown.json"),
        IgnoreReason::UnknownEvent
    );
    // P17 interactive capture: in the TUI, /clear delivers a new root
    // session.created (no parentID), unlike `opencode run`.
    assert!(matches!(
        &event(&c, "session.created.clear-root.json").kind,
        EventKind::SessionStart { .. }
    ));
    insta::assert_json_snapshot!("opencode", snapshot(&c));
}

#[test]
fn codex_fixtures() {
    let c = cases(Harness::Codex);
    let start = event(&c, "SessionStart.json");
    assert_eq!(start.session, "00000000-0000-4000-8000-000000000001");
    assert_eq!(start.transcript, None, "Codex sends transcript_path: null");
    // Codex sends no exit status (tool_response is a string), and `false`
    // arrives as a plain PostToolUse: every Codex command counts as
    // succeeded (owner decision, option A).
    match tool(&c, "PostToolUse.bash-worktree.json") {
        ToolUse::Shell {
            command,
            failed,
            output,
            cwd,
            ..
        } => {
            assert_eq!(command, "git worktree add wt/x-fix -b x-fix");
            assert!(!failed);
            assert!(output.unwrap().contains("Preparing worktree"));
            assert_eq!(cwd.unwrap(), Path::new("/Users/USER/src/demo"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUse.bash-false.json"),
        ToolUse::Shell { failed: false, .. }
    ));
    // The cwd is the directory from before the command.
    match tool(&c, "PostToolUse.bash-cd.json") {
        ToolUse::Shell { cwd, .. } => {
            assert_eq!(cwd.unwrap(), Path::new("/Users/USER/src/demo"));
        }
        other => panic!("{other:?}"),
    }
    // P17 capture (codex-cli 0.171.0): `session_id` is the parent and
    // `agent_id` the child.
    let sub = event(&c, "SubagentStart.json");
    assert_eq!(sub.session, "00000000-0000-4000-8000-000000000001");
    assert!(matches!(
        &sub.kind,
        EventKind::SubagentStart { child, .. } if child == "00000000-0000-4000-8000-000000000003"
    ));
    assert!(matches!(
        &event(&c, "SubagentStop.json").kind,
        EventKind::SubagentStop { child } if child == "00000000-0000-4000-8000-000000000003"
    ));
    assert!(matches!(
        event(&c, "PostCompact.json").kind,
        EventKind::Compacted
    ));
    // Compaction, resume and fork arrive as SessionStart with their source;
    // resume keeps the session ID, fork has a new one and no parent field.
    for (file, want, id) in [
        ("SessionStart.compact.json", StartSource::Compact, "1"),
        ("SessionStart.resume.json", StartSource::Resume, "1"),
        ("SessionStart.fork.json", StartSource::Fork, "4"),
    ] {
        let e = event(&c, file);
        assert_eq!(
            e.session,
            format!("00000000-0000-4000-8000-00000000000{id}"),
            "{file}"
        );
        assert!(
            matches!(&e.kind, EventKind::SessionStart { source, forked_from: None, .. } if *source == want),
            "{file}: {:?}",
            e.kind
        );
    }
    assert!(matches!(
        &event(&c, "documented/PostToolUse.apply-patch.json").kind,
        EventKind::ToolUsed {
            tool: ToolUse::FileWrites { writes }
        } if writes.len() == 1
    ));
    // P17 interactive capture: /clear starts a new ID with source clear and
    // sends no SessionEnd for the old session; the new one ends on quit.
    assert!(matches!(
        &event(&c, "SessionStart.clear.json").kind,
        EventKind::SessionStart {
            source: StartSource::Clear,
            ..
        }
    ));
    insta::assert_json_snapshot!("codex", snapshot(&c));
}

#[test]
fn antigravity_fixtures() {
    let c = cases(Harness::Antigravity);
    let start = event(&c, "SessionStart.json");
    assert_eq!(start.session, "00000000-0000-4000-8000-000000000001");
    assert_eq!(
        start.cwd.as_deref(),
        Some(Path::new("/Users/USER/src/demo"))
    );
    assert!(start.transcript.is_some());
    assert_eq!(
        start.kind,
        EventKind::SessionStart {
            source: StartSource::Startup,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    let ws_start = event(&c, "SessionStart.workspace-paths.json");
    assert_eq!(ws_start.session, "00000000-0000-4000-8000-000000000002");
    assert_eq!(
        ws_start.cwd.as_deref(),
        Some(Path::new("/Users/USER/src/demo"))
    );
    match tool(&c, "PostToolUse.run-command-worktree.json") {
        ToolUse::Shell {
            command,
            failed,
            output,
            cwd,
            ..
        } => {
            assert_eq!(command, "git worktree add wt/x-fix -b x-fix");
            assert!(!failed);
            assert_eq!(output, None);
            assert_eq!(cwd.as_deref(), Some(Path::new("/Users/USER/src/demo")));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUse.run-command-failed.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert_eq!(
        tool(&c, "PostToolUse.write-file-create.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Created,
        }
    );
    assert_eq!(
        tool(&c, "PostToolUse.write-file-overwrite.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Unknown,
        }
    );
    assert_eq!(
        tool(&c, "PostToolUse.write-file-append.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Unknown,
        }
    );
    assert_eq!(
        tool(&c, "PostToolUse.write-to-file-create.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Created,
        }
    );
    assert_eq!(
        tool(&c, "PostToolUse.write-to-file-overwrite.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Unknown,
        }
    );
    assert_eq!(
        ignored(&c, "PostToolUse.read-file.json"),
        IgnoreReason::UntrackedTool("read_file".to_owned())
    );
    assert_eq!(
        event(&c, "Stop.json").kind,
        EventKind::ExecutionEnded {
            reason: "NO_TOOL_CALL".to_owned(),
        }
    );
    assert!(matches!(
        &event(&c, "PreToolUse.run-command.json").kind,
        EventKind::PreToolUse { command, cwd }
            if command == "git worktree add wt/x-fix -b x-fix"
                && cwd.as_deref() == Some(Path::new("/Users/USER/src/demo"))
    ));
    // Antigravity v1.5.22+: PostToolUse.result output & non-zero exit code,
    // and rootConversationId subagent attribution.
    let pr = event(&c, "PostToolUse.run-command-pr.json");
    assert_eq!(
        (pr.session.as_str(), pr.subagent.as_deref()),
        ("00000000-0000-4000-8000-000000000001", None)
    );
    match tool(&c, "PostToolUse.run-command-pr.json") {
        ToolUse::Shell { failed, output, .. } => {
            assert!(!failed);
            assert_eq!(
                output.as_deref(),
                Some("https://github.com/acme/demo/pull/42\n")
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUse.run-command-exit-nonzero.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    for file in [
        "SessionStart.subagent.json",
        "PreToolUse.subagent-run-command.json",
        "PostToolUse.subagent-worktree.json",
        "Stop.subagent.json",
    ] {
        let ev = event(&c, file);
        assert_eq!(
            (ev.session.as_str(), ev.subagent.as_deref()),
            (
                "00000000-0000-4000-8000-000000000001",
                Some("00000000-0000-4000-8000-000000000010")
            ),
            "{file}"
        );
    }
    assert_eq!(
        event(&c, "SessionStart.subagent.json").kind,
        EventKind::SessionStart {
            source: StartSource::Subagent,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    insta::assert_json_snapshot!("antigravity", snapshot(&c));
}

#[test]
fn borg1_fixtures() {
    let c = cases(Harness::Borg1);
    let start = event(&c, "SessionStart.json");
    assert_eq!(start.session, "00000000-0000-4000-8000-000000000001");
    assert_eq!(
        start.cwd.as_deref(),
        Some(Path::new("/Users/USER/src/demo"))
    );
    assert!(start.transcript.is_some());
    assert_eq!(
        start.kind,
        EventKind::SessionStart {
            source: StartSource::Startup,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.compact.json").kind,
        EventKind::SessionStart {
            source: StartSource::Compact,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.fork.json").kind,
        EventKind::SessionStart {
            source: StartSource::Fork,
            forked_from: Some("00000000-0000-4000-8000-000000000001".to_owned()),
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.clear.json").kind,
        EventKind::SessionStart {
            source: StartSource::Clear,
            forked_from: None,
            cleared_from: Some("00000000-0000-4000-8000-000000000001".to_owned()),
            synthetic: false,
        }
    );
    let sub_start = event(&c, "SessionStart.subagent.json");
    assert_eq!(sub_start.session, "00000000-0000-4000-8000-000000000001");
    assert_eq!(
        sub_start.kind,
        EventKind::SubagentStart {
            child: "00000000-0000-4000-8000-000000000010".to_owned(),
            agent_type: None,
        }
    );
    let sub_end = event(&c, "SessionEnd.subagent.json");
    assert_eq!(sub_end.session, "00000000-0000-4000-8000-000000000001");
    assert_eq!(
        sub_end.subagent.as_deref(),
        Some("00000000-0000-4000-8000-000000000010")
    );
    assert_eq!(
        sub_end.kind,
        EventKind::SessionEnd {
            reason: "subagent_complete".to_owned(),
        }
    );
    assert!(matches!(
        &event(&c, "PreToolUse.bash.json").kind,
        EventKind::PreToolUse { command, cwd }
            if command == "git worktree add wt/x-fix -b x-fix"
                && cwd.as_deref() == Some(Path::new("/Users/USER/src/demo"))
    ));
    assert!(matches!(
        &event(&c, "PreToolUse.monitor.json").kind,
        EventKind::PreToolUse { command, cwd }
            if command == "rm -rf /Users/USER/src/demo/scratch.txt"
                && cwd.as_deref() == Some(Path::new("/Users/USER/src/demo"))
    ));
    match tool(&c, "PostToolUse.bash-pr-create.json") {
        ToolUse::Shell {
            command,
            failed,
            exit_known,
            pending,
            output,
            cwd,
        } => {
            assert_eq!(command, "gh pr create --fill");
            assert!(!failed);
            assert!(exit_known);
            assert!(!pending);
            assert_eq!(
                output.as_deref(),
                Some("https://github.com/acme/demo/pull/42\n")
            );
            assert_eq!(cwd.as_deref(), Some(Path::new("/Users/USER/src/demo")));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUse.bash-failed.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert!(matches!(
        tool(&c, "PostToolUse.bash-legacy-failed.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert_eq!(
        tool(&c, "PostToolUse.write-create.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Created,
        }
    );
    assert_eq!(
        tool(&c, "PostToolUse.write-overwrite.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Modified,
        }
    );
    assert_eq!(
        tool(&c, "PostToolUse.write-legacy.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Unknown,
        }
    );
    assert_eq!(
        ignored(&c, "PostToolUse.read.json"),
        IgnoreReason::UntrackedTool("Read".to_owned())
    );
    insta::assert_json_snapshot!("borg1", snapshot(&c));
}

#[test]
fn pi_fixtures() {
    let c = cases(Harness::Pi);
    let start = event(&c, "SessionStart.json");
    assert_eq!(start.session, "00000000-0000-4000-8000-000000000001");
    assert_eq!(
        start.cwd.as_deref(),
        Some(Path::new("/Users/USER/src/demo"))
    );
    assert!(start.transcript.is_some());
    assert_eq!(
        start.kind,
        EventKind::SessionStart {
            source: StartSource::Startup,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.new.json").kind,
        EventKind::SessionStart {
            source: StartSource::Clear,
            forked_from: None,
            cleared_from: Some("00000000-0000-4000-8000-000000000001".to_owned()),
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.fork.json").kind,
        EventKind::SessionStart {
            source: StartSource::Fork,
            forked_from: Some("00000000-0000-4000-8000-000000000001".to_owned()),
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.cli-fork.json").kind,
        EventKind::SessionStart {
            source: StartSource::Fork,
            forked_from: Some("00000000-0000-4000-8000-000000000001".to_owned()),
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.resume.json").kind,
        EventKind::SessionStart {
            source: StartSource::Resume,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionEnd.quit.json").kind,
        EventKind::SessionEnd {
            reason: "quit".to_owned(),
        }
    );
    assert_eq!(
        event(&c, "SessionEnd.reload.json").kind,
        EventKind::ExecutionEnded {
            reason: "reload".to_owned(),
        }
    );
    assert!(matches!(
        &event(&c, "PreToolUse.bash.json").kind,
        EventKind::PreToolUse { command, cwd }
            if command == "git worktree add wt/x-fix -b x-fix"
                && cwd.as_deref() == Some(Path::new("/Users/USER/src/demo"))
    ));
    assert_eq!(
        ignored(&c, "PreToolUse.read.json"),
        IgnoreReason::UntrackedTool("read".to_owned())
    );
    match tool(&c, "PostToolUse.bash-worktree.json") {
        ToolUse::Shell {
            command,
            failed,
            output,
            cwd,
            ..
        } => {
            assert_eq!(command, "git worktree add wt/x-fix -b x-fix");
            assert!(!failed);
            assert!(output.as_deref().unwrap().contains("Preparing worktree"));
            assert_eq!(cwd.as_deref(), Some(Path::new("/Users/USER/src/demo")));
        }
        other => panic!("{other:?}"),
    }
    match tool(&c, "PostToolUse.bash-pr.json") {
        ToolUse::Shell {
            command,
            failed,
            output,
            ..
        } => {
            assert_eq!(command, "gh pr create --fill");
            assert!(!failed);
            assert_eq!(
                output.as_deref(),
                Some("https://github.com/acme/demo/pull/42\n")
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "PostToolUse.bash-failed.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert_eq!(
        tool(&c, "PostToolUse.write.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Unknown,
        }
    );
    assert_eq!(
        ignored(&c, "PostToolUse.powershell.json"),
        IgnoreReason::UntrackedTool("powershell".to_owned())
    );
    assert_eq!(event(&c, "PostCompact.json").kind, EventKind::Compacted);
    insta::assert_json_snapshot!("pi", snapshot(&c));
}

#[test]
fn deepseek_harness_fixtures() {
    let c = cases(Harness::DeepSeekHarness);
    let root_id = "00000000-0000-4000-8000-000000000001";
    let fork_id = "00000000-0000-4000-8000-000000000002";
    let child_id = "00000000-0000-4000-8000-000000000003";

    let start = event(&c, "SessionStart.json");
    assert_eq!(start.session, root_id);
    assert_eq!(
        start.cwd.as_deref(),
        Some(Path::new("/Users/USER/src/demo"))
    );
    assert!(start.transcript.is_some());
    assert_eq!(
        start.kind,
        EventKind::SessionStart {
            source: StartSource::Startup,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    assert_eq!(
        event(&c, "SessionStart.resume.json").kind,
        EventKind::SessionStart {
            source: StartSource::Resume,
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        }
    );
    let fork = event(&c, "SessionStart.fork-rewind.json");
    assert_eq!(fork.session, fork_id);
    assert_eq!(
        fork.kind,
        EventKind::SessionStart {
            source: StartSource::Fork,
            forked_from: Some(root_id.to_owned()),
            cleared_from: None,
            synthetic: false,
        }
    );
    let sub_origin = event(&c, "SessionStart.subagent-origin.json");
    assert_eq!(sub_origin.session, root_id);
    assert_eq!(
        sub_origin.kind,
        EventKind::SubagentStart {
            child: child_id.to_owned(),
            agent_type: Some("subagent".to_owned()),
        }
    );
    assert_eq!(
        event(&c, "SessionEnd.json").kind,
        EventKind::SessionEnd {
            reason: "disposed".to_owned(),
        }
    );
    assert_eq!(
        event(&c, "PreToolUse.bash.json").kind,
        EventKind::PreToolUse {
            command: "git worktree add wt/x-fix -b x-fix".to_owned(),
            cwd: Some(PathBuf::from("/Users/USER/src/demo")),
        }
    );
    assert_eq!(
        event(&c, "PreToolUse.pwsh.json").kind,
        EventKind::PreToolUse {
            command: "rm -rf /Users/USER/src/demo/scratch.txt".to_owned(),
            cwd: Some(PathBuf::from("/Users/USER/src/demo")),
        }
    );
    match tool(&c, "ToolAfter.bash-worktree.json") {
        ToolUse::Shell {
            command,
            failed,
            exit_known,
            pending,
            output,
            cwd,
        } => {
            assert_eq!(command, "git worktree add wt/x-fix -b x-fix");
            assert!(!failed);
            assert!(exit_known);
            assert!(!pending);
            assert!(output.unwrap().contains("Preparing worktree"));
            assert_eq!(cwd.as_deref(), Some(Path::new("/Users/USER/src/demo")));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        tool(&c, "ToolAfter.bash-pr-create.json"),
        ToolUse::Shell {
            failed: false,
            output: Some(ref o),
            ..
        } if o.contains("https://github.com/acme/demo/pull/42")
    ));
    assert!(matches!(
        tool(&c, "ToolAfter.bash-failed.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert!(matches!(
        tool(&c, "ToolAfter.bash-background.json"),
        ToolUse::Shell {
            failed: true,
            exit_known: false,
            pending: true,
            ..
        }
    ));
    assert!(matches!(
        tool(&c, "ToolAfter.bash-pty-failed.json"),
        ToolUse::Shell { failed: true, .. }
    ));
    assert_eq!(
        ignored(&c, "ToolAfter.bash-remote.json"),
        IgnoreReason::RemoteHost
    );
    assert!(matches!(
        tool(&c, "ToolAfter.pwsh-branch.json"),
        ToolUse::Shell { failed: false, .. }
    ));
    assert_eq!(
        tool(&c, "ToolAfter.write-create.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/notes.txt".into()),
            change: FileChange::Created,
        }
    );
    assert_eq!(
        tool(&c, "ToolAfter.write-update.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/existing.txt".into()),
            change: FileChange::Modified,
        }
    );
    assert_eq!(
        ignored(&c, "ToolAfter.write-failed.json"),
        IgnoreReason::FailedFileWrite
    );
    assert_eq!(
        tool(&c, "ToolAfter.str-replace-create.json"),
        ToolUse::FileWrite {
            path: WritePath::Absolute("/Users/USER/src/demo/created.txt".into()),
            change: FileChange::Created,
        }
    );
    assert_eq!(
        ignored(&c, "ToolAfter.read.json"),
        IgnoreReason::UntrackedTool("read".to_owned())
    );
    assert_eq!(
        event(&c, "SubagentStart.json").kind,
        EventKind::SubagentStart {
            child: child_id.to_owned(),
            agent_type: Some("dsh-subagent".to_owned()),
        }
    );
    assert_eq!(
        event(&c, "SubagentStop.json").kind,
        EventKind::SubagentStop {
            child: child_id.to_owned(),
        }
    );
    assert_eq!(event(&c, "PostCompact.json").kind, EventKind::Compacted);
    assert_eq!(ignored(&c, "TurnEnd.json"), IgnoreReason::UnknownEvent);
    insta::assert_json_snapshot!("deepseek_harness", snapshot(&c));
}

/// A Codex response that does carry a non-zero `exit_code` still counts as
/// failed; one without it counts as succeeded.
#[test]
fn codex_exit_code_when_present() {
    let env = HookEnv::default();
    let mut v = json!({"session_id": "s", "hook_event_name": "PostToolUse",
                       "tool_name": "Bash", "tool_input": {"command": "true"},
                       "tool_response": ""});
    assert!(matches!(
        the_event(parsed(Harness::Codex, "post-tool-use", &v, &env)).kind,
        EventKind::ToolUsed {
            tool: ToolUse::Shell { failed: false, .. }
        }
    ));
    v["tool_response"] = json!({"exit_code": 2, "stdout": ""});
    assert!(matches!(
        the_event(parsed(Harness::Codex, "post-tool-use", &v, &env)).kind,
        EventKind::ToolUsed {
            tool: ToolUse::Shell { failed: true, .. }
        }
    ));
}

/// What each harness gets on stdout. Only `SessionStart` has a context
/// slot (filled in a later lane); everything else prints nothing.
#[test]
fn stdout_is_harness_correct() {
    let context = HookOutput::SessionContext("2 objects outstanding".to_owned());
    let mut rendered = BTreeMap::new();
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Antigravity,
        Harness::Borg1,
        Harness::Pi,
        Harness::DeepSeekHarness,
    ] {
        let start = match h {
            Harness::OpenCode => "session-created",
            _ => "session-start",
        };
        if h == Harness::Antigravity {
            assert_eq!(
                render(h, start, &HookOutput::Nothing).as_deref(),
                Some("{}")
            );
            assert_eq!(
                render(h, "post-tool-use", &context).as_deref(),
                Some("{}"),
                "context only at start"
            );
            assert_eq!(render(h, "stop", &context).as_deref(), Some("{}"));
            assert_eq!(render(h, "pre-tool-use", &context), None);
        } else {
            assert_eq!(render(h, start, &HookOutput::Nothing), None);
            assert_eq!(
                render(h, "post-tool-use", &context),
                None,
                "context only at start"
            );
        }
        let text = render(h, start, &context).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        rendered.insert(h.as_str().to_owned(), v);
    }
    insta::assert_json_snapshot!("stdout_session_context", rendered);
}

fn parsed(h: Harness, event: &str, payload: &Value, env: &HookEnv) -> Result<Parsed, String> {
    parse(h, event, payload.to_string().as_bytes(), env).map_err(|e| e.message)
}

fn the_event(p: Result<Parsed, String>) -> bitrot_sanitation_core::hook::HookEvent {
    match p {
        Ok(Parsed::Event(e)) => e,
        other => panic!("not an event: {other:?}"),
    }
}

/// E4: payload IDs are bounded and free of control characters; directories
/// are used only when absolute.
#[test]
fn payload_ids_are_bounded_and_directories_must_be_absolute() {
    let env = HookEnv::default();
    let long = "a".repeat(257);
    for bad in [long.as_str(), "a\u{0}b", "a\nb"] {
        for (h, ev, v) in [
            (
                Harness::ClaudeCode,
                "session-start",
                json!({"session_id": bad}),
            ),
            (Harness::Codex, "session-start", json!({"session_id": bad})),
            (Harness::Muse, "session-start", json!({"session_id": bad})),
            (
                Harness::ClaudeCode,
                "subagent-start",
                json!({"session_id": "p", "agent_id": bad}),
            ),
            (
                Harness::OpenCode,
                "session-created",
                json!({"data": {"sessionID": bad}}),
            ),
            (
                Harness::OpenCode,
                "session-created",
                json!({"data": {"sessionID": "c", "parentID": bad}}),
            ),
            (
                Harness::Antigravity,
                "session-start",
                json!({"conversationId": bad}),
            ),
            (
                Harness::Antigravity,
                "session-start",
                json!({"conversationId": "c", "rootConversationId": bad}),
            ),
            (Harness::Borg1, "session-start", json!({"session_id": bad})),
            (
                Harness::Borg1,
                "session-start",
                json!({"session_id": "c", "parent_session_id": bad, "is_subagent": true}),
            ),
            (
                Harness::DeepSeekHarness,
                "session-start",
                json!({"sessionId": bad}),
            ),
            (
                Harness::DeepSeekHarness,
                "subagent-start",
                json!({"parentSessionId": "p", "id": bad}),
            ),
        ] {
            assert!(
                parsed(h, ev, &v, &env).is_err(),
                "{h} {ev} {:?}",
                &bad[..bad.len().min(8)]
            );
        }
    }
    let ok = "a".repeat(256);
    the_event(parsed(
        Harness::ClaudeCode,
        "session-start",
        &json!({"session_id": ok}),
        &env,
    ));
    // A bad MUSE_SESSION_ID is treated as absent: no parent is guessed.
    let muse = parsed(
        Harness::Muse,
        "subagent-start",
        &json!({"session_id": "c", "child_session_id": "c", "subagent_id": "u"}),
        &HookEnv {
            muse_session_id: Some("p\nq".to_owned()),
        },
    );
    assert!(
        matches!(muse, Ok(Parsed::Ignored(ref i)) if i.reason == IgnoreReason::NoParentSession),
        "{muse:?}"
    );

    let rel = the_event(parsed(
        Harness::ClaudeCode,
        "session-start",
        &json!({"session_id": "s", "cwd": "rel/dir", "transcript_path": "t.jsonl"}),
        &env,
    ));
    assert_eq!((rel.cwd, rel.transcript), (None, None));
    let shell = the_event(parsed(
        Harness::Muse,
        "post-tool-use",
        &json!({"session_id": "s", "cwd": "rel", "tool_name": "bash",
                "tool_input": {"command": "ls", "workdir": "also/rel"},
                "tool_response": "{\"exit_code\":0}"}),
        &env,
    ));
    assert!(
        matches!(
            shell.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell { cwd: None, .. }
            }
        ),
        "{shell:?}"
    );
    let oc = the_event(parsed(
        Harness::OpenCode,
        "tool-after",
        &json!({"tool": "write", "sessionID": "s", "status": "completed",
                "directory": "rel", "input": {"path": "n.txt"}}),
        &env,
    ));
    assert_eq!(oc.cwd, None);
    assert!(matches!(
        oc.kind,
        EventKind::ToolUsed {
            tool: ToolUse::FileWrite {
                path: WritePath::Relative(_),
                ..
            }
        }
    ));
}

/// N1: a relative shell `workdir` is unknown even when the session
/// directory is absolute; it never falls back to the session directory.
/// An absent `workdir` still does.
#[test]
fn a_relative_workdir_does_not_fall_back_to_the_session_directory() {
    let env = HookEnv::default();
    let shell_cwd =
        |h: Harness, event: &str, payload: Value| match the_event(parsed(h, event, &payload, &env))
            .kind
        {
            EventKind::ToolUsed {
                tool: ToolUse::Shell { cwd, .. },
            } => cwd,
            other => panic!("{other:?}"),
        };
    let muse = |workdir: Option<&str>| {
        let mut input = json!({"command": "git branch foo"});
        if let Some(w) = workdir {
            input["workdir"] = json!(w);
        }
        shell_cwd(
            Harness::Muse,
            "post-tool-use",
            json!({"session_id": "s", "cwd": "/w/outer", "tool_name": "bash",
                   "tool_input": input, "tool_response": "{\"exit_code\":0}"}),
        )
    };
    let opencode = |workdir: Option<&str>| {
        let mut input = json!({"command": "git branch foo"});
        if let Some(w) = workdir {
            input["workdir"] = json!(w);
        }
        shell_cwd(
            Harness::OpenCode,
            "tool-after",
            json!({"tool": "shell", "sessionID": "s", "status": "completed",
                   "directory": "/w/outer", "input": input,
                   "result": {"output": {"output": "", "exitCode": 0}}}),
        )
    };
    let antigravity = |workdir: Option<&str>| {
        let mut args = json!({"CommandLine": "git branch foo"});
        if let Some(w) = workdir {
            args["Cwd"] = json!(w);
        }
        shell_cwd(
            Harness::Antigravity,
            "post-tool-use",
            json!({"conversationId": "s", "cwd": "/w/outer",
                   "toolCall": {"name": "run_command", "args": args}}),
        )
    };
    let deepseek = |workdir: Option<&str>| {
        let mut input = json!({"command": "git branch foo"});
        if let Some(w) = workdir {
            input["workdir"] = json!(w);
        }
        shell_cwd(
            Harness::DeepSeekHarness,
            "tool-after",
            json!({"sessionId": "s", "cwd": "/w/outer", "tool": "bash",
                   "input": input,
                   "result": {"isError": false, "value": {"kind": "foreground", "exitCode": 0, "stdout": {"text": ""}}}}),
        )
    };
    for f in [
        &muse as &dyn Fn(Option<&str>) -> Option<PathBuf>,
        &opencode,
        &antigravity,
        &deepseek,
    ] {
        assert_eq!(f(Some("proj")), None, "relative workdir: unknown");
        assert_eq!(f(Some("/w/abs")), Some(PathBuf::from("/w/abs")));
        assert_eq!(
            f(None),
            Some(PathBuf::from("/w/outer")),
            "absent: session dir"
        );
    }
}

/// E5: a `post-tool-use` without a `tool_response` object is a failed
/// command; a `hook_event_name` that disagrees with the event is an error.
#[test]
fn claude_code_needs_a_tool_response_and_a_matching_event_name() {
    let env = HookEnv::default();
    let pre_shaped = json!({"session_id": "s", "tool_name": "Bash",
                            "tool_input": {"command": "git branch pre"}});
    let e = the_event(parsed(
        Harness::ClaudeCode,
        "post-tool-use",
        &pre_shaped,
        &env,
    ));
    assert!(
        matches!(
            e.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell { failed: true, .. }
            }
        ),
        "{e:?}"
    );
    let mut named = pre_shaped.clone();
    named["hook_event_name"] = json!("PreToolUse");
    assert!(parsed(Harness::ClaudeCode, "post-tool-use", &named, &env).is_err());
    named["hook_event_name"] = json!("PostToolUse");
    named["tool_response"] = json!({"stdout": ""});
    let e = the_event(parsed(Harness::ClaudeCode, "post-tool-use", &named, &env));
    assert!(matches!(
        e.kind,
        EventKind::ToolUsed {
            tool: ToolUse::Shell { failed: false, .. }
        }
    ));
    let mut muse = json!({"session_id": "s", "hook_event_name": "SessionEnd"});
    assert!(parsed(Harness::Muse, "session-start", &muse, &env).is_err());
    muse["hook_event_name"] = json!("SessionStart");
    the_event(parsed(Harness::Muse, "session-start", &muse, &env));
}

/// E7: two noisy shapes are ignored, not errors.
#[test]
fn a_missing_tool_name_or_an_array_command_is_ignored() {
    let env = HookEnv::default();
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::Borg1,
    ] {
        let no_tool = json!({"session_id": "s"});
        assert!(
            matches!(
                parsed(h, "post-tool-use-failure", &no_tool, &env),
                Ok(Parsed::Ignored(_))
            ),
            "{h}"
        );
        let tool = if h == Harness::Muse { "bash" } else { "Bash" };
        let array = json!({"session_id": "s", "tool_name": tool,
                           "tool_input": {"command": ["git", "status"]},
                           "tool_response": {}});
        assert!(
            matches!(
                parsed(h, "post-tool-use", &array, &env),
                Ok(Parsed::Ignored(_))
            ),
            "{h}"
        );
    }
}

/// H5: Codex's event name is compared leniently (kept after the capture) and
/// a mismatch is ignored, not an error; Claude Code and Muse stay strict.
#[test]
fn codex_event_names_are_compared_leniently() {
    let env = HookEnv::default();
    for name in [
        "SessionStart",
        "session_start",
        "SESSION-START",
        "sessionstart",
    ] {
        let v = json!({"session_id": "s", "hook_event_name": name});
        the_event(parsed(Harness::Codex, "session-start", &v, &env));
    }
    let v = json!({"session_id": "s", "hook_event_name": "SessionEnd"});
    let p = parsed(Harness::Codex, "session-start", &v, &env);
    assert!(
        matches!(&p, Ok(Parsed::Ignored(i)) if i.reason == IgnoreReason::EventNameMismatch),
        "{p:?}"
    );
    let v = json!({"session_id": "s", "hook_event_name": "session_start"});
    assert!(parsed(Harness::ClaudeCode, "session-start", &v, &env).is_err());
    assert!(parsed(Harness::Muse, "session-start", &v, &env).is_err());
}

/// P21: OpenCode `post-compact` parsing and per-harness `PostCompactContext`
/// stdout envelopes (and event/output mismatch guards).
#[test]
fn p21_post_compact_adapter_and_stdout_envelopes() {
    let env = HookEnv::default();
    for payload in [
        json!({"type": "session.compaction.completed", "data": {"sessionID": "ses_OC1"}}),
        json!({"sessionID": "ses_OC1", "directory": "/w/demo"}),
    ] {
        let ev = the_event(parsed(Harness::OpenCode, "post-compact", &payload, &env));
        assert_eq!(ev.harness, Harness::OpenCode);
        assert_eq!(ev.session, "ses_OC1");
        assert_eq!(ev.kind, EventKind::Compacted);
    }
    assert!(parsed(Harness::OpenCode, "post-compact", &json!({}), &env).is_err());
    assert!(
        parsed(
            Harness::OpenCode,
            "post-compact",
            &json!({"sessionID": "bad\nid"}),
            &env
        )
        .is_err()
    );

    let compact = HookOutput::PostCompactContext("1 tracked object".to_owned());
    let start_ctx = HookOutput::SessionContext("1 cleared blocker".to_owned());
    let mut rendered = BTreeMap::new();
    // Claude Code discards PostCompact stdout and re-injects post-compaction
    // context on the following SessionStart(source="compact").
    assert!(!is_post_compact(Harness::ClaudeCode, "post-compact"));
    assert!(is_post_compact(Harness::ClaudeCode, "session-start"));
    assert_eq!(
        render(Harness::ClaudeCode, "post-compact", &HookOutput::Nothing),
        None
    );
    assert_eq!(
        render(Harness::ClaudeCode, "post-compact", &start_ctx),
        None,
        "claude-code: SessionContext must not render on post-compact"
    );
    assert_eq!(
        render(Harness::ClaudeCode, "post-compact", &compact),
        None,
        "claude-code: PostCompactContext must not render on post-compact"
    );
    let cc_text = render(Harness::ClaudeCode, "session-start", &compact).unwrap();
    let cc_v: Value = serde_json::from_str(&cc_text).unwrap();
    assert_eq!(cc_v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    rendered.insert(Harness::ClaudeCode.as_str().to_owned(), cc_v);

    for h in [
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Pi,
        Harness::DeepSeekHarness,
    ] {
        let start_event = match h {
            Harness::OpenCode => "session-created",
            _ => "session-start",
        };
        assert!(is_post_compact(h, "post-compact"));
        assert!(!is_post_compact(h, start_event));
        assert_eq!(render(h, "post-compact", &HookOutput::Nothing), None);
        assert_eq!(
            render(h, "post-compact", &start_ctx),
            None,
            "{h}: SessionContext must not render on post-compact"
        );
        assert_eq!(
            render(h, start_event, &compact),
            None,
            "{h}: PostCompactContext must not render on {start_event}"
        );
        let text = render(h, "post-compact", &compact).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        rendered.insert(h.as_str().to_owned(), v);
    }
    assert!(!is_post_compact(Harness::Antigravity, "post-compact"));
    assert!(!is_post_compact(Harness::Other, "post-compact"));
    assert_eq!(
        render(Harness::Antigravity, "post-compact", &compact),
        None,
        "Antigravity does not handle post-compact"
    );
    assert_eq!(
        render(Harness::Borg1, "post-compact", &compact),
        None,
        "Borg One uses session-start with source=compact rather than post-compact"
    );
    assert_eq!(render(Harness::Other, "post-compact", &compact), None);
    insta::assert_json_snapshot!("stdout_post_compact_context", rendered);
}

/// P24-TS03: `pre-tool` parsing across all 5 harnesses (including untracked
/// tools and event name mismatch checks) and per-harness `PreToolWarn` /
/// `PreToolBlock` stdout envelopes.
#[test]
fn p24_ts03_pre_tool_adapter_and_stdout_envelopes() {
    let env = HookEnv::default();

    // Claude Code `PreToolUse` with `Bash` parses cleanly; `Read` is ignored;
    // mismatched `hook_event_name` is an error.
    let cc_ok = the_event(parsed(
        Harness::ClaudeCode,
        "pre-tool",
        &json!({
            "session_id": "s-1",
            "cwd": "/w/demo",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf /w/demo/out" }
        }),
        &env,
    ));
    assert_eq!(
        cc_ok.kind,
        EventKind::PreToolUse {
            command: "rm -rf /w/demo/out".to_owned(),
            cwd: Some(PathBuf::from("/w/demo")),
        }
    );
    assert!(matches!(
        parsed(
            Harness::ClaudeCode,
            "pre-tool",
            &json!({
                "session_id": "s-1",
                "hook_event_name": "PreToolUse",
                "tool_name": "Read",
                "tool_input": { "file_path": "/w/a" }
            }),
            &env,
        ),
        Ok(Parsed::Ignored(i)) if i.reason == IgnoreReason::UntrackedTool("Read".to_owned())
    ));
    assert!(
        parsed(
            Harness::ClaudeCode,
            "pre-tool",
            &json!({
                "session_id": "s-1",
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": "ls" }
            }),
            &env,
        )
        .is_err()
    );

    // Per-harness output envelopes for `off` (`Nothing`), `warn`, and `block`.
    let warn = HookOutput::PreToolWarn(
        "brot pre-tool guard (warn): raw delete targets tracked object obj_1 (file /w/a). Use 'brot object clean obj_1' instead."
            .to_owned(),
    );
    let block = HookOutput::PreToolBlock(
        "brot pre-tool guard (blocked): raw delete targets tracked object obj_1 (file /w/a). Use 'brot object clean obj_1' instead."
            .to_owned(),
    );
    let mut rendered = BTreeMap::new();
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Antigravity,
        Harness::Borg1,
        Harness::Pi,
        Harness::DeepSeekHarness,
    ] {
        // Off / nothing.
        if h == Harness::Antigravity {
            assert_eq!(
                render(h, "pre-tool", &HookOutput::Nothing).as_deref(),
                Some("{}")
            );
            assert_eq!(render(h, "post-tool-use", &block).as_deref(), Some("{}"));
        } else {
            assert_eq!(render(h, "pre-tool", &HookOutput::Nothing), None);
            assert_eq!(render(h, "post-tool-use", &warn), None);
            assert_eq!(render(h, "post-tool-use", &block), None);
        }
        let warn_v: Value = serde_json::from_str(&render(h, "pre-tool", &warn).unwrap()).unwrap();
        let block_v: Value = serde_json::from_str(&render(h, "pre-tool", &block).unwrap()).unwrap();
        rendered.insert(
            h.as_str().to_owned(),
            json!({ "warn": warn_v, "block": block_v }),
        );
    }
    assert_eq!(render(Harness::Other, "pre-tool", &block), None);
    insta::assert_json_snapshot!("stdout_pre_tool_guard", rendered);
}
