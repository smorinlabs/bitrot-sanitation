//! End-to-end integration tests for `L6-HOOK-V2-GEN` (`#6`, `#9` Rust side)
//! and Carry-Forward `CF-5` against the real compiled `brot` binary, real
//! SQLite (`Migration 16` `sessions.instance_id` + `sessions_instance_cwd`),
//! and real filesystem:
//! - Versioned `"v": 2` structured stdin JSON hook envelope (`v`, `session`,
//!   `instance_id`, `call_id`, `cwd`, `pid`, `event`, `evidence`, `harness_fields`)
//!   with `v1` fallback and deterministic `v2` `delivery_key` fingerprint (`H1`)
//! - SQLite-backed multi-instance deduplication, `same-instance-clear` lineage
//!   tracking (`sessions_instance_cwd` index verified via `EXPLAIN QUERY PLAN`),
//!   and instance/directory shutdown (`location-shutdown`)
//! - CF-5: accurate `SubagentStart` child attribution & narrow `StoreRead`
//!   start-hook verification across OpenCode, Borg One, DeepSeek Harness, and
//!   nested-subagent parent isolation
//! - Single-source one-way asset generator (`brot skill generate`) emitting
//!   canonical `SKILL.md` stub, `compat.toml`, hook JSON/TOML, and adapter
//!   templates with `--out` / `--check` drift detection and symlink refusal
//! - Deterministic capability negotiation (`guide-v1`, `hook-v1`, `hook-v2`)
//!   via `brot --version -o json` and `brot skill compat`
#![allow(clippy::unwrap_used, reason = "integration test assertions")]

use std::fs;
use std::path::Path;

use bitrot_sanitation_core::fakes::{
    FakeFs, FakeGit, FakeHarnessRecords, FakeLiveness, FakeProcesses, FakeRefresh, FixedClock,
};
use bitrot_sanitation_core::hook::HookEnv;
use bitrot_sanitation_core::hook::dispatch::{HookRequest, handle};
use bitrot_sanitation_core::model::{Harness, HookOutcome, Liveness, StartSource};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::hook::{HookHandler, HookPorts};
use bitrot_sanitation_core::service::{HostFacts, Services};
use bitrot_sanitation_core::skill::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, OPENCODE_BROT_JS_PLUGIN,
    THIN_STUB_PLUGIN_MD,
};
use bitrot_sanitation_core::store::{InMemoryStore, Store, read};
use bitrot_sanitation_core::types::builtin_registry;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support::TempDirGuard;
use crate::support::brot::Sandbox;

fn outside_temp_dir(label: &str) -> TempDirGuard {
    let base = fs::canonicalize(std::env::temp_dir()).unwrap();
    let excluded = base.starts_with("/private/tmp/claude-") || base.starts_with("/tmp/claude-");
    let base = if excluded {
        std::path::PathBuf::from("/private/tmp")
    } else {
        base
    };
    let dir = base.join(format!(
        "brot-{label}-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    fs::create_dir_all(&dir).unwrap();
    TempDirGuard::new(fs::canonicalize(&dir).unwrap())
}

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(bytes)))
}

fn send_hook(sb: &Sandbox, harness: &str, event: &str, payload: &Value) -> String {
    let out = sb
        .cmd(&["hook", harness, event])
        .write_stdin(payload.to_string())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    String::from_utf8(out).unwrap()
}

#[test]
fn l6_e2e_v2_envelope_multi_instance_lineage_shutdown_and_delivery_key() {
    let sb = Sandbox::new("l6-hook-v2");
    sb.cmd(&["db", "init"]).assert().success();
    let repo_a = sb.dir.join("repo-a");
    let repo_b = sb.dir.join("repo-b");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();
    let repo_a_str = repo_a.to_str().unwrap();
    let repo_b_str = repo_b.to_str().unwrap();

    // 1. Instance A starts root session `oc-1` in repo-a via `"v": 2`.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-1",
            "instance_id": "inst-A",
            "cwd": repo_a_str,
            "pid": 12345,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": { "plugin": "opencode-v2" }
        }),
    );

    // Register a scratch file OUTSIDE any git work tree (FR-OBJ-9a) under `oc-1`
    // via `"v": 2` `tool-after` with `call_id`.
    let outside = outside_temp_dir("l6-file-write");
    let outside_str = outside.to_str().unwrap();
    let file_a = outside.join("created-a.txt");
    fs::write(&file_a, "hello").unwrap();
    let file_a_str = file_a.to_str().unwrap();
    send_hook(
        &sb,
        "opencode",
        "tool-after",
        &json!({
            "v": 2,
            "session": "oc-1",
            "instance_id": "inst-A",
            "call_id": "call-file-1",
            "cwd": repo_a_str,
            "pid": 12345,
            "event": "tool-after",
            "evidence": {
                "kind": "file-write",
                "path": file_a_str,
                "change": "created",
                "digest": "v1"
            },
            "harness_fields": { "tool": "write", "attempt": 1 }
        }),
    );

    // Retry with reordered JSON keys and different pid -> deduplicated (exact same v2 delivery_key).
    send_hook(
        &sb,
        "opencode",
        "tool-after",
        &json!({
            "harness_fields": { "attempt": 1, "tool": "write" },
            "evidence": {
                "digest": "v1",
                "change": "created",
                "path": file_a_str,
                "kind": "file-write"
            },
            "event": "tool-after",
            "pid": 99999,
            "cwd": repo_a_str,
            "call_id": "call-file-1",
            "instance_id": "inst-A",
            "session": "oc-1",
            "v": 2
        }),
    );

    // Reused call_id with changed `harness_fields` executes (distinct v2 fingerprint).
    let file_b = outside.join("created-b.txt");
    fs::write(&file_b, "world").unwrap();
    let file_b_str = file_b.to_str().unwrap();
    send_hook(
        &sb,
        "opencode",
        "tool-after",
        &json!({
            "v": 2,
            "session": "oc-1",
            "instance_id": "inst-A",
            "call_id": "call-file-1",
            "cwd": repo_a_str,
            "event": "tool-after",
            "evidence": {
                "kind": "file-write",
                "path": file_b_str,
                "change": "created",
                "digest": "v2"
            },
            "harness_fields": { "tool": "write", "attempt": 2 }
        }),
    );

    // 2. Instance B replays `session-created` for already-live `oc-1` -> ignored, preserves inst-A.
    let dup_out = send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-1",
            "instance_id": "inst-B",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );
    assert!(
        dup_out.is_empty(),
        "duplicate instance start must emit nothing"
    );

    // 3. Instance B starts its own root `oc-b1` in the same repo-a -> isolated from inst-A.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-b1",
            "instance_id": "inst-B",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // 4. Instance A starts a root in repo-b (`oc-other-dir`) -> different cwd, no clear link.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-other-dir",
            "instance_id": "inst-A",
            "cwd": repo_b_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // 5. Instance A receives `/clear` root `oc-2` in repo-a (no `cleared_from` in payload!)
    //    -> SQLite infers `oc-2 continues oc-1` (`inferred` / `same-instance-clear`),
    //    ends `oc-1` with reason `clear`, upgrades `oc-2` start_source = `clear`.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-2",
            "instance_id": "inst-A",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // 6. Chained `/clear` (`oc-3`) in inst-A / repo-a links cleanly to `oc-2` (because `oc-1` ended!).
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-3",
            "instance_id": "inst-A",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // 7. Synthetic start (`evidence.synthetic = true`) in inst-B / repo-a does NOT clear `oc-b1`.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-b2",
            "instance_id": "inst-B",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup", "synthetic": true },
            "harness_fields": {}
        }),
    );

    // Now inst-B has TWO active roots (`oc-b1`, `oc-b2`) in repo-a:
    // a third non-synthetic start (`oc-b3`) must stay ambiguous and link NOTHING.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-b3",
            "instance_id": "inst-B",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // Verify DB state directly + verify `sessions_instance_cwd` query plan + H1 delivery_key.
    let conn = Connection::open(&sb.db).unwrap();

    // EXPLAIN QUERY PLAN verifies `sessions_instance_cwd` index is used.
    let plan: Vec<String> = conn
        .prepare(
            "EXPLAIN QUERY PLAN SELECT id FROM sessions \
             WHERE harness = 'opencode' AND instance_id = 'inst-A' \
               AND start_cwd = ?1 AND liveness = 'active' ORDER BY id",
        )
        .unwrap()
        .query_map([repo_a_str], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        plan.iter().any(|p| p.contains("sessions_instance_cwd")),
        "expected sessions_instance_cwd index in query plan: {plan:?}"
    );

    let session_info = |hid: &str| -> (Option<String>, String, Option<String>, Option<String>) {
        conn.query_row(
            "SELECT instance_id, liveness, start_source, end_reason \
             FROM sessions WHERE harness = 'opencode' AND harness_session_id = ?1",
            [hid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    };

    assert_eq!(
        session_info("oc-1"),
        (
            Some("inst-A".to_owned()),
            "ended".to_owned(),
            Some("startup".to_owned()),
            Some("clear".to_owned())
        )
    );
    assert_eq!(
        session_info("oc-2"),
        (
            Some("inst-A".to_owned()),
            "ended".to_owned(),
            Some("clear".to_owned()),
            Some("clear".to_owned())
        )
    );
    assert_eq!(
        session_info("oc-3"),
        (
            Some("inst-A".to_owned()),
            "active".to_owned(),
            Some("clear".to_owned()),
            None
        )
    );
    assert_eq!(
        session_info("oc-other-dir").1,
        "active",
        "different cwd session stays active"
    );
    assert_eq!(
        session_info("oc-b1").1,
        "active",
        "other instance session stays active"
    );
    assert_eq!(session_info("oc-b2").1, "active");
    assert_eq!(session_info("oc-b3").1, "active");

    // Verify `continues` links: ONLY `oc-2 -> oc-1` and `oc-3 -> oc-2`, both `inferred` / `same-instance-clear`.
    let links: Vec<(String, String, String, String, String)> = conn
        .prepare(
            "SELECT s1.harness_session_id, l.kind, s2.harness_session_id, l.link_source, l.rule \
             FROM session_links l \
             JOIN sessions s1 ON s1.id = l.src \
             JOIN sessions s2 ON s2.id = l.dst \
             ORDER BY l.src, l.dst",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        links,
        vec![
            (
                "oc-2".to_owned(),
                "continues".to_owned(),
                "oc-1".to_owned(),
                "inferred".to_owned(),
                "same-instance-clear".to_owned(),
            ),
            (
                "oc-3".to_owned(),
                "continues".to_owned(),
                "oc-2".to_owned(),
                "inferred".to_owned(),
                "same-instance-clear".to_owned(),
            ),
        ]
    );

    // Verify delivery_key dedup: 2 objects created (retry deduplicated), H1 zero raw paths.
    let obj_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(obj_count, 2);
    let keys: Vec<String> = conn
        .prepare("SELECT delivery_key FROM hook_events WHERE delivery_key IS NOT NULL ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
    for k in &keys {
        assert!(!k.contains("created-a.txt"), "H1 violation: {k}");
        assert!(!k.contains("created-b.txt"), "H1 violation: {k}");
        assert!(!k.contains(outside_str), "H1 violation: {k}");
        assert!(!k.contains(repo_a_str), "H1 violation: {k}");
    }

    // 8. Directory-scoped shutdown on inst-B / repo-a ends oc-b1/oc-b2/oc-b3, leaves inst-A active.
    send_hook(
        &sb,
        "opencode",
        "location-shutdown",
        &json!({
            "v": 2,
            "instance_id": "inst-B",
            "cwd": repo_a_str,
            "event": "location-shutdown",
            "evidence": { "scope": "directory", "reason": "shutdown" },
            "harness_fields": {}
        }),
    );
    assert_eq!(session_info("oc-b1").1, "ended");
    assert_eq!(session_info("oc-b2").1, "ended");
    assert_eq!(session_info("oc-b3").1, "ended");
    assert_eq!(session_info("oc-3").1, "active");
    assert_eq!(session_info("oc-other-dir").1, "active");

    // 9. Instance-wide shutdown on inst-A ends BOTH repo-a (`oc-3`) and repo-b (`oc-other-dir`).
    send_hook(
        &sb,
        "opencode",
        "location-shutdown",
        &json!({
            "v": 2,
            "instance_id": "inst-A",
            "event": "location-shutdown",
            "evidence": { "scope": "instance", "reason": "shutdown" },
            "harness_fields": {}
        }),
    );
    assert_eq!(session_info("oc-3").1, "ended");
    assert_eq!(session_info("oc-other-dir").1, "ended");

    // 10. Unsupported envelope version (`v: 99`) exits 0 fail-open and records an error without leaking payload text.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 99,
            "session": "secret-session-name",
            "event": "session-created"
        }),
    );
    let last_outcome: String = conn
        .query_row(
            "SELECT outcome FROM hook_events ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(last_outcome, "error");
    let hook_log = fs::read_to_string(sb.dir.join("state/brot/hook.log"))
        .expect("BROT201 hook error must write state/brot/hook.log");
    assert!(
        hook_log.contains("BROT201"),
        "expected BROT201 entry in hook.log: {hook_log}"
    );
    assert!(
        !hook_log.contains("secret-session-name"),
        "H1 violation in hook.log: {hook_log}"
    );

    // 11. `v: 1` explicit fallback works cleanly on Claude Code.
    send_hook(
        &sb,
        "claude-code",
        "session-start",
        &json!({
            "v": 1,
            "session_id": "cc-v1-fallback",
            "source": "startup",
            "cwd": repo_a_str
        }),
    );
    let cc_start: Option<String> = conn
        .query_row(
            "SELECT start_source FROM sessions WHERE harness = 'claude-code' AND harness_session_id = 'cc-v1-fallback'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cc_start.as_deref(), Some("startup"));
}

#[test]
fn l6_r1_reopened_predecessor_stays_ambiguous_and_incomplete_shutdown_never_widens() {
    let sb = Sandbox::new("l6-r1-regressions");
    sb.cmd(&["db", "init"]).assert().success();
    let repo_a = sb.dir.join("repo-a");
    let repo_b = sb.dir.join("repo-b");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();
    let repo_a_str = repo_a.to_str().unwrap();
    let repo_b_str = repo_b.to_str().unwrap();

    // Finding 1 regression: reopened predecessor alongside successor MUST remain ambiguous.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "r1-oc-1",
            "instance_id": "inst-R1",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );
    // `/new` creates r1-oc-2 -> links r1-oc-2 continues r1-oc-1 and ends r1-oc-1.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "r1-oc-2",
            "instance_id": "inst-R1",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );
    // User switches back to r1-oc-1; a tool event reopens it so BOTH r1-oc-1 and r1-oc-2 are active.
    send_hook(
        &sb,
        "opencode",
        "tool-after",
        &json!({
            "v": 2,
            "session": "r1-oc-1",
            "instance_id": "inst-R1",
            "call_id": "call-reopen",
            "cwd": repo_a_str,
            "event": "tool-after",
            "evidence": { "kind": "shell", "command": "ls", "exit_code": 0 },
            "harness_fields": {}
        }),
    );
    // `/new` creates r1-oc-3 -> MUST stay ambiguous (no continues link, r1-oc-2 stays active!).
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "r1-oc-3",
            "instance_id": "inst-R1",
            "cwd": repo_a_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // Also start a session in repo-b under the same instance to verify shutdown never widens.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "r1-oc-b",
            "instance_id": "inst-R1",
            "cwd": repo_b_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );

    // Finding 2 regression: missing `session` on `session-deleted`, missing `scope` on
    // `session-end` / `location-shutdown`, and relative `cwd` on directory shutdown MUST
    // fail closed (BROT201 -> outcome='error') and leave ALL active sessions untouched.
    for (harness, ev, payload) in [
        (
            "opencode",
            "session-deleted",
            json!({
                "v": 2,
                "instance_id": "inst-R1",
                "event": "session-deleted",
                "evidence": { "scope": "instance" }
            }),
        ),
        (
            "pi",
            "session-end",
            json!({
                "v": 2,
                "instance_id": "inst-R1",
                "event": "session-end",
                "evidence": {}
            }),
        ),
        (
            "opencode",
            "location-shutdown",
            json!({
                "v": 2,
                "instance_id": "inst-R1",
                "cwd": "relative/path",
                "event": "location-shutdown",
                "evidence": { "scope": "directory" }
            }),
        ),
        (
            "opencode",
            "location-shutdown",
            json!({
                "v": 2,
                "instance_id": "inst-R1",
                "cwd": repo_a_str,
                "event": "location-shutdown",
                "evidence": {}
            }),
        ),
    ] {
        send_hook(&sb, harness, ev, &payload);
    }

    let conn = Connection::open(&sb.db).unwrap();
    let liveness = |hid: &str| -> String {
        conn.query_row(
            "SELECT liveness FROM sessions WHERE harness = 'opencode' AND harness_session_id = ?1",
            [hid],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(liveness("r1-oc-1"), "active");
    assert_eq!(liveness("r1-oc-2"), "active", "r1-oc-2 must NOT be ended");
    assert_eq!(liveness("r1-oc-3"), "active");
    assert_eq!(
        liveness("r1-oc-b"),
        "active",
        "repo-b must NOT be widened into shutdown"
    );

    // Only the initial r1-oc-2 -> r1-oc-1 link may exist; r1-oc-3 must NOT link to r1-oc-2.
    let links: Vec<(String, String)> = conn
        .prepare(
            "SELECT s1.harness_session_id, s2.harness_session_id \
             FROM session_links l \
             JOIN sessions s1 ON s1.id = l.src \
             JOIN sessions s2 ON s2.id = l.dst \
             WHERE l.kind = 'continues' ORDER BY l.src",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(links, vec![("r1-oc-2".to_owned(), "r1-oc-1".to_owned())]);

    // All 4 malformed shutdown payloads must have recorded outcome='error'.
    let err_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM hook_events WHERE outcome = 'error'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(err_count, 4);

    // R2 Finding 1 regression: a second live OpenCode plugin instance (`inst-R1-sibling`)
    // forwarding broadcast stream events (`execution-ended`, `post-compact`) for `r1-oc-b`
    // MUST NOT steal `instance_id` from `inst-R1`, and its subsequent instance shutdown
    // MUST leave `r1-oc-b` active and still owned by `inst-R1`.
    send_hook(
        &sb,
        "opencode",
        "execution-ended",
        &json!({
            "v": 2,
            "session": "r1-oc-b",
            "instance_id": "inst-R1-sibling",
            "cwd": repo_b_str,
            "event": "execution-ended",
            "evidence": { "reason": "idle" },
            "harness_fields": {}
        }),
    );
    send_hook(
        &sb,
        "opencode",
        "post-compact",
        &json!({
            "v": 2,
            "session": "r1-oc-b",
            "instance_id": "inst-R1-sibling",
            "cwd": repo_b_str,
            "event": "post-compact",
            "evidence": {},
            "harness_fields": {}
        }),
    );
    send_hook(
        &sb,
        "opencode",
        "location-shutdown",
        &json!({
            "v": 2,
            "instance_id": "inst-R1-sibling",
            "event": "location-shutdown",
            "evidence": { "scope": "instance", "reason": "shutdown" }
        }),
    );
    assert_eq!(
        liveness("r1-oc-b"),
        "active",
        "sibling stream events must NOT steal or end r1-oc-b"
    );
    let preserved_inst: Option<String> = conn
        .query_row(
            "SELECT instance_id FROM sessions WHERE harness = 'opencode' AND harness_session_id = 'r1-oc-b'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(preserved_inst.as_deref(), Some("inst-R1"));

    // Finding 3 regression (OpenCode no-PID restart): after server crash/restart with a new
    // instance_id, a tool execution event transfers `instance_id` so subsequent shutdown succeeds.
    send_hook(
        &sb,
        "opencode",
        "tool-after",
        &json!({
            "v": 2,
            "session": "r1-oc-b",
            "instance_id": "inst-R1-restarted",
            "call_id": "call-after-restart",
            "cwd": repo_b_str,
            "event": "tool-after",
            "evidence": { "kind": "shell", "command": "ls", "exit_code": 0 },
            "harness_fields": {}
        }),
    );
    let transferred_inst: Option<String> = conn
        .query_row(
            "SELECT instance_id FROM sessions WHERE harness = 'opencode' AND harness_session_id = 'r1-oc-b'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(transferred_inst.as_deref(), Some("inst-R1-restarted"));

    // Explicit instance shutdown from the restarted instance now cleanly ends `r1-oc-b`
    // while leaving `inst-R1` sessions untouched.
    send_hook(
        &sb,
        "opencode",
        "location-shutdown",
        &json!({
            "v": 2,
            "instance_id": "inst-R1-restarted",
            "event": "location-shutdown",
            "evidence": { "scope": "instance", "reason": "shutdown" }
        }),
    );
    assert_eq!(liveness("r1-oc-b"), "ended");
    assert_eq!(liveness("r1-oc-2"), "active");

    // CodeRabbit PR #109 Major regression: replaying an ended session's original `startup`
    // MUST NOT infer a reverse `same-instance-clear` continuation or end its live successor.
    let repo_c = sb.dir.join("repo-c");
    fs::create_dir_all(&repo_c).unwrap();
    let repo_c_str = repo_c.to_str().unwrap();
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "rep-a",
            "instance_id": "inst-replay",
            "cwd": repo_c_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "rep-b",
            "instance_id": "inst-replay",
            "cwd": repo_c_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );
    assert_eq!(liveness("rep-a"), "ended");
    assert_eq!(liveness("rep-b"), "active");
    // Replay rep-a's original startup while rep-b is the sole active peer in repo-c.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "rep-a",
            "instance_id": "inst-replay",
            "cwd": repo_c_str,
            "event": "session-created",
            "evidence": { "source": "startup" },
            "harness_fields": {}
        }),
    );
    assert_eq!(
        liveness("rep-b"),
        "active",
        "replayed startup of ended predecessor must NOT end live successor"
    );
    let replay_links: Vec<(String, String)> = conn
        .prepare(
            "SELECT s1.harness_session_id, s2.harness_session_id \
             FROM session_links l \
             JOIN sessions s1 ON s1.id = l.src \
             JOIN sessions s2 ON s2.id = l.dst \
             WHERE l.kind = 'continues' AND (s1.harness_session_id LIKE 'rep-%' OR s2.harness_session_id LIKE 'rep-%') \
             ORDER BY l.src, l.dst",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        replay_links,
        vec![("rep-b".to_owned(), "rep-a".to_owned())],
        "must NOT record reverse rep-a -> rep-b continuation"
    );
}

#[test]
fn l6_r1_pi_crash_restart_takes_over_dead_or_reused_pid_while_live_owner_still_dedups() {
    let store = InMemoryStore::new();
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let types = builtin_registry();
    let records = FakeHarnessRecords::new();
    let cfg = bitrot_sanitation_core::config::Config::default();
    let rec_cfg = cfg.recognize.clone();
    let recognize = |_: Option<&Path>| Ok(rec_cfg.clone());
    let guard_config = |_: Option<&Path>| Ok(cfg.clone());
    let clean_env = || None;
    let refresh = FakeRefresh::new();

    let run = |procs: &FakeProcesses, live: &FakeLiveness, event: &str, payload: &Value| {
        let handler = HookHandler {
            svc: Services {
                store: &store,
                types: &types,
                ports: Ports { fs: &fs, git: &git },
                clock: &clock,
                host: &host,
            },
            ports: HookPorts {
                processes: procs,
                liveness: live,
                records: &records,
            },
            event_name: event,
            home: Some(Path::new("/home/u")),
            git_env: false,
            recognize: &recognize,
            guard_config: &guard_config,
            clean_env: &clean_env,
            session_start_trigger: &|_| false,
            refresh: &refresh,
        };
        handle(
            Some(&store as &dyn Store),
            &handler,
            &HookRequest {
                harness: Harness::Pi,
                event,
                payload: payload.to_string().as_bytes(),
                env: &HookEnv::default(),
                plugin_version: None,
                received_at: "2026-12-23T00:00:00.000Z".to_owned(),
            },
        )
    };

    // 1. Original Pi process (PID 1001, inst-1) starts `pi-1`.
    let procs1 = FakeProcesses::new();
    procs1.parent(1001).process(1001, 1, "pi");
    let live1 = FakeLiveness::new();
    live1.process(1001, "T1");
    let r1 = run(
        &procs1,
        &live1,
        "session-start",
        &json!({
            "v": 2,
            "session": "pi-1",
            "instance_id": "inst-1",
            "cwd": "/work/repo",
            "pid": 1001,
            "event": "session-start",
            "evidence": { "source": "startup" }
        }),
    );
    assert_eq!(r1.outcome, HookOutcome::Ok);

    // 2. While PID 1001 is STILL LIVE, another instance sending `startup` is suppressed.
    let procs_dup = FakeProcesses::new();
    procs_dup
        .parent(1002)
        .process(1002, 1, "pi")
        .process(1001, 1, "pi");
    let live_dup = FakeLiveness::new();
    live_dup.process(1001, "T1");
    live_dup.process(1002, "T2");
    let r_dup = run(
        &procs_dup,
        &live_dup,
        "session-start",
        &json!({
            "v": 2,
            "session": "pi-1",
            "instance_id": "inst-dup",
            "cwd": "/work/repo",
            "pid": 1002,
            "event": "session-start",
            "evidence": { "source": "startup" }
        }),
    );
    assert_eq!(r_dup.outcome, HookOutcome::Ignored);
    let s_live = read(&store, |r| {
        r.session_by_harness(&Harness::Pi.slug(), "pi-1")
    })
    .unwrap()
    .unwrap();
    assert_eq!(s_live.instance_id.as_deref(), Some("inst-1"));
    assert_eq!(s_live.harness_pid, Some(1001));

    // 3. PID 1001 crashes (gone from process table). User runs `pi --continue` (PID 2002, inst-2).
    //    Takeover MUST succeed, updating `instance_id` and `harness_pid`.
    let procs2 = FakeProcesses::new();
    procs2.parent(2002).process(2002, 1, "pi");
    let live2 = FakeLiveness::new();
    live2.process(2002, "T3");
    let r2 = run(
        &procs2,
        &live2,
        "session-start",
        &json!({
            "v": 2,
            "session": "pi-1",
            "instance_id": "inst-2",
            "cwd": "/work/repo",
            "pid": 2002,
            "event": "session-start",
            "evidence": { "source": "startup" }
        }),
    );
    assert_eq!(r2.outcome, HookOutcome::Ok);
    let s_dead = read(&store, |r| {
        r.session_by_harness(&Harness::Pi.slug(), "pi-1")
    })
    .unwrap()
    .unwrap();
    assert_eq!(s_dead.instance_id.as_deref(), Some("inst-2"));
    assert_eq!(s_dead.harness_pid, Some(2002));
    assert_eq!(s_dead.harness_pid_started.as_deref(), Some("T3"));

    // 4. PID 2002 dies and OS reuses PID 2002 with a DIFFERENT start time (`T4`).
    //    `pi --continue` (PID 3003, inst-3) MUST also detect reuse and take over.
    let procs3 = FakeProcesses::new();
    procs3.parent(3003).process(3003, 1, "pi");
    let live3 = FakeLiveness::new();
    live3.process(2002, "T4-reused");
    live3.process(3003, "T5");
    let r3 = run(
        &procs3,
        &live3,
        "session-start",
        &json!({
            "v": 2,
            "session": "pi-1",
            "instance_id": "inst-3",
            "cwd": "/work/repo",
            "pid": 3003,
            "event": "session-start",
            "evidence": { "source": "startup" }
        }),
    );
    assert_eq!(r3.outcome, HookOutcome::Ok);
    let s_reused = read(&store, |r| {
        r.session_by_harness(&Harness::Pi.slug(), "pi-1")
    })
    .unwrap()
    .unwrap();
    assert_eq!(s_reused.instance_id.as_deref(), Some("inst-3"));
    assert_eq!(s_reused.harness_pid, Some(3003));
    assert_eq!(s_reused.harness_pid_started.as_deref(), Some("T5"));

    // Explicit instance shutdown from `inst-3` cleanly ends `pi-1`.
    let r_end = run(
        &procs3,
        &live3,
        "session-end",
        &json!({
            "v": 2,
            "instance_id": "inst-3",
            "event": "session-end",
            "evidence": { "scope": "instance", "reason": "shutdown" }
        }),
    );
    assert_eq!(r_end.outcome, HookOutcome::Ok);
    let s_ended = read(&store, |r| {
        r.session_by_harness(&Harness::Pi.slug(), "pi-1")
    })
    .unwrap()
    .unwrap();
    assert_eq!(s_ended.liveness, Liveness::Ended);
}

#[test]
fn l6_v2_pid_fallback_validates_harness_binary_without_polluting_shared_servers() {
    let store = InMemoryStore::new();
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let types = builtin_registry();
    let procs = FakeProcesses::new();
    // Parent walk sees unrelated wrapper (e.g. `env`), while v2 `pid` points to real `claude` binary.
    procs
        .parent(500)
        .process(500, 400, "env")
        .process(400, 1, "init")
        .process(777, 1, "claude")
        .process(888, 1, "opencode");
    let live = FakeLiveness::new();
    live.process(777, "Mon Dec 23 00:00:00 2026");
    live.process(888, "Mon Dec 23 00:00:00 2026");
    let records = FakeHarnessRecords::new();
    let cfg = bitrot_sanitation_core::config::Config::default();
    let rec_cfg = cfg.recognize.clone();
    let recognize = |_: Option<&Path>| Ok(rec_cfg.clone());
    let guard_config = |_: Option<&Path>| Ok(cfg.clone());
    let clean_env = || None;
    let refresh = FakeRefresh::new();

    let run_v2 = |harness: Harness, event: &str, payload: &Value| {
        let handler = HookHandler {
            svc: Services {
                store: &store,
                types: &types,
                ports: Ports { fs: &fs, git: &git },
                clock: &clock,
                host: &host,
            },
            ports: HookPorts {
                processes: &procs,
                liveness: &live,
                records: &records,
            },
            event_name: event,
            home: Some(Path::new("/home/u")),
            git_env: false,
            recognize: &recognize,
            guard_config: &guard_config,
            clean_env: &clean_env,
            session_start_trigger: &|_| false,
            refresh: &refresh,
        };
        handle(
            Some(&store as &dyn Store),
            &handler,
            &HookRequest {
                harness,
                event,
                payload: payload.to_string().as_bytes(),
                env: &HookEnv::default(),
                plugin_version: None,
                received_at: "2026-12-23T00:00:00.000Z".to_owned(),
            },
        )
    };

    // Claude Code accepts validated binary PID from v2 envelope.
    let cc_rep = run_v2(
        Harness::ClaudeCode,
        "session-start",
        &json!({
            "v": 2,
            "session": "cc-pid-1",
            "pid": 777,
            "event": "session-start",
            "evidence": { "source": "startup" }
        }),
    );
    assert_eq!(cc_rep.outcome, HookOutcome::Ok);
    let cc_row = read(&store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "cc-pid-1")
    })
    .unwrap()
    .unwrap();
    assert_eq!(cc_row.harness_pid, Some(777));
    assert_eq!(cc_row.liveness, Liveness::Active);
    assert_eq!(cc_row.start_source, Some(StartSource::Startup));

    // OpenCode is a shared server harness: PID from v2 envelope MUST stay NULL.
    let oc_rep = run_v2(
        Harness::OpenCode,
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-pid-1",
            "instance_id": "inst-1",
            "pid": 888,
            "event": "session-created",
            "evidence": { "source": "startup" }
        }),
    );
    assert_eq!(oc_rep.outcome, HookOutcome::Ok);
    let oc_row = read(&store, |r| {
        r.session_by_harness(&Harness::OpenCode.slug(), "oc-pid-1")
    })
    .unwrap()
    .unwrap();
    assert_eq!(oc_row.harness_pid, None);
    assert_eq!(oc_row.instance_id.as_deref(), Some("inst-1"));
}

#[test]
fn l6_cf5_e2e_subagent_start_verifies_child_without_misattributing_nested_parent() {
    let sb = Sandbox::new("l6-cf5-subagent");
    sb.cmd(&["db", "init"]).assert().success();
    let cwd_str = sb.dir.to_str().unwrap();

    // Helper: invoke `brot session current -o json` with a given harness session env var.
    let current_verified = |env_var: &str, sid: &str| -> (bool, Option<String>) {
        let out = sb
            .cmd(&["session", "current", "-o", "json"])
            .env(env_var, sid)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let doc = parse_json(&out);
        (
            doc["session"]["start_hook_verified"].as_bool().unwrap(),
            doc["session"]["start_source"].as_str().map(str::to_owned),
        )
    };

    // 1. OpenCode: create mid-level subagent ONLY via a non-start hook (simulated nested
    //    subagent whose own start hook was missed), then have it spawn a grandchild via
    //    `session-created` with `parentID`.
    //    - First create `oc-mid` as a child via `tool-after`? In OpenCode `tool-after` has no parent,
    //      so seed `oc-mid` directly via a Claude-style non-start subagent or Borg1 `post-tool-use`!
    //    Let's test ALL THREE harnesses named in CF-5 (OpenCode, Borg One, DeepSeek Harness):

    // 1a. OpenCode parented subagent (`session-created` with `parentID`).
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "type": "session.created",
            "data": { "sessionID": "oc-child-1", "parentID": "oc-root-1", "agent": "explore" },
            "directory": cwd_str
        }),
    );
    assert_eq!(
        current_verified("OPENCODE_SESSION_ID", "oc-child-1"),
        (true, Some("subagent".to_owned())),
        "OpenCode child created by session-created(parentID) must verify start hook"
    );
    assert_eq!(
        current_verified("OPENCODE_SESSION_ID", "oc-root-1"),
        (false, Some("unknown".to_owned())),
        "OpenCode parent that never ran its own start hook must NOT become verified"
    );

    // 1b. Borg One: nested subagent `b1-mid` first appears ONLY via non-start `post-tool-use`
    //     (so `b1-mid` has start_source = subagent and NO start hook -> unverified!),
    //     then `b1-mid` spawns `b1-grandchild` via `session-start` (`is_subagent: true`).
    send_hook(
        &sb,
        "borg1",
        "post-tool-use",
        &json!({
            "session_id": "b1-mid",
            "parent_session_id": "b1-root",
            "is_subagent": true,
            "cwd": cwd_str,
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "echo hi" },
            "tool_ok": true,
            "tool_stdout": "hi\n"
        }),
    );
    assert_eq!(
        current_verified("BORG1_SESSION_ID", "b1-mid"),
        (false, Some("subagent".to_owned())),
        "Borg1 subagent seen only via post-tool-use must NOT be start_hook_verified"
    );

    send_hook(
        &sb,
        "borg1",
        "session-start",
        &json!({
            "session_id": "b1-grandchild",
            "parent_session_id": "b1-mid",
            "is_subagent": true,
            "source": "startup",
            "cwd": cwd_str,
            "hook_event_name": "SessionStart"
        }),
    );
    assert_eq!(
        current_verified("BORG1_SESSION_ID", "b1-grandchild"),
        (true, Some("subagent".to_owned())),
        "Borg1 grandchild started via session-start(is_subagent) must verify start hook"
    );
    assert_eq!(
        current_verified("BORG1_SESSION_ID", "b1-mid"),
        (false, Some("subagent".to_owned())),
        "CF-5 regression: nested subagent parent MUST NOT become verified when spawning a grandchild!"
    );

    // 1c. DeepSeek Harness: `session-start` with `origin: "subagent"` AND `subagent-start`.
    send_hook(
        &sb,
        "deepseek-harness",
        "session-start",
        &json!({
            "sessionId": "dsh-child-1",
            "parentSession": "dsh-root-1",
            "origin": "subagent",
            "source": "startup",
            "cwd": cwd_str
        }),
    );
    assert_eq!(
        current_verified("DSH_SESSION_ID", "dsh-child-1"),
        (true, Some("subagent".to_owned())),
        "DeepSeek subagent started via session-start(origin=subagent) must verify start hook"
    );

    send_hook(
        &sb,
        "deepseek-harness",
        "subagent-start",
        &json!({
            "parentSessionId": "dsh-root-1",
            "id": "dsh-child-2",
            "provider": "subagent",
            "cwd": cwd_str
        }),
    );
    assert_eq!(
        current_verified("DSH_SESSION_ID", "dsh-child-2"),
        (true, Some("subagent".to_owned())),
        "DeepSeek subagent started via subagent-start must verify start hook"
    );
    assert_eq!(
        current_verified("DSH_SESSION_ID", "dsh-root-1"),
        (false, Some("unknown".to_owned())),
        "DeepSeek root that never ran session-start must remain unverified"
    );
}

#[test]
fn l6_e2e_single_source_asset_generator_and_deterministic_capability_negotiation() {
    let sb = Sandbox::new("l6-asset-gen");

    // 1. `--version -o json` advertises `guide-v1`, `hook-v1`, `hook-v2` without creating DB.
    let ver = parse_json(
        &sb.cmd(&["--version", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    let caps: Vec<&str> = ver["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(caps.contains(&"guide-v1"), "{caps:?}");
    assert!(caps.contains(&"hook-v1"), "{caps:?}");
    assert!(caps.contains(&"hook-v2"), "{caps:?}");

    // 2. `brot skill compat -o json` negotiates defaults deterministically (exit 0, zero DB).
    let compat_ok = parse_json(
        &sb.cmd(&["skill", "compat", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(compat_ok["v"], 1);
    assert_eq!(compat_ok["compatible"], true);
    assert_eq!(compat_ok["hook_envelope_version"], 2);
    assert_eq!(
        compat_ok["satisfied_required"],
        json!(["guide-v1", "hook-v1"])
    );
    assert_eq!(compat_ok["missing_required"], json!([]));
    assert_eq!(compat_ok["satisfied_optional"], json!(["hook-v2"]));
    assert!(!sb.db.exists(), "skill compat must never create brot.db");

    // 3. Missing required capability prints structured JSON report AND exits 5 (BROT501).
    let compat_fail_out = sb
        .cmd(&[
            "skill",
            "compat",
            "--require",
            "guide-v1",
            "--require",
            "future-cap-v99",
            "-o",
            "json",
        ])
        .assert()
        .code(5)
        .get_output()
        .clone();
    let compat_fail = parse_json(&compat_fail_out.stdout);
    assert_eq!(compat_fail["compatible"], false);
    assert_eq!(compat_fail["missing_required"], json!(["future-cap-v99"]));
    let err_doc = parse_json(&compat_fail_out.stderr);
    assert_eq!(err_doc["error"]["code"], "BROT501");

    // 4. `brot skill generate -o json` (read-only print mode) emits full canonical plugin bundle.
    let gen_print = parse_json(
        &sb.cmd(&["skill", "generate", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(gen_print["v"], 1);
    assert_eq!(gen_print["target"], "plugin");
    assert_eq!(gen_print["mode"], "print");
    assert_eq!(gen_print["in_sync"], true);
    assert_eq!(
        gen_print["required_capabilities"],
        json!(["guide-v1", "hook-v1"])
    );
    assert_eq!(gen_print["optional_capabilities"], json!(["hook-v2"]));
    let assets = gen_print["assets"].as_array().unwrap();
    assert_eq!(assets.len(), 9);

    // 5. Write one-way into temp bundle dir, validate emitted files, and verify `--check`.
    let out_dir = sb.dir.join("plugins/brot");
    let write1 = parse_json(
        &sb.cmd(&[
            "skill",
            "generate",
            "--out",
            out_dir.to_str().unwrap(),
            "-o",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout,
    );
    assert_eq!(write1["mode"], "write");
    assert_eq!(write1["in_sync"], true);
    assert!(
        write1["assets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["status"] == "created")
    );

    // Verify exact emitted contents and valid TOML/JSON parsing.
    assert_eq!(
        fs::read_to_string(out_dir.join("skills/brot/SKILL.md")).unwrap(),
        THIN_STUB_PLUGIN_MD
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("hooks/hooks.json")).unwrap(),
        CLAUDE_HOOKS_JSON
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("hooks/codex-hooks.json")).unwrap(),
        CODEX_HOOKS_JSON
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("hooks/antigravity-hooks.json")).unwrap(),
        ANTIGRAVITY_HOOKS_JSON
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("hooks.json")).unwrap(),
        ANTIGRAVITY_HOOKS_JSON
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("opencode/brot.js")).unwrap(),
        OPENCODE_BROT_JS_PLUGIN
    );

    let compat_toml_raw = fs::read_to_string(out_dir.join("compat.toml")).unwrap();
    let compat_toml: toml::Value = toml::from_str(&compat_toml_raw).expect("valid compat.toml");
    assert_eq!(compat_toml["schema_version"].as_integer(), Some(1));
    assert!(
        compat_toml.get("brot").is_none(),
        "compat.toml must remove legacy semver upper-cap key"
    );
    let borg_toml_raw = fs::read_to_string(out_dir.join("hooks/borg1-hooks.toml")).unwrap();
    let borg_toml: toml::Value = toml::from_str(&borg_toml_raw).expect("valid borg1-hooks.toml");
    assert!(borg_toml["hooks"]["SessionStart"].is_array());
    assert!(borg_toml["hooks"]["SessionEnd"].is_array());
    assert!(borg_toml["hooks"]["PreToolUse"].is_array());
    assert!(borg_toml["hooks"]["PostToolUse"].is_array());

    // `--check` exits 0 when in sync.
    let check_ok = parse_json(
        &sb.cmd(&[
            "skill",
            "generate",
            "--out",
            out_dir.to_str().unwrap(),
            "--check",
            "-o",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout,
    );
    assert_eq!(check_ok["in_sync"], true);

    // Drift one file -> `--check` exits 5 (BROT509) without modifying disk.
    let drifted_text = "drifted = true\n";
    fs::write(out_dir.join("compat.toml"), drifted_text).unwrap();
    let check_drift_out = sb
        .cmd(&[
            "skill",
            "generate",
            "--out",
            out_dir.to_str().unwrap(),
            "--check",
            "-o",
            "json",
        ])
        .assert()
        .code(5)
        .get_output()
        .clone();
    let check_drift = parse_json(&check_drift_out.stdout);
    assert_eq!(check_drift["in_sync"], false);
    assert_eq!(
        check_drift["assets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["path"] == "compat.toml")
            .unwrap()["status"],
        "drifted"
    );
    let drift_err = parse_json(&check_drift_out.stderr);
    assert_eq!(drift_err["error"]["code"], "BROT509");
    assert_eq!(
        fs::read_to_string(out_dir.join("compat.toml")).unwrap(),
        drifted_text,
        "--check must remain strictly read-only"
    );

    // Re-running generate repairs only the drifted file.
    let repair = parse_json(
        &sb.cmd(&[
            "skill",
            "generate",
            "--out",
            out_dir.to_str().unwrap(),
            "-o",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout,
    );
    assert_eq!(
        repair["assets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["path"] == "compat.toml")
            .unwrap()["status"],
        "updated"
    );

    // 6. `--target adapter-templates` emits canonical v2 thin-shim starter templates.
    let tpl_dir = sb.dir.join("adapter-templates");
    sb.cmd(&[
        "skill",
        "generate",
        "--target",
        "adapter-templates",
        "--out",
        tpl_dir.to_str().unwrap(),
    ])
    .assert()
    .success();
    assert!(tpl_dir.join("opencode/brot.v2.template.js").is_file());
    assert!(tpl_dir.join("pi/brot.v2.template.ts").is_file());
    assert!(
        tpl_dir
            .join("deepseek-harness/brot.v2.template.mjs")
            .is_file()
    );

    // 7. R7.5: `--help` on both new subcommands includes `Examples:`.
    for sub in ["compat", "generate"] {
        let help = String::from_utf8(
            sb.cmd(&["skill", sub, "--help"])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone(),
        )
        .unwrap();
        assert!(help.contains("Examples:"), "skill {sub} --help:\n{help}");
    }
    assert!(!sb.db.exists(), "skill generate must never create brot.db");
}

/// CF-6 & R1-ADVERSARIAL:
/// 1. Direct 2-cycle prevention: A seen first as Unknown (`tool-after`), B
///    starts and continues A (`same-instance-clear`), then a delayed first
///    `startup` arrives for A — must NOT create `A continues B` and must NOT
///    mark live successor B as Ended.
/// 2. Transitive 3-cycle prevention: C -> B -> A, then a delayed `clear`
///    arrives for A — must NOT create `A continues C` and must NOT end C.
/// 3. `v2` `SubagentStart` on Pi / ClaudeCode backfills `child.start_cwd`
///    (without copying parent transcript onto Claude Code child) and
///    `parent.instance_id` so directory-scoped / instance-scoped
///    `InstanceShutdown` terminates them cleanly.
#[test]
fn r1_cf6_continued_by_instance_prevents_cycles_and_subagent_shutdown_backfills_meta() {
    let sb = Sandbox::new("r1-cf6-cycles");
    sb.cmd(&["db", "init"]).assert().success();
    let cwd_str = sb.dir.to_str().unwrap();

    // 1. Direct 2-cycle scenario on OpenCode (A seen as Unknown -> B continues A -> late startup for A).
    send_hook(
        &sb,
        "opencode",
        "tool-after",
        &json!({
            "v": 2,
            "session": "oc-a",
            "instance_id": "inst-cf6",
            "call_id": "call-a1",
            "cwd": cwd_str,
            "event": "tool-after",
            "evidence": { "kind": "shell", "command": "echo hi", "exit_code": 0 }
        }),
    );
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-b",
            "instance_id": "inst-cf6",
            "cwd": cwd_str,
            "event": "session-created",
            "evidence": { "source": "startup" }
        }),
    );
    // Late delayed first startup for A (was Unknown, now Ended).
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-a",
            "instance_id": "inst-cf6",
            "cwd": cwd_str,
            "event": "session-created",
            "evidence": { "source": "startup" }
        }),
    );

    let conn = rusqlite::Connection::open(&sb.db).unwrap();
    let b_live: String = conn
        .query_row(
            "SELECT liveness FROM sessions WHERE harness = 'opencode' AND harness_session_id = 'oc-b'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        b_live, "active",
        "late startup for A must NOT end live successor B"
    );
    let reverse_links: i64 = conn
        .query_row(
            "SELECT count(*) FROM session_links l \
             JOIN sessions s1 ON s1.id = l.src \
             JOIN sessions s2 ON s2.id = l.dst \
             WHERE l.kind = 'continues' \
               AND s1.harness_session_id = 'oc-a' AND s2.harness_session_id = 'oc-b'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        reverse_links, 0,
        "must NOT create reverse A -> B continues link"
    );

    // 2. Transitive 3-cycle scenario: C continues B continues A, then late `clear` arrives for A.
    send_hook(
        &sb,
        "opencode",
        "session-created",
        &json!({
            "v": 2,
            "session": "oc-c",
            "instance_id": "inst-cf6",
            "cwd": cwd_str,
            "event": "session-created",
            "evidence": { "source": "clear", "cleared_from": "oc-b" }
        }),
    );
    // End B as cleared so only C is active in `inst-cf6`, then send delayed `clear` for A.
    send_hook(
        &sb,
        "opencode",
        "session-end",
        &json!({
            "v": 2,
            "session": "oc-b",
            "instance_id": "inst-cf6",
            "event": "session-end",
            "evidence": { "reason": "clear" }
        }),
    );
    send_hook(
        &sb,
        "opencode",
        "session-end",
        &json!({
            "v": 2,
            "session": "oc-a",
            "instance_id": "inst-cf6",
            "event": "session-end",
            "evidence": { "reason": "clear" }
        }),
    );
    send_hook(
        &sb,
        "opencode",
        "session-start",
        &json!({
            "v": 2,
            "session": "oc-a",
            "instance_id": "inst-cf6",
            "cwd": cwd_str,
            "event": "session-start",
            "evidence": { "source": "clear" }
        }),
    );
    let c_live: String = conn
        .query_row(
            "SELECT liveness FROM sessions WHERE harness = 'opencode' AND harness_session_id = 'oc-c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        c_live, "active",
        "delayed clear for A must NOT end transitive successor C"
    );
    let cycle_links: i64 = conn
        .query_row(
            "SELECT count(*) FROM session_links l \
             JOIN sessions s1 ON s1.id = l.src \
             JOIN sessions s2 ON s2.id = l.dst \
             WHERE l.kind = 'continues' \
               AND s1.harness_session_id = 'oc-a' AND s2.harness_session_id = 'oc-c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cycle_links, 0, "must NOT create transitive A -> C cycle");

    // 3. `v2` `SubagentStart` on Claude Code backfills `child.start_cwd` (WITHOUT
    //    copying parent transcript) + `parent.instance_id` so directory-scoped
    //    `InstanceShutdown` terminates child and instance-scoped terminates parent.
    send_hook(
        &sb,
        "claude-code",
        "subagent-start",
        &json!({
            "v": 2,
            "session": "cc-parent",
            "instance_id": "inst-cc-sub",
            "cwd": cwd_str,
            "transcript": "/tmp/parent-transcript.jsonl",
            "event": "subagent-start",
            "evidence": { "child": "cc-child" }
        }),
    );
    let (child_cwd, child_transcript, parent_inst): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = (
        conn.query_row(
            "SELECT start_cwd FROM sessions WHERE harness = 'claude-code' AND harness_session_id = 'cc-child'",
            [],
            |r| r.get(0),
        )
        .unwrap(),
        conn.query_row(
            "SELECT transcript_path FROM sessions WHERE harness = 'claude-code' AND harness_session_id = 'cc-child'",
            [],
            |r| r.get(0),
        )
        .unwrap(),
        conn.query_row(
            "SELECT instance_id FROM sessions WHERE harness = 'claude-code' AND harness_session_id = 'cc-parent'",
            [],
            |r| r.get(0),
        )
        .unwrap(),
    );
    assert_eq!(child_cwd.as_deref(), Some(cwd_str));
    assert_eq!(
        child_transcript, None,
        "Claude Code parent transcript must NOT be copied onto child"
    );
    assert_eq!(parent_inst.as_deref(), Some("inst-cc-sub"));

    // Directory-scoped shutdown ends `cc-child`.
    send_hook(
        &sb,
        "claude-code",
        "session-end",
        &json!({
            "v": 2,
            "instance_id": "inst-cc-sub",
            "cwd": cwd_str,
            "event": "session-end",
            "evidence": { "scope": "directory", "reason": "shutdown" }
        }),
    );
    let child_live: String = conn
        .query_row(
            "SELECT liveness FROM sessions WHERE harness = 'claude-code' AND harness_session_id = 'cc-child'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        child_live, "ended",
        "directory-scoped InstanceShutdown must end Claude Code subagent"
    );

    // Instance-scoped shutdown ends `cc-parent`.
    send_hook(
        &sb,
        "claude-code",
        "session-end",
        &json!({
            "v": 2,
            "instance_id": "inst-cc-sub",
            "event": "session-end",
            "evidence": { "scope": "instance", "reason": "shutdown" }
        }),
    );
    let parent_live: String = conn
        .query_row(
            "SELECT liveness FROM sessions WHERE harness = 'claude-code' AND harness_session_id = 'cc-parent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        parent_live, "ended",
        "instance-scoped InstanceShutdown must end parent"
    );
}
