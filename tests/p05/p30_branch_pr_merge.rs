//! P30-TS04: end-to-end tests of deterministic GitHub PR merge auto-check for
//! local branches, through the real `brot` binary, real `git`, and the logging
//! `gh` stub (`tests/fixtures/bin/gh`). Zero real network calls.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::path::{Path, PathBuf};

use serde_json::json;

use p05::{Lab, Out, StubCall};
use support::repo::Repo;

struct Logs {
    _dir: support::TempDirGuard,
    git: PathBuf,
    gh: PathBuf,
}

pub(super) struct GhLog {
    _dir: support::TempDirGuard,
    path: PathBuf,
}

impl std::ops::Deref for GhLog {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for GhLog {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

pub(super) fn run_with_gh_stub(
    lab: &Lab,
    args: &[&str],
    extra_env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> (Out, GhLog) {
    let dir = support::temp_dir("p30-gh-log");
    let gh_log = dir.join("gh.log");
    let path = p05::path_with(&p05::gh_stub_bin());
    let mut envs: Vec<(&str, &str)> = vec![
        ("PATH", path.to_str().unwrap()),
        ("STUB_GH_LOG", gh_log.to_str().unwrap()),
    ];
    envs.extend_from_slice(extra_env);
    let mut cmd = lab.cmd(args, &envs);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = cmd.output().unwrap();
    let out = Out {
        code: output.status.code(),
        signal: std::os::unix::process::ExitStatusExt::signal(&output.status),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    (
        out,
        GhLog {
            _dir: dir,
            path: gh_log,
        },
    )
}

fn run_with_stubs(
    lab: &Lab,
    args: &[&str],
    extra_env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> (Out, Logs) {
    let dir = support::temp_dir("p30-logs");
    let logs = Logs {
        git: dir.join("git.log"),
        gh: dir.join("gh.log"),
        _dir: dir,
    };
    let path = p05::path_with(&p05::stub_bin());
    let real_git = p05::real_git();
    let mut envs: Vec<(&str, &str)> = vec![
        ("PATH", path.to_str().unwrap()),
        ("STUB_GIT_LOG", logs.git.to_str().unwrap()),
        ("STUB_GIT_REAL", &real_git),
        ("STUB_GH_LOG", logs.gh.to_str().unwrap()),
    ];
    envs.extend_from_slice(extra_env);
    let mut cmd = lab.cmd(args, &envs);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = cmd.output().unwrap();
    let out = Out {
        code: output.status.code(),
        signal: std::os::unix::process::ExitStatusExt::signal(&output.status),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    (out, logs)
}

fn assert_no_network_git(calls: &[StubCall]) {
    const NETWORK_GIT: [&str; 6] = ["fetch", "push", "pull", "ls-remote", "clone", "archive"];
    for c in calls {
        let cmd = c.command();
        if cmd.first() == Some(&"--version") {
            continue;
        }
        assert!(
            !cmd.first().is_some_and(|v| NETWORK_GIT.contains(v)),
            "unexpected network git call: {:?}",
            c.args
        );
        assert_eq!(
            c.var("GIT_NO_LAZY_FETCH"),
            Some("1"),
            "missing GIT_NO_LAZY_FETCH=1: {:?}",
            c.args
        );
    }
}

fn repo_with_github_origin(label: &str, url: &str) -> (Repo, String) {
    const PLACEHOLDER: &str = "__BROT_P30_ORIGIN__";
    let template = support::acquire_template_dir("p30-gh-origin-v1", |staging| {
        let repo_dir = staging.join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        support::repo::git(&repo_dir, &["init", "-q", "-b", "main"]);
        std::fs::write(repo_dir.join("README"), "init\n").unwrap();
        support::repo::git(&repo_dir, &["add", "--", "README"]);
        support::repo::git(&repo_dir, &["commit", "-q", "-m", "init"]);
        support::repo::git(&repo_dir, &["remote", "add", "origin", PLACEHOLDER]);
        support::repo::git(&repo_dir, &["switch", "-q", "-c", "feat/squash"]);
        std::fs::write(repo_dir.join("feature.txt"), "work\n").unwrap();
        support::repo::git(&repo_dir, &["add", "--", "feature.txt"]);
        support::repo::git(&repo_dir, &["commit", "-q", "-m", "feature work"]);
        let tip = support::repo::git(&repo_dir, &["rev-parse", "HEAD"]);
        support::repo::git(&repo_dir, &["switch", "-q", "main"]);
        std::fs::write(staging.join("tip.txt"), tip).unwrap();
    });
    let root = support::temp_dir(label);
    let path = root.join("repo");
    support::copy_dir_all(&template.join("repo"), &path);
    support::retarget_git_config_placeholder(&path.join(".git/config"), PLACEHOLDER, url);
    let tip = std::fs::read_to_string(template.join("tip.txt"))
        .unwrap()
        .trim()
        .to_owned();
    (Repo::at_guarded(root, &path), tip)
}

#[test]
fn p30_ts04_squash_merged_exact_sha_passes_dry_run_and_cleans_with_note() {
    let lab = Lab::new("p30-squash");
    let (repo, tip) = repo_with_github_origin("p30-squash-repo", "https://github.com/o/r.git");
    let repo_s = repo.path.to_str().unwrap();
    let id = lab.register("feat/squash", "branch", &["--repo", repo_s]);

    let pr_json = json!([{
        "number": 42,
        "url": "https://github.com/o/r/pull/42",
        "state": "MERGED",
        "headRefOid": tip,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    // Dry run (table + JSON): passes, shows note, makes 1 `gh pr list` call, no git fetch/push.
    let (out, logs) = run_with_stubs(
        &lab,
        &["object", "clean", &id, "--dry-run"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(out.code, Some(0), "{}", out.text());
    assert!(
        out.stdout
            .contains("note: merged via PR #42 (https://github.com/o/r/pull/42)"),
        "expected PR merge note in dry-run table:\n{}",
        out.text()
    );
    assert!(out.stdout.contains("risk: low"), "{}", out.text());
    assert_no_network_git(&p05::stub_calls(&logs.git));
    let gh_calls = p05::stub_calls(&logs.gh);
    assert_eq!(
        gh_calls.len(),
        1,
        "dry-run should call gh once: {gh_calls:?}"
    );
    assert_eq!(
        gh_calls[0].args,
        [
            "pr",
            "list",
            "--repo",
            "o/r",
            "--head",
            "feat/squash",
            "--state",
            "all",
            "--json",
            "number,url,state,headRefOid,mergedAt,isCrossRepository,headRepositoryOwner",
            "--limit",
            "101",
        ]
    );

    let (json_out, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run", "-o", "json"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(json_out.code, Some(0), "{}", json_out.text());
    let doc = json_out.json();
    assert_eq!(doc["clean"]["objects"][0]["risk_class"], "low");
    assert_eq!(
        doc["clean"]["objects"][0]["plan"]["notes"],
        json!(["merged via PR #42 (https://github.com/o/r/pull/42)"])
    );

    // Real clean: deletes branch with backup ref, marks cleaned, surfaces note.
    let (clean_out, clean_logs) = run_with_stubs(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(clean_out.code, Some(0), "{}", clean_out.text());
    assert!(
        clean_out
            .stdout
            .contains("note: merged via PR #42 (https://github.com/o/r/pull/42)"),
        "{}",
        clean_out.text()
    );
    assert_no_network_git(&p05::stub_calls(&clean_logs.git));
    assert_eq!(lab.status(&id), "cleaned");
    assert!(
        repo.git(&["branch", "--list", "feat/squash"]).is_empty(),
        "local branch should be deleted"
    );
    assert_eq!(
        repo.git(&["rev-parse", "refs/brot/backup/1/1"]),
        tip,
        "backup ref should point to deleted branch tip"
    );
}

#[test]
fn p30_ts04_local_ancestor_of_merged_pr_head_passes() {
    let lab = Lab::new("p30-ancestor");
    let repo = Repo::init("p30-ancestor-repo");
    repo.git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
    repo.git(&["switch", "-q", "-c", "feat/behind"]);
    let first = repo.commit("a.txt", "a\n", "first");
    let second = repo.commit("b.txt", "b\n", "second");
    // Move local branch back to `first`, while `second` still exists in the object store.
    repo.git(&["branch", "-f", "feat/behind-copy", &second]);
    repo.git(&["reset", "--hard", &first]);
    repo.git(&["switch", "-q", "main"]);
    let id = lab.register(
        "feat/behind",
        "branch",
        &["--repo", repo.path.to_str().unwrap()],
    );

    let pr_json = json!([{
        "number": 77,
        "url": "https://github.com/o/r/pull/77",
        "state": "MERGED",
        "headRefOid": second,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    let (status, _) = run_with_gh_stub(
        &lab,
        &["status", "--explain", &id, "--json"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        Some(&repo.path),
    );
    assert_eq!(status.code, Some(0), "{}", status.text());
    let item = &status.json()["items"][0];
    assert_eq!(item["bucket"], "not-finished", "{item}");
    assert_eq!(item["deciding_check"]["code"], "K202", "{item}");
    let (out, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(out.code, Some(0), "{}", out.text());
    assert!(
        out.stdout
            .contains("note: merged via PR #77 (https://github.com/o/r/pull/77)"),
        "{}",
        out.text()
    );
}

#[test]
fn targeted_clean_refuses_default_even_when_it_is_merged_and_free() {
    let lab = Lab::new("default-guard");
    let repo = Repo::init("default-guard");
    repo.git(&["switch", "-q", "-c", "other"]);
    let id = lab.register("main", "branch", &["--repo", repo.path.to_str().unwrap()]);
    for action in ["--dry-run", "--yes"] {
        let (out, _) = run_with_gh_stub(&lab, &["object", "clean", &id, action], &[], None);
        out.assert_code(5, "BROT504:default-branch");
    }
    assert!(!repo.git(&["branch", "--list", "main"]).is_empty());
}

#[test]
fn p30_ts04_post_merge_extra_commit_refuses_naming_both_shas_and_pr_url() {
    let lab = Lab::new("p30-extra-commit");
    let (repo, merged_sha) =
        repo_with_github_origin("p30-extra-repo", "ssh://git@github.com/o/r.git");
    // Add an extra local commit AFTER the PR was merged.
    repo.git(&["switch", "-q", "feat/squash"]);
    let local_sha = repo.commit("extra.txt", "extra work\n", "extra local commit");
    repo.git(&["switch", "-q", "main"]);
    let id = lab.register(
        "feat/squash",
        "branch",
        &["--repo", repo.path.to_str().unwrap()],
    );

    let pr_url = "https://github.com/o/r/pull/42";
    let pr_json = json!([{
        "number": 42,
        "url": pr_url,
        "state": "MERGED",
        "headRefOid": merged_sha,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    let (out, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    out.assert_code(5, "BROT504:unmerged");
    let combined = format!("{}\n{}", out.stdout, out.stderr);
    assert!(
        combined.contains(&local_sha),
        "must name local SHA {local_sha}:\n{combined}"
    );
    assert!(
        combined.contains(&merged_sha),
        "must name merged PR SHA {merged_sha}:\n{combined}"
    );
    assert!(
        combined.contains(pr_url),
        "must name PR URL {pr_url}:\n{combined}"
    );
    assert!(
        !repo.git(&["branch", "--list", "feat/squash"]).is_empty(),
        "branch must survive refusal"
    );
}

#[test]
fn p30_ts04_open_and_closed_unmerged_prs_still_refuse() {
    let lab = Lab::new("p30-not-merged");
    let (repo, tip) = repo_with_github_origin("p30-not-merged-repo", "https://github.com/o/r");
    let id = lab.register(
        "feat/squash",
        "branch",
        &["--repo", repo.path.to_str().unwrap()],
    );

    for (state, expected) in [("OPEN", "BROT504:pr-open"), ("CLOSED", "BROT504:unmerged")] {
        let pr_json = json!([{
            "number": 99,
            "url": "https://github.com/o/r/pull/99",
            "state": state,
            "headRefOid": tip,
            "mergedAt": null,
            "isCrossRepository": false
        }])
        .to_string();
        let (out, _) = run_with_gh_stub(
            &lab,
            &["object", "clean", &id, "--dry-run"],
            &[("STUB_GH_PR_LIST", &pr_json)],
            None,
        );
        out.assert_code(5, expected);
    }
}

#[test]
fn p30_ts04_offline_and_unauthenticated_gh_fail_safe_and_allow_override() {
    let lab = Lab::new("p30-offline");
    let (repo, _tip) = repo_with_github_origin("p30-offline-repo", "https://github.com/o/r.git");
    let id = lab.register(
        "feat/squash",
        "branch",
        &["--repo", repo.path.to_str().unwrap()],
    );

    // Offline network error -> fails SAFE with BROT504:unmerged + clear hint (not exit 1 crash).
    let (offline, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run"],
        &[
            ("STUB_GH_EXIT", "1"),
            ("STUB_GH_STDERR", "error connecting to api.github.com"),
        ],
        None,
    );
    offline.assert_code(5, "BROT504:unmerged");
    assert!(
        offline.stdout.contains("api.github.com")
            || offline.stderr.contains("api.github.com")
            || offline.stdout.contains("GitHub PR merge check"),
        "expected clear offline hint:\n{}",
        offline.text()
    );

    // Unauthenticated gh -> fails SAFE with BROT504:unmerged + auth hint.
    let (unauth, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run"],
        &[
            ("STUB_GH_EXIT", "4"),
            (
                "STUB_GH_STDERR",
                "To get started, please run: gh auth login",
            ),
        ],
        None,
    );
    unauth.assert_code(5, "BROT504:unmerged");
    assert!(
        unauth.stdout.contains("gh auth login") || unauth.stderr.contains("gh auth login"),
        "expected gh auth login hint:\n{}",
        unauth.text()
    );

    // Explicit override still succeeds even while offline.
    let (overridden, _) = run_with_gh_stub(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--force-agent",
            "--override",
            "BROT504:unmerged",
            "--reason",
            "verified merged offline",
            "--yes",
        ],
        &[
            ("STUB_GH_EXIT", "1"),
            ("STUB_GH_STDERR", "error connecting to api.github.com"),
        ],
        None,
    );
    assert_eq!(overridden.code, Some(0), "{}", overridden.text());
    assert_eq!(lab.status(&id), "cleaned");
}

#[test]
fn p30_ts04_missing_gh_binary_fails_safe_with_unmerged_refusal() {
    let lab = Lab::new("p30-missing-gh");
    let (repo, _tip) = repo_with_github_origin("p30-missing-gh-repo", "https://github.com/o/r.git");
    let id = lab.register(
        "feat/squash",
        "branch",
        &["--repo", repo.path.to_str().unwrap()],
    );

    // Build a PATH containing only a symlink to `git` and no `gh` binary.
    let bin_dir = support::temp_dir("p30-git-only-bin");
    std::os::unix::fs::symlink(p05::real_git(), bin_dir.join("git")).unwrap();
    let out = lab.run_env(
        &["object", "clean", &id, "--dry-run"],
        &[("PATH", bin_dir.to_str().unwrap())],
    );
    out.assert_code(5, "BROT504:unmerged");
    assert!(
        out.stdout.contains("GitHub PR merge check failed")
            || out.stderr.contains("GitHub PR merge check failed"),
        "expected clear missing-gh hint:\n{}",
        out.text()
    );
}

#[test]
fn p30_ts04_check_pr_merge_never_and_local_merged_make_zero_gh_calls() {
    let lab = Lab::new("p30-zero-gh");
    let (repo, tip) = repo_with_github_origin("p30-zero-gh-repo", "https://github.com/o/r.git");
    let repo_s = repo.path.to_str().unwrap();
    let unmerged_id = lab.register("feat/squash", "branch", &["--repo", repo_s]);

    // Also create a locally merged branch: must pass with ZERO gh calls even under `auto`.
    repo.git(&["branch", "locally-merged", "main"]);
    let merged_id = lab.register("locally-merged", "branch", &["--repo", repo_s]);

    let pr_json = json!([{
        "number": 42,
        "url": "https://github.com/o/r/pull/42",
        "state": "MERGED",
        "headRefOid": tip,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    // 1. Locally merged branch under default `auto`: passes with ZERO gh calls.
    let (out, gh_log) = run_with_gh_stub(
        &lab,
        &["object", "clean", &merged_id, "--dry-run"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(out.code, Some(0), "{}", out.text());
    assert!(
        p05::stub_calls(&gh_log).is_empty(),
        "locally merged branch must make zero gh calls: {:?}",
        p05::stub_calls(&gh_log)
    );

    // 2. Unmerged branch with `[clean] check-pr-merge = "never"`: refuses with ZERO gh calls.
    let user_cfg = lab.sb.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
    std::fs::write(&user_cfg, "[clean]\ncheck-pr-merge = \"never\"\n").unwrap();

    let (never_out, never_gh_log) = run_with_gh_stub(
        &lab,
        &["object", "clean", &unmerged_id, "--dry-run"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    never_out.assert_code(5, "BROT504:unmerged");
    assert!(
        p05::stub_calls(&never_gh_log).is_empty(),
        "check-pr-merge = never must make zero gh calls: {:?}",
        p05::stub_calls(&never_gh_log)
    );
}

#[test]
fn p30_ts04_hook_paths_make_zero_gh_calls() {
    let lab = Lab::new("p30-hook-zero-gh");
    let (repo, _tip) = repo_with_github_origin("p30-hook-repo", "https://github.com/o/r.git");
    // Seed the DB so the hook actually runs and records the branch.
    let _ = lab.ok(&["object", "list"]);

    let dir = support::temp_dir("p30-hook-logs");
    let gh_log = dir.join("gh.log");
    let path = p05::path_with(&p05::gh_stub_bin());
    let payload = json!({
        "session_id": "ses-hook-p30",
        "cwd": repo.path.to_str().unwrap(),
        "tool_name": "Bash",
        "tool_input": { "command": "git checkout -b feat/hook-branch" },
        "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
    })
    .to_string();

    // Actually create the branch first so the recognizer finds it.
    repo.git(&["branch", "feat/hook-branch"]);

    let mut cmd = lab.sb.cmd(&["hook", "claude-code", "post-tool-use"]);
    cmd.env("PATH", &path)
        .env("STUB_GH_LOG", &gh_log)
        .write_stdin(payload);
    cmd.assert().success();

    assert!(
        p05::stub_calls(&gh_log).is_empty(),
        "brot hook must never invoke gh: {:?}",
        p05::stub_calls(&gh_log)
    );
}
