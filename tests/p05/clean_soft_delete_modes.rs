//! P23-TS01..TS04 end-to-end integration tests for selectable soft-delete modes
//! beyond local files:
//! - `P23-TS01`: CLI `--mode` and config `[delete.mode-by-type]` validation.
//! - `P23-TS02`: Worktree `archive` + `brot object restore` on real git (`slow`).
//! - `P23-TS03`: Local-branch `backup-ref` + `brot object restore` on real git.
//! - `P23-TS04`: PR `close` mode preserving remote head branch via stub `gh`.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use p05::{Lab, Out};
use support::repo::git;

fn write_user_config(lab: &Lab, toml: &str) -> PathBuf {
    let dir = lab.sb.dir.join("config/brot");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("brot_config.toml");
    std::fs::write(&path, toml).unwrap();
    path
}

fn write_project_config(repo_dir: &Path, toml: &str) -> PathBuf {
    let dir = repo_dir.join(".brot");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("brot_config.toml");
    std::fs::write(&path, toml).unwrap();
    path
}

/// A real local git repository with a bare `origin` remote, `main` pushed,
/// and an optional linked worktree or local branch.
struct GitFixture {
    _root: support::TempDirGuard,
    repo: PathBuf,
}

fn init_repo(label: &str) -> GitFixture {
    const PLACEHOLDER: &str = "__BROT_P23_ORIGIN__";
    let template = support::acquire_template_dir("p23-soft-delete-repo-v1", |staging| {
        git(
            staging,
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        git(staging, &["clone", "-q", "origin.git", "repo"]);
        let repo = staging.join("repo");
        std::fs::write(repo.join("base.txt"), "base line\n").unwrap();
        std::fs::write(repo.join("staged.txt"), "initial staged\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(&repo, &["push", "-q", "origin", "HEAD:main"]);
        git(&repo, &["remote", "set-url", "origin", PLACEHOLDER]);
    });
    let root = support::temp_dir(label);
    let origin = root.join("origin.git");
    let repo = root.join("repo");
    support::copy_dir_all(&template.join("origin.git"), &origin);
    support::copy_dir_all(&template.join("repo"), &repo);
    support::retarget_git_config_placeholder(
        &repo.join(".git/config"),
        PLACEHOLDER,
        origin.to_str().unwrap(),
    );
    GitFixture { _root: root, repo }
}

fn run_with_stub_gh(lab: &Lab, args: &[&str], state: &str, head_ref: &str, log: &Path) -> Out {
    let path = p05::path_with(&p05::gh_stub_bin());
    let path_s = path.to_str().unwrap().to_owned();
    lab.run_env(
        args,
        &[
            ("PATH", &path_s),
            ("STUB_GH_STATE", state),
            ("STUB_GH_HEAD_REF", head_ref),
            ("STUB_GH_LOG", log.to_str().unwrap()),
        ],
    )
}

/// P23-TS01: CLI `--mode` flag and layered config validation across object types.
#[test]
fn p23_ts01_cli_mode_flag_and_config_validation() {
    let lab = Lab::new("p23-ts01");
    let file = lab.file("tmp.txt", "hello\n");
    let fid = lab.register_path(&file, "file");

    // Invalid `--mode` for a `file` object fails with BROT201 (exit 2).
    for bad in ["archive", "backup-ref", "close"] {
        let out = lab.run(&[
            "object",
            "clean",
            &fid,
            "--mode",
            bad,
            "--dry-run",
            "-o",
            "json",
        ]);
        out.assert_code(2, "BROT201");
    }

    // Invalid `[delete.mode-by-type]` in user config fails with BROT203 (exit 2).
    write_user_config(&lab, "[delete.mode-by-type]\nworktree = \"quarantine\"\n");
    let out = lab.run(&["config", "validate", "-o", "json"]);
    out.assert_code(2, "BROT203");

    // Project config disallows `hard` on worktree/branch (`BROT203`), while
    // allowing soft modes (`archive`, `backup-ref`, `close`).
    write_user_config(&lab, "[delete]\nmode = \"quarantine\"\n");
    let proj_dir = support::temp_dir("p23-ts01-proj");
    write_project_config(&proj_dir, "[delete.mode-by-type]\nworktree = \"hard\"\n");
    let out = lab.run_in(&proj_dir, &["config", "validate", "-o", "json"]);
    out.assert_code(2, "BROT203");

    write_project_config(&proj_dir, "[delete.mode-by-type]\nbranch = \"hard\"\n");
    let out = lab.run_in(&proj_dir, &["config", "validate", "-o", "json"]);
    out.assert_code(2, "BROT203");

    write_project_config(
        &proj_dir,
        "[delete.mode-by-type]\nworktree = \"archive\"\nbranch = \"backup-ref\"\npr = \"close\"\n",
    );
    let out = lab.run_in(&proj_dir, &["config", "validate", "-o", "json"]);
    assert_eq!(out.code, Some(0), "{}", out.text());
}

/// P23-TS03: Local-branch `backup-ref` + `brot object restore` on real git,
/// `BROT507` when branch already exists, and `--mode hard` omitting backup ref.
#[test]
fn p23_ts03_local_branch_backup_ref_and_restore() {
    let f = init_repo("p23-ts03-br");
    let lab = Lab::new("p23-ts03-lab");

    // Create a local branch whose commit is already reachable from `origin/main`
    // (merged) so clean passes cleanly without needing overrides.
    git(&f.repo, &["branch", "topic-soft", "main"]);
    let tip = git(&f.repo, &["rev-parse", "refs/heads/topic-soft"]);
    let repo_s = f.repo.to_str().unwrap();
    let id = lab.register("topic-soft", "branch", &["--repo", repo_s]);
    let n = p05::num(&id);
    let backup_ref = format!("refs/brot/backup/{n}/1");

    // Dry-run with `--mode backup-ref` shows low risk, mode `backup-ref`, and
    // `brot object restore <id>`.
    let dry = lab.ok(&[
        "object",
        "clean",
        &id,
        "--mode",
        "backup-ref",
        "--dry-run",
        "-o",
        "json",
    ]);
    let dv = dry.json();
    let plan = &dv["clean"]["objects"][0]["plan"];
    assert_eq!(plan["mode"], "backup-ref", "{dv}");
    assert_eq!(plan["risk_class"], "low", "{dv}");
    assert_eq!(
        plan["restore_command"],
        format!("brot object restore {id}"),
        "{dv}"
    );

    // Clean deletes `refs/heads/topic-soft` while preserving `refs/brot/backup/<n>/1`.
    let cleaned = lab.ok(&["object", "clean", &id, "--mode", "backup-ref", "-o", "json"]);
    let cv = cleaned.json();
    assert_eq!(cv["clean"]["objects"][0]["outcome"], "cleaned", "{cv}");
    assert_eq!(lab.status(&id), "cleaned");
    let ref_check = support::repo::git_cmd(&f.repo)
        .args(["show-ref", "--verify", "--quiet", "refs/heads/topic-soft"])
        .status()
        .unwrap();
    assert!(!ref_check.success(), "local branch should be deleted");
    assert_eq!(
        git(&f.repo, &["rev-parse", &backup_ref]),
        tip,
        "backup ref must preserve exact SHA"
    );

    // If the branch already exists, `brot object restore <id>` refuses with BROT507.
    git(&f.repo, &["branch", "topic-soft", "main"]);
    let occupied = lab.run(&["object", "restore", &id, "-o", "json"]);
    occupied.assert_code(5, "BROT507");
    assert_eq!(lab.status(&id), "cleaned");
    git(&f.repo, &["branch", "-D", "topic-soft"]);

    // Restore recreates `refs/heads/topic-soft` at the exact SHA.
    let restored = lab.ok(&["object", "restore", &id, "-o", "json"]);
    let rv = restored.json();
    assert_eq!(rv["restored"]["id"], id, "{rv}");
    assert_eq!(rv["restored"]["backup_ref"], backup_ref, "{rv}");
    assert_eq!(
        git(&f.repo, &["rev-parse", "refs/heads/topic-soft"]),
        tip,
        "restored branch must point to exact original SHA"
    );
    assert_eq!(lab.status(&id), "active");

    // Second restore refuses because the object is already active (not cleaned/held).
    let second = lab.run(&["object", "restore", &id, "-o", "json"]);
    second.assert_code(3, "BROT301");

    // Re-cleaning the previously restored branch with `--mode hard` must NOT
    // fall back to the earlier `backup-ref` clean's backup ref on restore.
    let re_hard = lab.ok(&["object", "clean", &id, "--mode", "hard", "-o", "json"]);
    assert_eq!(re_hard.json()["clean"]["objects"][0]["outcome"], "cleaned");
    let re_restore = lab.run(&["object", "restore", &id, "-o", "json"]);
    re_restore.assert_code(3, "BROT301");

    // `--mode hard` on a local branch deletes without creating a backup ref,
    // classifies as `soft-risk`, and cannot be restored (`BROT301`).
    git(&f.repo, &["branch", "topic-hard", "main"]);
    let hard_id = lab.register("topic-hard", "branch", &["--repo", repo_s]);
    let hard_n = p05::num(&hard_id);
    let hard_dry = lab.ok(&[
        "object",
        "clean",
        &hard_id,
        "--mode",
        "hard",
        "--dry-run",
        "-o",
        "json",
    ]);
    let hdv = hard_dry.json();
    assert_eq!(hdv["clean"]["objects"][0]["plan"]["mode"], "hard", "{hdv}");
    assert_eq!(
        hdv["clean"]["objects"][0]["plan"]["risk_class"], "soft-risk",
        "{hdv}"
    );
    assert!(
        hdv["clean"]["objects"][0]["plan"]["backup_refs"].is_null(),
        "{hdv}"
    );
    let hard_clean = lab.ok(&["object", "clean", &hard_id, "--mode", "hard", "-o", "json"]);
    assert_eq!(
        hard_clean.json()["clean"]["objects"][0]["outcome"],
        "cleaned"
    );
    let no_backup = support::repo::git_cmd(&f.repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/brot/backup/{hard_n}/1"),
        ])
        .status()
        .unwrap();
    assert!(
        !no_backup.success(),
        "hard delete must not write backup ref"
    );
    let hard_restore = lab.run(&["object", "restore", &hard_id, "-o", "json"]);
    hard_restore.assert_code(3, "BROT301");
}

/// P23-TS04 + P27-TS02: PR `close` mode gates open PRs behind `BROT504:pr-open`
/// (`soft-risk`), and when explicitly overridden closes the PR without
/// `--delete-branch` and records the preserved remote head branch in
/// plan/outcome JSON and action_log.
#[test]
fn p23_ts04_pr_close_mode_preserves_head_branch() {
    let lab = Lab::new("p23-ts04-pr");
    let logs = support::temp_dir("p23-ts04-logs");
    let url = "https://github.com/example/repo/pull/42";
    let id = lab.register(url, "pr", &[]);

    // Invalid `--mode hard` on a PR fails with BROT201 before any network call.
    let bad = lab.run(&[
        "object",
        "clean",
        &id,
        "--mode",
        "hard",
        "--dry-run",
        "-o",
        "json",
    ]);
    bad.assert_code(2, "BROT201");

    // Dry-run of an open PR WITHOUT override exits 5 (`BROT504:pr-open`),
    // reports mode `close`, risk `soft-risk`, `preserved_branch`, and makes one
    // `gh pr view` call (zero `gh pr close` calls).
    let dry_refused_log = logs.join("dry-refused.log");
    let dry_refused = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--mode",
            "close",
            "--dry-run",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/keep-remote-branch",
        &dry_refused_log,
    );
    assert_eq!(dry_refused.code, Some(5), "{}", dry_refused.text());
    let drv = dry_refused.json();
    let obj = &drv["clean"]["objects"][0];
    assert_eq!(obj["code"], "BROT504", "{drv}");
    assert_eq!(obj["risk_class"], "soft-risk", "{drv}");
    let plan = &obj["plan"];
    assert_eq!(plan["mode"], "close", "{drv}");
    assert_eq!(plan["risk_class"], "soft-risk", "{drv}");
    assert_eq!(plan["preserved_branch"], "feat/keep-remote-branch", "{drv}");
    assert_eq!(plan["refusals"][0]["key"], "BROT504:pr-open", "{drv}");
    assert_eq!(plan["refusals"][0]["risk_class"], "soft-risk", "{drv}");
    assert_eq!(plan["refusals"][0]["cleared"], false, "{drv}");
    let dry_calls = p05::stub_calls(&dry_refused_log);
    assert_eq!(
        dry_calls.len(),
        1,
        "dry-run must share one gh pr view read between check and plan: {dry_calls:?}"
    );
    assert_eq!(dry_calls[0].args.get(1).map(String::as_str), Some("view"));

    // Real clean of an open PR WITHOUT override refuses `BROT504:pr-open`,
    // never calls `gh pr close`, and leaves the object `active`.
    let refused_log = logs.join("refused.log");
    let refused = run_with_stub_gh(
        &lab,
        &["object", "clean", &id, "--mode", "close", "-o", "json"],
        "OPEN",
        "feat/keep-remote-branch",
        &refused_log,
    );
    refused.assert_code(5, "BROT504:pr-open");
    assert_eq!(lab.status(&id), "active");
    assert!(
        p05::stub_calls(&refused_log)
            .iter()
            .all(|c| c.args.get(1).map(String::as_str) != Some("close")),
        "refused open PR must never call gh pr close"
    );

    // Dry-run WITH explicit `--override BROT504:pr-open` exits 0, clears the
    // refusal, keeps `risk_class == "soft-risk"`, and shows `preserved_branch`.
    let dry_log = logs.join("dry.log");
    let dry = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--mode",
            "close",
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "abandoning superseded PR",
            "--dry-run",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/keep-remote-branch",
        &dry_log,
    );
    assert_eq!(dry.code, Some(0), "{}", dry.text());
    let dv = dry.json();
    let plan = &dv["clean"]["objects"][0]["plan"];
    assert_eq!(plan["mode"], "close", "{dv}");
    assert_eq!(plan["risk_class"], "soft-risk", "{dv}");
    assert_eq!(plan["preserved_branch"], "feat/keep-remote-branch", "{dv}");
    assert_eq!(plan["refusals"][0]["key"], "BROT504:pr-open", "{dv}");
    assert_eq!(plan["refusals"][0]["cleared"], true, "{dv}");
    let dry_override_calls = p05::stub_calls(&dry_log);
    assert_eq!(
        dry_override_calls.len(),
        1,
        "overridden dry-run must make one gh pr view call: {dry_override_calls:?}"
    );

    // Real clean WITH explicit override closes the PR without `--delete-branch`
    // and logs both `preserved_branch` and the `override` action.
    let clean_log = logs.join("clean.log");
    let cleaned = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--mode",
            "close",
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "abandoning superseded PR",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/keep-remote-branch",
        &clean_log,
    );
    assert_eq!(cleaned.code, Some(0), "{}", cleaned.text());
    let cv = cleaned.json();
    assert_eq!(cv["clean"]["objects"][0]["outcome"], "cleaned", "{cv}");
    assert_eq!(cv["clean"]["objects"][0]["risk_class"], "soft-risk", "{cv}");
    assert_eq!(cv["clean"]["objects"][0]["plan"]["mode"], "close", "{cv}");
    assert_eq!(
        cv["clean"]["objects"][0]["plan"]["preserved_branch"], "feat/keep-remote-branch",
        "{cv}"
    );
    assert_eq!(lab.status(&id), "cleaned");

    // Verify stub `gh pr close` never passed `--delete-branch` or `-d`.
    let gh_calls = p05::stub_calls(&clean_log);
    let close_call = gh_calls
        .iter()
        .find(|c| {
            c.args.first().map(String::as_str) == Some("pr")
                && c.args.get(1).map(String::as_str) == Some("close")
        })
        .expect("gh pr close must be called");
    assert!(
        close_call
            .args
            .iter()
            .all(|a| a != "--delete-branch" && a != "-d"),
        "gh pr close must preserve remote branch: {:?}",
        close_call.args
    );

    // Verify `action_log` recorded `preserved_branch` and `override`.
    let clean_actions = lab.actions("clean");
    assert!(
        clean_actions
            .iter()
            .any(|a| a["preserved_branch"] == "feat/keep-remote-branch"),
        "action_log must record preserved_branch: {clean_actions:?}"
    );
    let override_actions = lab.actions("override");
    assert!(
        override_actions
            .iter()
            .any(|a| a["cleared"] == serde_json::json!(["BROT504:pr-open"])),
        "action_log must record BROT504:pr-open override: {override_actions:?}"
    );
}

/// P27-TS02: merged and closed PRs clean as `low` risk (`MarkOnly`, zero
/// `gh pr close` calls) without overrides, while under `auto-low-risk` an open
/// PR remains `soft-risk` even when overridden and still requires user
/// confirmation (`--on-behalf-of user --yes`).
#[test]
fn p27_ts02_pr_open_gate_merged_closed_and_auto_low_risk() {
    let lab = Lab::new("p27-ts02-pr");
    let logs = support::temp_dir("p27-ts02-logs");
    write_user_config(&lab, "[clean]\npolicy = \"auto-low-risk\"\n");

    // 1. Merged PR: low risk, MarkOnly, cleans autonomously under auto-low-risk.
    let merged_id = lab.register("https://github.com/example/repo/pull/101", "pr", &[]);
    let merged_dry_log = logs.join("merged-dry.log");
    let merged_dry = run_with_stub_gh(
        &lab,
        &["object", "clean", &merged_id, "--dry-run", "-o", "json"],
        "MERGED",
        "feat/merged",
        &merged_dry_log,
    );
    assert_eq!(merged_dry.code, Some(0), "{}", merged_dry.text());
    let mdv = merged_dry.json();
    let mplan = &mdv["clean"]["objects"][0]["plan"];
    assert_eq!(mplan["mode"], "close", "{mdv}");
    assert_eq!(mplan["risk_class"], "low", "{mdv}");
    assert_eq!(
        mplan["effects"],
        serde_json::json!([{ "effect": "MarkOnly" }]),
        "{mdv}"
    );
    assert!(mplan["preserved_branch"].is_null(), "{mdv}");
    assert!(mplan["refusals"].is_null(), "{mdv}");
    assert_eq!(p05::stub_calls(&merged_dry_log).len(), 1);

    let merged_clean_log = logs.join("merged-clean.log");
    let merged_clean = run_with_stub_gh(
        &lab,
        &["object", "clean", &merged_id, "-o", "json"],
        "MERGED",
        "feat/merged",
        &merged_clean_log,
    );
    assert_eq!(merged_clean.code, Some(0), "{}", merged_clean.text());
    assert_eq!(
        merged_clean.json()["clean"]["objects"][0]["outcome"],
        "cleaned"
    );
    assert_eq!(lab.status(&merged_id), "cleaned");
    assert!(
        p05::stub_calls(&merged_clean_log)
            .iter()
            .all(|c| c.args.get(1).map(String::as_str) == Some("view")),
        "merged PR clean must never call gh pr close"
    );

    // 2. Closed PR: low risk, MarkOnly, cleans autonomously without override.
    let closed_id = lab.register("https://github.com/example/repo/pull/102", "pr", &[]);
    let closed_clean_log = logs.join("closed-clean.log");
    let closed_clean = run_with_stub_gh(
        &lab,
        &["object", "clean", &closed_id, "-o", "json"],
        "CLOSED",
        "feat/closed",
        &closed_clean_log,
    );
    assert_eq!(closed_clean.code, Some(0), "{}", closed_clean.text());
    let ccv = closed_clean.json();
    assert_eq!(ccv["clean"]["objects"][0]["outcome"], "cleaned", "{ccv}");
    assert_eq!(ccv["clean"]["objects"][0]["risk_class"], "low", "{ccv}");
    assert_eq!(lab.status(&closed_id), "cleaned");
    assert!(
        p05::stub_calls(&closed_clean_log)
            .iter()
            .all(|c| c.args.get(1).map(String::as_str) == Some("view")),
        "closed PR clean must never call gh pr close"
    );

    // 3. Open PR under `auto-low-risk`:
    //    - without override -> BROT504 (exit 5)
    //    - with override only (no user approval) -> BROT205 (exit 2), still soft-risk
    //    - with override + `--on-behalf-of user --yes` -> closes PR preserving branch
    let open_id = lab.register("https://github.com/example/repo/pull/103", "pr", &[]);
    let open_no_ov_log = logs.join("open-no-ov.log");
    let open_no_ov = run_with_stub_gh(
        &lab,
        &["object", "clean", &open_id, "-o", "json"],
        "OPEN",
        "feat/live",
        &open_no_ov_log,
    );
    open_no_ov.assert_code(5, "BROT504:pr-open");
    assert_eq!(lab.status(&open_id), "active");

    let open_agent_only_log = logs.join("open-agent-only.log");
    let open_agent_only = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &open_id,
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "stale draft",
            "--yes",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/live",
        &open_agent_only_log,
    );
    open_agent_only.assert_code(2, "BROT205");
    assert_eq!(lab.status(&open_id), "active");
    assert!(
        p05::stub_calls(&open_agent_only_log)
            .iter()
            .all(|c| c.args.get(1).map(String::as_str) != Some("close")),
        "policy-refused open PR must never call gh pr close"
    );

    // Q3.B: `--on-behalf-of user --yes` without `--expect-plan` is refused BROT205.
    let open_obo_only_log = logs.join("open-obo-only.log");
    let open_obo_only = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &open_id,
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "user confirmed closing stale draft",
            "--on-behalf-of",
            "user",
            "--yes",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/live",
        &open_obo_only_log,
    );
    open_obo_only.assert_code(2, "BROT205");
    assert_eq!(lab.status(&open_id), "active");

    // Q3.B: preview `--dry-run`, obtain `plan_fingerprint`, then `--expect-plan <fp> --yes` succeeds!
    let open_dry_log = logs.join("open-dry.log");
    let open_dry = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &open_id,
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "user confirmed closing stale draft",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/live",
        &open_dry_log,
    );
    assert_eq!(open_dry.code, Some(0), "{}", open_dry.text());
    let fp_open = serde_json::from_str::<serde_json::Value>(&open_dry.stdout).unwrap()["clean"]
        ["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();

    let open_approved_log = logs.join("open-approved.log");
    let open_approved = run_with_stub_gh(
        &lab,
        &[
            "object",
            "clean",
            &open_id,
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "user confirmed closing stale draft",
            "--on-behalf-of",
            "user",
            "--expect-plan",
            &fp_open,
            "--yes",
            "-o",
            "json",
        ],
        "OPEN",
        "feat/live",
        &open_approved_log,
    );
    assert_eq!(open_approved.code, Some(0), "{}", open_approved.text());
    assert_eq!(lab.status(&open_id), "cleaned");
    assert!(
        p05::stub_calls(&open_approved_log)
            .iter()
            .any(|c| c.args.get(1).map(String::as_str) == Some("close")),
        "approved overridden open PR must call gh pr close"
    );
}

mod slow {
    use super::*;

    /// P23-TS02: Worktree `archive` captures HEAD backup ref, staged & unstaged
    /// diff patches, and untracked files (regular, executable, symlink) into the
    /// brot-managed archive bundle inside the central quarantine area; removes the
    /// worktree; refuses `BROT507` when target path is occupied; and `brot object
    /// restore <id>` recreates the worktree and reapplies archived state cleanly.
    #[test]
    #[ignore = "slow: real git worktree archive and restore"]
    fn p23_ts02_worktree_archive_and_restore_round_trip() {
        let f = init_repo("p23-ts02-wt");
        let lab = Lab::new("p23-ts02-lab");
        let wt = f.repo.parent().unwrap().join("repo-wt-archive");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-archive",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::write(wt.join("committed.txt"), "committed\n").unwrap();
        git(&wt, &["add", "committed.txt"]);
        git(&wt, &["commit", "-q", "-m", "feat commit"]);
        git(&wt, &["push", "-q", "-u", "origin", "feat-archive"]);
        git(
            &f.repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "merge feat-archive",
                "feat-archive",
            ],
        );
        git(&f.repo, &["push", "-q", "origin", "main"]);
        let head = git(&wt, &["rev-parse", "HEAD"]);

        // Create dirty state: staged edit + staged new file + unstaged edit +
        // untracked regular file + untracked executable script + untracked symlink.
        std::fs::write(wt.join("staged.txt"), "staged modification\n").unwrap();
        std::fs::write(wt.join("added_staged.txt"), "brand new staged file\n").unwrap();
        git(&wt, &["add", "staged.txt", "added_staged.txt"]);
        std::fs::write(wt.join("base.txt"), "unstaged modification\n").unwrap();
        std::fs::create_dir_all(wt.join("notes/sub")).unwrap();
        std::fs::write(wt.join("notes/sub/todo.txt"), "remember this\n").unwrap();
        let script = wt.join("run.sh");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("notes/sub/todo.txt", wt.join("todo-link")).unwrap();

        let id = lab.register_path(&wt, "worktree");
        let n = p05::num(&id);
        let backup_ref = format!("refs/brot/backup/{n}/1");

        // Dry-run plans archive + backup ref + remove and makes no changes.
        let dry = lab.ok(&[
            "object",
            "clean",
            &id,
            "--mode",
            "archive",
            "--force-agent",
            "--override",
            "BROT504:dirty-tree",
            "--reason",
            "archive dirty wip",
            "--dry-run",
            "-o",
            "json",
        ]);
        let dv = dry.json();
        let plan = &dv["clean"]["objects"][0]["plan"];
        assert_eq!(plan["mode"], "archive", "{dv}");
        assert_eq!(
            plan["restore_command"],
            format!("brot object restore {id}"),
            "{dv}"
        );
        let effects: Vec<&str> = plan["effects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["effect"].as_str().unwrap())
            .collect();
        assert_eq!(
            effects,
            ["GitBackupRefs", "GitWorktreeArchive", "GitWorktreeRemove"],
            "{plan}"
        );
        assert!(wt.is_dir(), "dry-run must leave worktree on disk");

        // Real clean archives into central quarantine and removes the worktree.
        let cleaned = lab.ok(&[
            "object",
            "clean",
            &id,
            "--mode",
            "archive",
            "--force-agent",
            "--override",
            "BROT504:dirty-tree",
            "--reason",
            "archive dirty wip",
            "-o",
            "json",
        ]);
        let cv = cleaned.json();
        assert_eq!(cv["clean"]["objects"][0]["outcome"], "quarantined", "{cv}");
        assert_eq!(lab.status(&id), "quarantined");
        assert!(!wt.exists(), "worktree directory must be removed");
        assert_eq!(
            git(&f.repo, &["rev-parse", &backup_ref]),
            head,
            "HEAD backup ref must exist"
        );
        let qpath = PathBuf::from(lab.q(&id, "quarantine_path").expect("quarantine row"));
        assert!(
            qpath.join("manifest.json").is_file(),
            "manifest missing in {qpath:?}"
        );
        assert!(qpath.join("staged.patch").is_file(), "staged.patch missing");
        assert!(
            qpath.join("unstaged.patch").is_file(),
            "unstaged.patch missing"
        );
        assert!(
            qpath.join("untracked/notes/sub/todo.txt").is_file(),
            "untracked file missing"
        );

        // Occupancy refusal: creating a file at original worktree path causes BROT507.
        std::fs::write(&wt, "occupier\n").unwrap();
        let occupied = lab.run(&["object", "restore", &id, "-o", "json"]);
        occupied.assert_code(5, "BROT507");
        assert_eq!(lab.status(&id), "quarantined");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
        std::fs::remove_file(&wt).unwrap();

        // Restore recreates worktree at exact original path and reapplies all state.
        let restored = lab.ok(&["object", "restore", &id, "-o", "json"]);
        let rv = restored.json();
        assert_eq!(rv["restored"]["id"], id, "{rv}");
        assert_eq!(lab.status(&id), "active");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("restored"));
        assert!(wt.is_dir(), "restored worktree must exist");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            git(&wt, &["symbolic-ref", "HEAD"]),
            "refs/heads/feat-archive"
        );
        // Verify staged changes were reapplied to the index.
        let cached = git(&wt, &["diff", "--cached", "--name-status"]);
        assert!(cached.contains("M\tstaged.txt"), "cached:\n{cached}");
        assert!(cached.contains("A\tadded_staged.txt"), "cached:\n{cached}");
        assert_eq!(
            std::fs::read_to_string(wt.join("staged.txt")).unwrap(),
            "staged modification\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("added_staged.txt")).unwrap(),
            "brand new staged file\n"
        );
        // Verify unstaged change was reapplied to working tree (not index).
        let unstaged = git(&wt, &["diff", "--name-status"]);
        assert!(unstaged.contains("M\tbase.txt"), "unstaged:\n{unstaged}");
        assert_eq!(
            std::fs::read_to_string(wt.join("base.txt")).unwrap(),
            "unstaged modification\n"
        );
        // Verify untracked files, executable bit, and symlink.
        assert_eq!(
            std::fs::read_to_string(wt.join("notes/sub/todo.txt")).unwrap(),
            "remember this\n"
        );
        let script_meta = std::fs::symlink_metadata(wt.join("run.sh")).unwrap();
        assert_eq!(script_meta.permissions().mode() & 0o111, 0o111);
        let link_target = std::fs::read_link(wt.join("todo-link")).unwrap();
        assert_eq!(link_target, PathBuf::from("notes/sub/todo.txt"));
        // Archive bundle cleaned up on disk after restore.
        assert!(
            !qpath.exists(),
            "archive payload should be removed after restore"
        );

        // Also verify `[delete.mode-by-type] worktree = "archive"` on a clean worktree
        // classifies as `low` risk and archives+restores without overrides.
        let wt2 = f.repo.parent().unwrap().join("repo-wt-clean");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-clean",
                wt2.to_str().unwrap(),
            ],
        );
        git(&wt2, &["push", "-q", "-u", "origin", "feat-clean"]);
        let id2 = lab.register_path(&wt2, "worktree");
        write_user_config(&lab, "[delete.mode-by-type]\nworktree = \"archive\"\n");
        let dry2 = lab.ok(&["object", "clean", &id2, "--dry-run", "-o", "json"]);
        let dv2 = dry2.json();
        assert_eq!(
            dv2["clean"]["objects"][0]["plan"]["mode"], "archive",
            "{dv2}"
        );
        assert_eq!(
            dv2["clean"]["objects"][0]["plan"]["risk_class"], "low",
            "{dv2}"
        );
        let clean2 = lab.ok(&["object", "clean", &id2, "-o", "json"]);
        assert_eq!(
            clean2.json()["clean"]["objects"][0]["outcome"],
            "quarantined"
        );
        assert!(!wt2.exists());
        lab.ok(&["object", "restore", &id2, "-o", "json"]);
        assert!(wt2.is_dir());

        // Finally, `--mode hard` removes the worktree without backup ref or archive.
        let wt3 = f.repo.parent().unwrap().join("repo-wt-hard");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-hard",
                wt3.to_str().unwrap(),
            ],
        );
        git(&wt3, &["push", "-q", "-u", "origin", "feat-hard"]);
        let id3 = lab.register_path(&wt3, "worktree");
        let n3 = p05::num(&id3);
        let hard_out = lab.ok(&["object", "clean", &id3, "--mode", "hard", "-o", "json"]);
        let hv = hard_out.json();
        assert_eq!(hv["clean"]["objects"][0]["outcome"], "cleaned", "{hv}");
        assert_eq!(hv["clean"]["objects"][0]["plan"]["mode"], "hard", "{hv}");
        assert_eq!(
            hv["clean"]["objects"][0]["plan"]["risk_class"], "soft-risk",
            "{hv}"
        );
        assert!(!wt3.exists());
        let no_ref = support::repo::git_cmd(&f.repo)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/brot/backup/{n3}/1"),
            ])
            .status()
            .unwrap();
        assert!(
            !no_ref.success(),
            "hard worktree clean must not write backup ref"
        );
        let restore3 = lab.run(&["object", "restore", &id3, "-o", "json"]);
        restore3.assert_code(3, "BROT301");
    }
}
