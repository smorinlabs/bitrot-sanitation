//! End-to-end handoffs using P36's real SQLite/Git fixture and local forge stub.

use super::{GhRemoteFixture, RunOut, run_brot};
use crate::support;
use crate::support::repo::git;
use serde_json::{Value, json};
use std::path::PathBuf;

const OWNER: &str = "owner";
const WORKER: &str = "worker";
const BRANCH: &str = "feat/handoff";

struct Case {
    fx: GhRemoteFixture,
    state: support::TempDirGuard,
    wt: PathBuf,
    tip: String,
    merged: String,
    ids: Vec<String>,
}

impl Case {
    fn new(label: &str) -> Self {
        Self::with_file(label, ".gitignore", "*.db\nnested/\n")
    }

    fn with_file(label: &str, name: &str, content: &str) -> Self {
        let fx = GhRemoteFixture::new(label);
        let state = support::temp_dir("handoff-state");
        let wt = state.join("borrowed");
        let tip = fx.push_branch(BRANCH, name, content);
        fx.repo
            .git(&["worktree", "add", "-q", wt.to_str().unwrap(), BRANCH]);
        let merged = json!([{
            "number": 42, "state": "MERGED", "headRefOid": tip,
            "url": "https://github.com/o/r/pull/42",
            "mergedAt": "2026-12-19T12:00:00Z", "isCrossRepository": false,
            "headRepositoryOwner": {"login":"o"}
        }])
        .to_string();
        let mut case = Self {
            fx,
            state,
            wt,
            tip,
            merged,
            ids: Vec::new(),
        };
        let repo = case.fx.repo_s();
        for args in [
            vec![
                "object",
                "register",
                case.wt.to_str().unwrap(),
                "--type",
                "worktree",
            ],
            vec![
                "object", "register", BRANCH, "--type", "branch", "--repo", repo,
            ],
            vec![
                "object", "register", BRANCH, "--type", "branch", "--repo", repo, "--remote",
                "origin",
            ],
        ] {
            let obj = case.ok(OWNER, &args);
            case.ids
                .push(obj["object"]["id"].as_str().unwrap().to_owned());
        }
        case
    }

    fn run(&self, session: &str, args: &[&str], extra: &[(&str, &str)]) -> RunOut {
        let mut env = vec![
            ("CODEX_THREAD_ID", session),
            ("STUB_GH_PR_LIST", self.merged.as_str()),
        ];
        env.extend_from_slice(extra);
        let mut cmd = args.to_vec();
        cmd.push("--json");
        run_brot(
            &self.state.join("brot.db"),
            &self.state.join("cfg"),
            &self.fx.repo.path,
            &cmd,
            &env,
        )
    }

    fn ok(&self, session: &str, args: &[&str]) -> Value {
        let out = self.run(session, args, &[]);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stderr,
            out.stdout
        );
        out.json()
    }

    fn claim(&self, directed: bool) -> Value {
        let mut cmd = vec!["handoff", "claim"];
        cmd.extend(self.ids.iter().map(String::as_str));
        cmd.extend([
            "--reason",
            "Finished assigned change",
            "--evidence",
            "https://github.com/o/r/pull/42",
            "--head",
            &self.tip,
        ]);
        if directed {
            cmd.extend(["--on-behalf-of", "user"]);
        }
        self.ok(WORKER, &cmd)
    }

    fn trace(&self, session: &str) -> PathBuf {
        let path = self.state.join(format!("{session}.jsonl"));
        let db = super::Connection::open(self.state.join("brot.db")).unwrap();
        let set = db
            .execute(
                "UPDATE sessions SET transcript_path=?1 WHERE harness_session_id=?2",
                rusqlite::params![path.to_str().unwrap(), session],
            )
            .unwrap();
        assert_eq!(set, 1);
        path
    }

    fn fingerprint(&self, id: &str) -> String {
        let doc = self.ok(WORKER, &["object", "clean", id, "--dry-run"]);
        doc["clean"]["plan_fingerprint"]
            .as_str()
            .unwrap_or_else(|| panic!("{doc}"))
            .to_owned()
    }
}

#[test]
fn handoff_never_discards_edited_merge_preferences_after_preview() {
    let c = Case::with_file("handoff-prefs", "PROJECTS.md", "# Projects\n");
    let id = &c.ids[0];
    let name = ".claude/pr-merge-flow.local.md";
    std::fs::write(
        c.fx.repo.path.join(".git/info/exclude"),
        format!("/{name}\n"),
    )
    .unwrap();
    std::fs::create_dir(c.wt.join(".claude")).unwrap();
    let prefs = c.wt.join(name);
    let generated = "---\ndefer-target: PROJECTS.md\n---\n";
    std::fs::write(&prefs, generated).unwrap();
    c.claim(true);
    let fp = c.fingerprint(id);
    let edited = "---\ndefer-target: PROJECTS.md\ndelete-branch: true\n---\n";
    std::fs::write(&prefs, edited).unwrap();
    let denied = c.run(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fp],
        &[],
    );
    assert_ne!(denied.code, Some(0), "{}", denied.stdout);
    assert!(
        denied.stderr.contains("BROT509") || denied.stdout.contains("BROT509"),
        "{}{}",
        denied.stderr,
        denied.stdout
    );
    assert_eq!(std::fs::read_to_string(&prefs).unwrap(), edited);
    let review = c.run(WORKER, &["object", "clean", id, "--dry-run"], &[]);
    assert_eq!(review.code, Some(5));
    assert!(
        review.stderr.contains("BROT506") || review.stdout.contains("BROT506"),
        "{}{}",
        review.stderr,
        review.stdout
    );
    assert_eq!(std::fs::read_to_string(&prefs).unwrap(), edited);

    std::fs::write(&prefs, generated).unwrap();
    let fresh = c.fingerprint(id);
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fresh],
    );
    assert!(!c.wt.exists());
}

#[test]
fn worker_refreshes_only_the_named_owners_checked_dependency_before_retrying() {
    let c = Case::new("handoff-refresh");
    for id in &c.ids[..2] {
        c.ok(
            OWNER,
            &[
                "blocker",
                "add",
                id,
                "--condition",
                "pr-merged-or-closed",
                "--ref",
                "https://github.com/o/r/pull/42",
            ],
        );
    }
    let first = c.claim(true);
    for entry in &first["objects"].as_array().unwrap()[..2] {
        let receipt = &entry["receipts"][0];
        assert_eq!(receipt["op"], "complete", "{entry}");
        assert!(receipt["deferred"].as_str().unwrap().contains(&format!(
            "evaluate --object {}",
            entry["id"].as_str().unwrap()
        )));
    }
    let id = &c.ids[0];
    let mut command = vec!["blocker", "evaluate", "--object", id];
    for scope in ["--all", "--mine"] {
        command.push(scope);
        assert_eq!(c.run(WORKER, &command, &[]).code, Some(2));
        command.pop();
    }
    let evaluation = c.run(WORKER, &command, &[("STUB_GH_STATE", "MERGED")]);
    assert_eq!(
        evaluation.code,
        Some(0),
        "{}{}",
        evaluation.stdout,
        evaluation.stderr
    );
    let fresh = c.claim(true);
    assert_eq!(
        fresh["objects"][0]["receipts"][1]["op"], "claim",
        "{fresh}\n{}",
        evaluation.stdout
    );
    assert!(fresh["objects"][1].get("candidate").is_none());
    assert_eq!(fresh["objects"][1]["receipts"].as_array().unwrap().len(), 1);
    let _ = c.fingerprint(id);
}

#[test]
fn delegated_local_proof_does_not_suggest_validation_by_the_worker() {
    let c = Case::new("handoff-local");
    c.fx.repo.git(&["merge", "-q", "--ff-only", BRANCH]);
    c.fx.repo.git(&["push", "-q", "origin", "main"]);
    c.claim(true);
    let denied = c.run(
        WORKER,
        &["object", "clean", &c.ids[0], "--dry-run"],
        &[("STUB_GH_PR_LIST", "[]")],
    );
    assert_ne!(denied.code, Some(0));
    let text = format!("{}{}", denied.stdout, denied.stderr);
    assert!(text.contains("owner review"), "{text}");
    assert!(!text.contains("object validate"), "{text}");
    assert!(c.wt.exists());
}

#[test]
fn worker_without_hooks_cleans_only_the_three_approved_git_targets() {
    let c = Case::new("handoff-approved");
    // Merge commit and updated default branch: the first Git check sees
    // LocalAncestor. The second check must still find the exact PR head.
    c.fx.repo
        .git(&["merge", "--no-ff", "-m", "merge PR 42", BRANCH]);
    c.fx.repo.git(&["push", "-q", "origin", "main"]);
    let before = c.fx.repo.head();
    let wt = &c.ids[0];
    let denied = c.run(WORKER, &["object", "clean", wt, "--yes"], &[]);
    assert_eq!(denied.code, Some(4), "{}", denied.stderr);
    let report = c.claim(true);
    assert_eq!(report["ownership"], "balanced");
    for obj in report["objects"].as_array().unwrap() {
        assert_eq!(obj["owned"], false);
        assert_eq!(obj["owners"], json!(["ses_1"]));
        assert_eq!(obj["receipts"][0]["actor"], "ses_2");
        assert_eq!(obj["receipts"][0]["op"], "claim");
        assert_eq!(obj["candidate"], obj["recorded"]);
    }
    let owner_report = c.ok(OWNER, &["session", "report", "--offline"]);
    let pending = owner_report["status"]["items"].as_array().unwrap();
    assert_eq!(pending.len(), 3);
    for obj in report["objects"].as_array().unwrap() {
        let item = pending.iter().find(|item| item["id"] == obj["id"]).unwrap();
        assert_eq!(item["handoffs"][0]["id"], obj["recorded"]);
    }
    let no_plan = c.run(WORKER, &["object", "clean", wt, "--yes"], &[]);
    assert_eq!(no_plan.code, Some(2), "{}", no_plan.stderr);
    assert!(no_plan.stderr.contains("BROT205"));
    assert!(c.wt.exists());
    let unsafe_mode = c.run(
        WORKER,
        &["object", "clean", wt, "--dry-run", "--mode", "hard"],
        &[],
    );
    assert_ne!(unsafe_mode.code, Some(0));
    let ignored = c.wt.join("build.db");
    std::fs::write(&ignored, "preserve").unwrap();
    let stopped = c.run(WORKER, &["object", "clean", wt, "--dry-run"], &[]);
    assert_ne!(stopped.code, Some(0), "{}", stopped.stdout);
    assert!(stopped.stdout.contains("build.db") || stopped.stderr.contains("build.db"));
    assert_eq!(std::fs::read_to_string(&ignored).unwrap(), "preserve");
    std::fs::remove_file(&ignored).unwrap();
    let main = c.fx.repo.head();
    for (i, id) in c.ids.iter().enumerate() {
        let fp = c.fingerprint(id);
        let done = c.ok(
            WORKER,
            &["object", "clean", id, "--yes", "--expect-plan", &fp],
        );
        assert_eq!(done["clean"]["plan_fingerprint"], fp);
        let state = c.ok(OWNER, &["object", "view", id]);
        assert!(
            matches!(
                state["object"]["status"].as_str(),
                Some("cleaned" | "quarantined")
            ),
            "{state}"
        );
        assert!(!c.wt.exists());
        if i > 0 {
            assert!(
                !c.fx
                    .repo
                    .git(&["branch", "--list", BRANCH])
                    .contains(BRANCH)
            );
        }
    }
    // The originating session never wrote a handoff event. It can still
    // find every completed target without remembering the local IDs.
    let visible = c.ok(OWNER, &["handoff", "list"]);
    let rows = visible["objects"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{visible}");
    for id in &c.ids {
        let row = rows.iter().find(|v| v["id"] == *id).unwrap();
        assert_eq!(row["owned"], true);
        assert_eq!(row["can_delegate"], false, "{row}");
        assert!(row.get("candidate").is_none());
        assert_eq!(row["receipts"][0]["actor"], "ses_2");
        let stored = c.ok(OWNER, &["object", "view", id]);
        assert_eq!(row["status"], stored["object"]["status"]);
    }
    assert!(
        c.ok("observer", &["handoff", "list"])["objects"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // A worker's claim must not extend to destroying the backup, or
    // restoring someone else's work over a freshly cleaned target.
    for id in &c.ids {
        for args in [
            vec!["quarantine", "purge", id, "--yes"],
            vec!["object", "restore", id],
        ] {
            let error = c.run(WORKER, &args, &[]);
            assert_eq!(
                error.code,
                Some(4),
                "{args:?} {} {}",
                error.stderr,
                error.stdout
            );
        }
    }
    assert_eq!(before, main);
    assert_eq!(main, c.fx.repo.head());
    let remote_refs = git(&c.fx.bare, &["for-each-ref", "--format=%(refname)"]);
    assert!(remote_refs.contains("refs/heads/main") && !remote_refs.contains(BRANCH));
    assert!(
        c.fx.repo
            .git(&["for-each-ref", "--format=%(refname)"])
            .contains("refs/brot/backup/")
    );
}

#[test]
fn registration_after_restore_or_legacy_migration_preserves_existing_owners() {
    let c = Case::new("handoff-restore-owners");
    for restored in [true, false] {
        let file = c.state.join(if restored {
            "restored.txt"
        } else {
            "legacy.txt"
        });
        std::fs::write(&file, "data").unwrap();
        let register = [
            "object",
            "register",
            file.to_str().unwrap(),
            "--type",
            "file",
        ];
        let owner = c.ok(OWNER, &register);
        let id = owner["object"]["id"].as_str().unwrap();
        if restored {
            c.ok(OWNER, &["object", "clean", id, "--yes"]);
            assert!(!file.exists());
            c.ok(OWNER, &["object", "restore", id]);
        } else {
            // Migration 14 attached old registrations at lifetime 0 and
            // started the object's counter at 1, without a new owner.
            let db = super::Connection::open(c.state.join("brot.db")).unwrap();
            assert_eq!(
                db.execute(
                    "UPDATE objects SET lifetime=1 WHERE id=?1",
                    [id.strip_prefix("obj_").unwrap().parse::<i64>().unwrap()]
                )
                .unwrap(),
                1
            );
        }
        assert_eq!(c.ok(WORKER, &register)["object"]["id"], id);
        let list = c.ok(WORKER, &["handoff", "list", id]);
        assert_eq!(
            list["objects"][0]["owners"],
            json!(["ses_1", "ses_2"]),
            "{list}"
        );
        assert_eq!(list["objects"][0]["can_delegate"], false);
        let clean = c.run(WORKER, &["object", "clean", id, "--yes"], &[]);
        assert_eq!(clean.code, Some(4), "{}", clean.stdout);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "data");
    }
}

#[test]
fn an_unverified_remote_close_cannot_give_away_the_live_branch() {
    let c = Case::new("handoff-unverified-remote");
    let id = &c.ids[2];
    let db = c.state.join("brot.db");
    // Hooks never query the remote. Simulate a reported deletion while
    // the remote ref still exists in the fixture's bare repository.
    super::run_hook(
        &db,
        &c.state.join("cfg"),
        &c.fx.repo.path,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id": "observer", "cwd": c.fx.repo.path,
            "tool_name": "Bash",
            "tool_input": { "command": format!("git push origin --delete {BRANCH}") },
            "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
        }),
    );
    let pending: i64 = super::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM objects WHERE close_rule='X104' AND close_verified='unverified'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending, 1);
    let register = [
        "object",
        "register",
        BRANCH,
        "--type",
        "branch",
        "--repo",
        c.fx.repo_s(),
        "--remote",
        "origin",
    ];
    let denied = c.run(WORKER, &register, &[]);
    assert_eq!(denied.code, Some(4), "{}", denied.stdout);
    // A verified continuation may register it. The original session
    // still owns it, even though the lifetime advances to retire proofs.
    let next = "continuation";
    c.ok(next, &["object", "note", id, "--text", "Continued owner"]);
    let conn = super::Connection::open(&db).unwrap();
    let linked = conn
        .execute(
            "INSERT INTO session_links (src,dst,kind,link_source,rule,created_at)
         SELECT id,1,'continues','hook','test','2026-12-27T00:00:00.000Z'
         FROM sessions WHERE harness_session_id=?1",
            [next],
        )
        .unwrap();
    assert_eq!(linked, 1);
    drop(conn);
    assert_eq!(c.ok(next, &register)["object"]["id"], *id);
    let list = c.ok(WORKER, &["handoff", "list", id]);
    let owners = list["objects"][0]["owners"].as_array().unwrap();
    assert_eq!(owners.len(), 2);
    assert!(owners.contains(&json!("ses_1")));
    assert_eq!(list["objects"][0]["owned"], false);
    assert_eq!(
        git(&c.fx.bare, &["rev-parse", &format!("refs/heads/{BRANCH}")]).trim(),
        c.tip
    );
}

#[test]
fn old_registrations_and_adoptions_never_grant_authority_after_reuse() {
    let c = Case::new("handoff-reuse");
    let file = c.state.join("reused.txt");
    let register = [
        "object",
        "register",
        file.to_str().unwrap(),
        "--type",
        "file",
    ];
    let prior = c.ok(OWNER, &register);
    let id = prior["object"]["id"].as_str().unwrap();
    c.ok(OWNER, &["object", "adopt", id]);
    c.ok(
        WORKER,
        &["handoff", "complete", id, "--reason", "First job done"],
    );
    c.ok(OWNER, &["object", "mark-cleaned", id]);
    std::fs::write(&file, "new data").unwrap();
    let current = c.ok(WORKER, &register);
    assert_eq!(current["object"]["id"], id);
    let report = c.ok(WORKER, &["handoff", "list", id]);
    let item = &report["objects"][0];
    assert_eq!(item["owners"], json!([item["caller"]]), "{report}");
    assert_eq!(item["can_delegate"], true);
    assert_eq!(item["receipts"][0]["current_lifetime"], false);
    let past = c.ok(OWNER, &["handoff", "list", id]);
    assert_eq!(past["objects"][0]["owned"], false);
    let old = c.run(OWNER, &["object", "clean", id, "--yes"], &[]);
    assert_eq!(old.code, Some(4), "{}{}", old.stdout, old.stderr);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new data");
    let fp = c.fingerprint(id);
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fp],
    );
    assert!(!file.exists());
}

#[test]
fn missing_authorization_leaves_an_idempotent_owner_visible_completion() {
    let c = Case::new("handoff-no-authorization");
    let a = c.claim(false);
    assert_eq!(c.claim(false), a);
    let obj = &a["objects"][0];
    assert!(obj.get("candidate").is_none());
    assert_eq!(obj["receipts"][0]["op"], "complete");
    assert!(
        obj["receipts"][0]["deferred"]
            .as_str()
            .unwrap()
            .contains("assignment")
    );
    let owner = c.ok(OWNER, &["handoff", "list"]);
    assert_eq!(owner["objects"][0]["receipts"], obj["receipts"]);
    assert_eq!(owner["objects"][0]["owned"], true);
    let status = c.ok(OWNER, &["status", "--offline"]);
    assert_eq!(status["items"].as_array().unwrap().len(), 3);
    assert!(
        status["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["handoffs"][0]["actor"] == "ses_2")
    );
    let report = c.ok(OWNER, &["session", "report", "--offline"]);
    assert!(report.to_string().contains("Finished assigned change"));
    let other = c.ok(WORKER, &["status", "--offline"]);
    assert_eq!(
        other["items"],
        json!([]),
        "receipts are outside default scope"
    );
    for args in [
        vec!["object", "clean", &c.ids[0], "--yes"],
        vec!["object", "adopt", &c.ids[0]],
        vec!["object", "validate", &c.ids[0]],
        vec![
            "object",
            "note",
            &c.ids[0],
            "--text",
            "wrong identity",
            "--session",
            "ses_1",
        ],
        vec![
            "object",
            "register",
            BRANCH,
            "--type",
            "branch",
            "--repo",
            c.fx.repo_s(),
            "--session",
            "ses_1",
        ],
        vec![
            "blocker",
            "add",
            &c.ids[0],
            "--text",
            "wrong identity",
            "--session",
            "ses_1",
        ],
        vec![
            "quarantine",
            "purge",
            &c.ids[0],
            "--yes",
            "--session",
            "ses_1",
        ],
        vec![
            "handoff",
            "complete",
            &c.ids[0],
            "--reason",
            "not mine",
            "--session",
            "ses_1",
        ],
        vec![
            "object",
            "clean",
            &c.ids[0],
            "--dry-run",
            "--session",
            "ses_1",
        ],
    ] {
        let result = c.run(WORKER, &args, &[]);
        assert_eq!(
            result.code,
            Some(4),
            "{args:?} {} {}",
            result.stderr,
            result.stdout
        );
    }
    assert!(c.wt.exists());
}

#[test]
fn strict_reports_and_policy_changes_never_upgrade_a_prior_receipt() {
    let c = Case::new("handoff-strict");
    let path = c.state.join("cfg/brot");
    std::fs::create_dir_all(&path).unwrap();
    let ownership = |value: &str| {
        std::fs::write(
            path.join("brot_config.toml"),
            format!("[clean]\nownership = \"{value}\"\npolicy = \"direct\"\n"),
        )
        .unwrap()
    };
    ownership("strict");
    let id = &c.ids[1];
    let report = c.claim(true);
    assert_eq!(report["ownership"], "strict");
    assert_eq!(report["objects"][1]["receipts"][0]["op"], "complete");
    ownership("permissive");
    assert_eq!(
        c.run(WORKER, &["object", "clean", id, "--yes"], &[]).code,
        Some(4)
    );
    let request = c.claim(false);
    assert_eq!(request["objects"][1]["receipts"][1]["op"], "claim");
    // No automatic consent even under [clean] policy = direct.
    assert_eq!(
        c.run(WORKER, &["object", "clean", id, "--yes"], &[]).code,
        Some(2)
    );
    ownership("balanced");
    let current = c.ok(WORKER, &["handoff", "list", id]);
    assert!(current["objects"][0].get("candidate").is_none());
    let assigned = c.ok(
        OWNER,
        &[
            "handoff", "assign", id, "--to", "ses_2", "--reason", "finish",
        ],
    );
    assert!(assigned["objects"][0].get("candidate").is_none());
    let next = c.claim(false);
    assert_eq!(next["objects"][1]["receipts"][3]["op"], "claim");
    assert!(next["objects"][1].get("candidate").is_some());
    let new_owner = c.run(
        WORKER,
        &["handoff", "assign", id, "--to", "ses_1", "--reason", "mine"],
        &[],
    );
    assert_eq!(new_owner.code, Some(4));
    ownership("strict");
    assert_eq!(
        c.run(WORKER, &["object", "clean", id, "--yes"], &[]).code,
        Some(4)
    );
}

#[test]
fn revocation_reassignment_and_moved_git_tips_invalidate_a_preview() {
    let c = Case::new("handoff-revoked");
    let id = &c.ids[0];
    c.claim(true);
    let fp = c.fingerprint(id);
    let execute = || {
        c.run(
            WORKER,
            &["object", "clean", id, "--yes", "--expect-plan", &fp],
            &[],
        )
    };
    c.ok(OWNER, &["handoff", "revoke", id, "--reason", "reopened"]);
    let refused = execute();
    assert_eq!(refused.code, Some(5), "{}", refused.stderr);
    assert!(refused.stderr.contains("BROT509"));
    let cannot_reclaim = c.claim(true);
    assert!(cannot_reclaim["objects"][0].get("candidate").is_none());
    c.ok(
        OWNER,
        &[
            "handoff", "assign", id, "--to", "ses_2", "--reason", "resumed",
        ],
    );
    c.claim(false);
    let replacement = c.fingerprint(id);
    assert_ne!(fp, replacement);
    assert_eq!(execute().code, Some(5));
    git(&c.wt, &["commit", "--allow-empty", "-qm", "more work"]);
    let changed = c.run(
        WORKER,
        &[
            "object",
            "clean",
            id,
            "--yes",
            "--expect-plan",
            &replacement,
        ],
        &[],
    );
    assert_ne!(changed.code, Some(0));
    assert!(c.wt.exists());
}

#[test]
fn imported_or_withdrawn_claims_cannot_dispose() {
    let c = Case::new("handoff-import");
    let id = &c.ids[0];
    c.claim(true);
    let exported = c.state.join("export.json");
    let file = exported.to_str().unwrap();
    c.ok(OWNER, &["db", "export", "--output-file", file]);
    let imported = |args: &[&str]| {
        run_brot(
            &c.state.join("new.db"),
            &c.state.join("cfg"),
            &c.fx.repo.path,
            args,
            &[("CODEX_THREAD_ID", WORKER)],
        )
    };
    let import = imported(&["db", "import", "--file", file, "--json"]);
    assert_eq!(import.code, Some(0), "{}", import.stderr);
    let history = imported(&["handoff", "list", id, "--json"]).json();
    let h = &history["objects"][0];
    assert_eq!(h["receipts"][0]["current_lifetime"], false);
    assert!(h.get("candidate").is_none());
    assert_ne!(imported(&["object", "clean", id, "--yes"]).code, Some(0));
    let released = c.ok(
        WORKER,
        &["handoff", "complete", id, "--reason", "leave to owner"],
    );
    assert!(released["objects"][0].get("candidate").is_none());
    assert_eq!(
        c.run(WORKER, &["object", "clean", id, "--yes"], &[]).code,
        Some(4)
    );
}

#[test]
fn an_ignored_nested_repository_or_an_active_coowner_stops_a_claim() {
    let c = Case::new("handoff-shared");
    let id = &c.ids[0];
    c.claim(true);
    let fp = c.fingerprint(id);
    let execute = || {
        c.run(
            WORKER,
            &["object", "clean", id, "--yes", "--expect-plan", &fp],
            &[],
        )
    };
    let nested = c.wt.join("nested");
    git(&c.wt, &["init", "-q", "nested"]);
    let refusal = execute();
    assert_ne!(refusal.code, Some(0));
    assert!(nested.join(".git").exists());
    std::fs::rename(&nested, c.state.join("saved")).unwrap();
    assert_eq!(c.fingerprint(id), fp);
    // Explicit registration is not a way to take responsibility. A second
    // independent hook capture, however, is evidence of overlapping use.
    let duplicate = c.run(
        "co-owner",
        &[
            "object",
            "register",
            c.wt.to_str().unwrap(),
            "--type",
            "worktree",
        ],
        &[],
    );
    assert_eq!(duplicate.code, Some(4), "{}", duplicate.stdout);
    super::run_hook(
        &c.state.join("brot.db"),
        &c.state.join("cfg"),
        &c.fx.repo.path,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id":"co-owner","cwd":c.fx.repo.path,"tool_name":"Bash",
            "tool_input":{"command":format!("git worktree add {} {BRANCH}",c.wt.display())},
            "tool_response":{"stdout":""}
        }),
    );
    let report = c.claim(true);
    let record = &report["objects"][0];
    assert_eq!(record["owners"].as_array().unwrap().len(), 2);
    assert!(record.get("candidate").is_none());
    assert_eq!(record["receipts"][1]["op"], "complete");
    assert_ne!(execute().code, Some(0));
    assert_ne!(
        c.run(OWNER, &["object", "clean", id, "--yes"], &[]).code,
        Some(0)
    );
    assert!(c.wt.exists());
}

#[test]
fn a_new_stacked_pr_or_branch_protection_stops_the_approved_remote_effect() {
    let c = Case::new("handoff-remote");
    c.claim(true);
    let id = &c.ids[2];
    let fp = c.fingerprint(id);
    let stacked = json!([{
        "number":43, "state":"OPEN", "url":"https://github.com/o/r/pull/43",
        "headRefOid":"b".repeat(40), "mergedAt":null
    }])
    .to_string();
    for extra in [
        ("STUB_GH_PR_LIST_BASE", stacked.as_str()),
        ("STUB_GH_BRANCH_PROTECTION", r#"{"protected":true}"#),
        ("STUB_GH_BRANCH_RULES", r#"[{"type":"deletion"}]"#),
    ] {
        let stop = c.run(
            WORKER,
            &["object", "clean", id, "--yes", "--expect-plan", &fp],
            &[extra],
        );
        assert_ne!(stop.code, Some(0), "{}", stop.stdout);
        assert!(stop.stderr.contains("BROT509"), "{}", stop.stderr);
        assert_eq!(git(&c.fx.bare, &["rev-parse", BRANCH]).trim(), c.tip);
        assert_eq!(c.fingerprint(id), fp);
    }
}

#[test]
fn an_owner_hook_registration_keeps_its_validation_history_after_a_worker_clean() {
    let mut c = Case::new("handoff-hook");
    let branch = "feat/created-by-hook";
    let hook = |event: &str, payload: Value| {
        super::run_hook(
            &c.state.join("brot.db"),
            &c.state.join("cfg"),
            &c.fx.repo.path,
            "claude-code",
            event,
            &payload,
        )
    };
    hook(
        "session-start",
        json!({"session_id":"claude-owner","cwd":c.fx.repo.path,"source":"startup"}),
    );
    c.fx.repo.git(&["checkout", "-q", "-b", branch]);
    hook(
        "post-tool-use",
        json!({
            "session_id":"claude-owner", "cwd":c.fx.repo.path, "tool_name":"Bash",
            "tool_input":{"command":format!("git checkout -b {branch}")},
            "tool_response":{"stdout":""}
        }),
    );
    let tip = c.fx.repo.commit("hook.txt", "finished\n", "feature work");
    c.fx.repo.git(&["switch", "-q", "main"]);
    let status = c.ok(WORKER, &["status", "--repo", ".", "--offline"]);
    let found = status["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["locator"].as_str().unwrap().ends_with(branch))
        .unwrap_or_else(|| panic!("{status}"));
    assert_eq!(found["needs_validation"], true);
    c.ids = vec![found["id"].as_str().unwrap().to_owned()];
    c.merged = c.merged.replace(&c.tip, &tip);
    c.tip = tip;
    c.claim(true);
    let id = &c.ids[0];
    let fp = c.fingerprint(id);
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fp],
    );
    let view = c.ok(WORKER, &["object", "view", id]);
    assert_eq!(view["object"]["needs_validation"], true);
    assert!(view.to_string().contains("auto_validated_proof"));
    assert!(
        c.fx.repo
            .git(&["branch", "--list", branch])
            .trim()
            .is_empty()
    );
}

#[test]
fn a_nested_worker_can_identify_itself_without_silently_inheriting_the_parent() {
    let c = Case::new("handoff-nested");
    let parent = ("CLAUDE_CODE_SESSION_ID", "outer");
    let current = c.run(WORKER, &["session", "current"], &[parent]);
    assert_eq!(current.code, Some(0));
    let identity = current.json();
    let sources = identity["ambient_harnesses"].as_array().unwrap();
    assert!(sources.contains(&json!("CLAUDE_CODE_SESSION_ID")));
    assert!(sources.contains(&json!("CODEX_THREAD_ID")));
    assert_eq!(sources.len(), 2, "{identity}");
    let list = c.run(WORKER, &["handoff", "list", &c.ids[0]], &[parent]);
    assert_eq!(list.code, Some(4));
    let explicit_list = c.run(
        WORKER,
        &["handoff", "list", &c.ids[0], "--session", "codex:worker"],
        &[parent],
    );
    assert_eq!(explicit_list.code, Some(0), "{}", explicit_list.stderr);
    assert_eq!(explicit_list.json()["objects"][0]["owned"], false);
    let mut cmd = vec![
        "handoff",
        "complete",
        &c.ids[0],
        "--reason",
        "nested job done",
    ];
    let missing = c.run(WORKER, &cmd, &[parent]);
    assert_eq!(missing.code, Some(4), "{}", missing.stdout);
    let explicit = c.run(WORKER, &cmd, &[parent, ("BROT_SESSION", "codex:worker")]);
    assert_eq!(explicit.code, Some(0), "{}", explicit.stderr);
    let receipt = &explicit.json()["objects"][0]["receipts"][0];
    let mine = c.ok(WORKER, &["handoff", "list", &c.ids[0]]);
    assert_eq!(receipt["actor"], mine["objects"][0]["caller"]);
    cmd.extend(["--session", "codex:worker"]);
    for selector in ["codex:worker", "ses_2"] {
        *cmd.last_mut().unwrap() = selector;
        let report = c.run(WORKER, &cmd, &[parent]);
        assert_eq!(report.code, Some(0), "{}", report.stderr);
        assert_eq!(report.json()["objects"][0]["recorded"], receipt["id"]);
    }
    *cmd.last_mut().unwrap() = "codex:owner";
    assert_eq!(c.run(WORKER, &cmd, &[parent]).code, Some(4));
}

#[test]
fn ordinary_notes_do_not_cancel_a_claim_but_need_a_fresh_preview() {
    let c = Case::new("handoff-note");
    let id = &c.ids[0];
    let report = c.claim(true);
    let before = c.fingerprint(id);
    c.ok(OWNER, &["object", "note", id, "--text", "PR was merged"]);
    let list = c.ok(WORKER, &["handoff", "list", id]);
    assert_eq!(
        list["objects"][0]["candidate"],
        report["objects"][0]["recorded"]
    );
    let after = c.fingerprint(id);
    assert_ne!(before, after);
    let refused = c.run(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &before],
        &[],
    );
    assert_ne!(refused.code, Some(0));
    assert!(c.wt.exists());
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &after],
    );
    assert!(!c.wt.exists());
}

#[test]
fn a_nested_worker_without_a_native_identity_gets_an_actionable_hint() {
    let c = Case::new("handoff-manual-id");
    let cmd = ["handoff", "complete", &c.ids[0], "--reason", "job done"];
    let selected = c.run(
        OWNER,
        &[&cmd[..], &["--session", "opencode:child"]].concat(),
        &[],
    );
    assert_eq!(selected.code, Some(4));
    assert!(
        selected.stderr.contains("BROT_SESSION") || selected.stdout.contains("BROT_SESSION"),
        "{} {}",
        selected.stderr,
        selected.stdout
    );
    let explicit = c.run(OWNER, &cmd, &[("BROT_SESSION", "opencode:child")]);
    assert_eq!(explicit.code, Some(0), "{}", explicit.stderr);
    assert_eq!(
        explicit.json()["objects"][0]["receipts"][0]["actor"],
        "ses_2"
    );
}

#[test]
fn adoption_after_a_missed_end_allows_control_until_the_owner_returns() {
    use std::time::{Duration, SystemTime};
    let c = Case::new("handoff-adopted");
    let id = &c.ids[0];
    let transcript = std::fs::File::create(c.trace(OWNER)).unwrap();
    let stale = || {
        transcript
            .set_modified(SystemTime::now() - Duration::from_secs(7 * 3600))
            .unwrap()
    };
    let active = || transcript.set_modified(SystemTime::now()).unwrap();
    let adopt = ["object", "adopt", id];
    assert_eq!(c.run(WORKER, &adopt, &[]).code, Some(4));
    stale();
    c.ok(WORKER, &adopt);
    c.ok(WORKER, &["object", "validate", id, "--keep"]);
    let unpin = ["object", "update", id, "--status", "active"];
    active();
    assert_eq!(c.run(WORKER, &unpin, &[]).code, Some(4));
    stale();
    c.ok(WORKER, &unpin);
    let preview = c.fingerprint(id);
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &preview],
    );
    assert!(!c.wt.exists());
    active();
    let restore = ["object", "restore", id];
    let purge = ["quarantine", "purge", id, "--yes"];
    for args in [&restore[..], &purge[..]] {
        assert_eq!(c.run(WORKER, args, &[]).code, Some(4), "{args:?}");
    }
    stale();
    c.ok(WORKER, &restore);
    assert!(c.wt.exists());
    let fresh = c.fingerprint(id);
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fresh],
    );
    c.ok(WORKER, &purge);
    assert_eq!(
        c.ok(WORKER, &["quarantine", "list"])["held"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn registration_cannot_borrow_authority_from_a_stale_session_record() {
    use std::time::{Duration, SystemTime};

    let c = Case::new("handoff-register-presumed");
    let id = &c.ids[0];
    let cloud = "gcp/proj/us/run.service/svc1";
    let register_cloud = |command| {
        [
            "object",
            "register",
            cloud,
            "--type",
            "cloud",
            "--delete-command",
            command,
        ]
    };
    let original = r#"["echo","original"]"#;
    let registered = c.ok(OWNER, &register_cloud(original));
    let cloud_id = registered["object"]["id"].as_str().unwrap();
    c.ok(
        WORKER,
        &["object", "note", id, "--text", "Parent checking progress"],
    );

    // The child returned without a resume hook after a previous liveness pass.
    let trace = std::fs::File::create(c.trace(OWNER)).unwrap();
    let db = super::Connection::open(c.state.join("brot.db")).unwrap();
    db.execute_batch(
        "INSERT INTO session_links (src,dst,kind,link_source,rule,created_at)
         VALUES (2,1,'spawned','hook','test','2026-12-27T00:00:00.000Z');
         UPDATE sessions SET liveness='presumed-dead',
         liveness_checked_at='2026-12-27T00:00:00.000Z' WHERE id=1;",
    )
    .unwrap();
    let worktree = [
        "object",
        "register",
        c.wt.to_str().unwrap(),
        "--type",
        "worktree",
    ];
    for args in [
        &worktree[..],
        &register_cloud(r#"["echo","replacement"]"#)[..],
    ] {
        assert_eq!(c.run(WORKER, args, &[]).code, Some(4), "{args:?}");
    }
    for key in [id.as_str(), cloud_id] {
        let list = c.ok(WORKER, &["handoff", "list", key]);
        assert_eq!(list["objects"][0]["owners"], json!(["ses_1"]));
    }
    let stored: String = db
        .query_row(
            "SELECT delete_command FROM objects WHERE type='cloud'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, original);
    let adopt = ["object", "adopt", id];
    assert_eq!(c.run(WORKER, &adopt, &[]).code, Some(4));
    trace
        .set_modified(SystemTime::now() - Duration::from_secs(7 * 3600))
        .unwrap();
    c.ok(WORKER, &adopt);
    assert_eq!(c.ok(WORKER, &worktree)["object"]["id"], *id);
    assert!(c.wt.exists());
}

#[test]
fn a_returning_owners_fresh_transcript_overrides_a_stored_presumption_of_death() {
    use std::time::{Duration, SystemTime};
    let c = Case::new("handoff-adopted-presumed");
    let id = &c.ids[0];
    let trace = std::fs::File::create(c.trace(OWNER)).unwrap();
    // Model a prior maintenance pass. The owner resumes without an end
    // or start event, so the transcript is the only sign it is still in use.
    let db = super::Connection::open(c.state.join("brot.db")).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE sessions SET liveness='presumed-dead' WHERE harness_session_id=?1",
            [OWNER]
        )
        .unwrap(),
        1
    );
    drop(db);
    let stale = || {
        trace
            .set_modified(SystemTime::now() - Duration::from_secs(7 * 3600))
            .unwrap()
    };
    let active = || trace.set_modified(SystemTime::now()).unwrap();
    let adopt = ["object", "adopt", id];
    assert_eq!(
        c.run(WORKER, &adopt, &[]).code,
        Some(4),
        "fresh before adoption"
    );
    stale();
    c.ok(WORKER, &adopt);
    assert_eq!(
        c.ok(WORKER, &["handoff", "list", id])["objects"][0]["can_delegate"],
        true
    );
    let preview = c.fingerprint(id);
    active();
    assert_eq!(
        c.ok(WORKER, &["handoff", "list", id])["objects"][0]["can_delegate"],
        false
    );
    assert_eq!(
        c.run(WORKER, &["object", "validate", id], &[]).code,
        Some(4)
    );
    let clean = c.run(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &preview],
        &[],
    );
    assert_ne!(clean.code, Some(0), "protected owner's worktree");
    assert!(c.wt.exists());
    stale();
    c.ok(WORKER, &["object", "validate", id]);
    let db = super::Connection::open(c.state.join("brot.db")).unwrap();
    let liveness: String = db
        .query_row(
            "SELECT liveness FROM sessions WHERE harness_session_id=?1",
            [OWNER],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(liveness, "presumed-dead", "no global session writes");
}

#[test]
fn an_adopter_can_delegate_and_a_returning_owner_invalidates_the_claim() {
    use std::time::{Duration, SystemTime};
    let c = Case::new("handoff-adopted-claim");
    let id = &c.ids[0];
    let trace = std::fs::File::create(c.trace(OWNER)).unwrap();
    let stale = || {
        trace
            .set_modified(SystemTime::now() - Duration::from_secs(7 * 3600))
            .unwrap()
    };
    stale();
    c.ok("adopter", &["session", "adopt", "ses_1"]);
    let list = c.ok("adopter", &["handoff", "list"]);
    let objects = list["objects"].as_array().unwrap();
    assert_eq!(objects.len(), c.ids.len());
    for row in objects {
        assert_eq!(row["principal"], "ses_2", "{row}");
        assert_eq!(row["can_delegate"], true);
    }
    c.ok(
        WORKER,
        &["handoff", "complete", id, "--reason", "verified merge"],
    );
    c.ok(
        "adopter",
        &[
            "handoff",
            "assign",
            id,
            "--to",
            "ses_3",
            "--reason",
            "finish cleanup",
        ],
    );
    let claim = c.claim(false);
    assert!(claim["objects"][0]["candidate"].is_string(), "{claim}");
    let preview = c.fingerprint(id);
    trace.set_modified(SystemTime::now()).unwrap();
    let current = c.ok("adopter", &["handoff", "list", id]);
    assert_eq!(current["objects"][0]["can_delegate"], false);
    assert!(current["objects"][0].get("candidate").is_none());
    let refused = c.run(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &preview],
        &[],
    );
    assert_ne!(refused.code, Some(0));
    assert!(c.wt.exists());
    stale();
    let fresh = c.fingerprint(id);
    c.ok(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fresh],
    );
    assert!(!c.wt.exists());
}

#[test]
fn a_worker_can_take_over_after_a_crash_but_never_on_a_missing_transcript() {
    use std::time::{Duration, SystemTime};
    let c = Case::new("handoff-crash");
    let id = &c.ids[0];
    let claim = c.claim(true);
    let old = &claim["objects"][0]["recorded"];
    let fp = c.fingerprint(id);
    let path = c.trace(WORKER);
    let replacement = || {
        c.ok(
            "replacement",
            &[
                "handoff",
                "claim",
                id,
                "--head",
                &c.tip,
                "--evidence",
                "merged PR 42",
                "--reason",
                "finish after crash",
                "--on-behalf-of",
                "user",
            ],
        )
    };
    let blocked = replacement();
    assert_eq!(blocked["objects"][0]["candidate"], *old);
    assert_ne!(blocked["objects"][0]["recorded"], *old);
    let transcript = std::fs::File::create(&path).unwrap();
    assert_eq!(replacement()["objects"][0]["candidate"], *old);
    transcript
        .set_modified(SystemTime::now() - Duration::from_secs(7 * 3600))
        .unwrap();
    let done = replacement();
    assert_eq!(
        done["objects"][0]["candidate"],
        done["objects"][0]["recorded"]
    );
    assert_ne!(done["objects"][0]["candidate"], *old);
    let refused = c.run(
        WORKER,
        &["object", "clean", id, "--yes", "--expect-plan", &fp],
        &[],
    );
    assert_ne!(refused.code, Some(0));
    assert!(c.wt.exists());
    let fresh = c.ok("replacement", &["object", "clean", id, "--dry-run"]);
    assert_ne!(fresh["clean"]["plan_fingerprint"], fp);
}

#[test]
fn claim_help_and_parser_require_evidence_and_a_complete_head() {
    let c = Case::new("handoff-required");
    let id = &c.ids[0];
    let help = c.run(WORKER, &["handoff", "claim", "--help"], &[]);
    assert_eq!(help.code, Some(0));
    assert!(
        help.stdout.contains("--evidence <EVIDENCE>"),
        "{}",
        help.stdout
    );
    for args in [
        vec!["handoff", "claim", id, "--reason", "test", "--head", &c.tip],
        vec![
            "handoff",
            "claim",
            id,
            "--reason",
            "test",
            "--head",
            "123abc",
            "--evidence",
            "merged",
        ],
        vec![
            "handoff",
            "claim",
            id,
            "--reason",
            " ",
            "--head",
            &c.tip,
            "--evidence",
            "merged",
        ],
    ] {
        assert_eq!(c.run(WORKER, &args, &[]).code, Some(2));
    }
    assert_eq!(
        c.ok(OWNER, &["handoff", "list", id])["objects"][0]["receipts"],
        json!([])
    );
}
