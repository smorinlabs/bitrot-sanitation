//! P31-TS03: end-to-end tests for PR-aware remote branch cleanup (`FR-DEL-7`)
//! with real local bare git remotes (fronted by a zero-network `core.sshCommand`
//! shim so `git remote get-url origin` reports a real `git@github.com:o/r.git`
//! slug while all `ls-remote`/`fetch`/`push` traffic runs real git against the
//! local bare repository) and the logging `gh` stub (`tests/fixtures/bin/gh`).
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::json;

use p05::{Lab, Out, StubCall};
use support::repo::{Repo, git};

struct Logs {
    _dir: support::TempDirGuard,
    git: PathBuf,
    gh: PathBuf,
}

struct GhLog {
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

struct GhRemoteFixture {
    _root: support::TempDirGuard,
    bare: PathBuf,
    repo: Repo,
    ssh_script: PathBuf,
}

impl GhRemoteFixture {
    /// Create a local bare repo + clone whose `origin` URL is
    /// `git@github.com:o/r.git` and whose `core.sshCommand` routes
    /// `git-upload-pack` / `git-receive-pack` directly to `bare` (zero network).
    /// Cloned from an immutable template to avoid 10 git spawns per test.
    fn new(label: &str) -> Self {
        const SSH_PLACEHOLDER: &str = "__BROT_P31_SSH_SHIM__";
        let template = support::acquire_template_dir("p31-gh-remote-v1", |staging| {
            let bare = staging.join("origin.git");
            git(
                staging,
                &["init", "-q", "--bare", "-b", "main", "origin.git"],
            );
            let ssh_script = staging.join("fake-ssh.sh");
            write_ssh_shim(&ssh_script, &bare, None);

            let repo_dir = staging.join("repo");
            git(staging, &["init", "-q", "-b", "main", "repo"]);
            let repo = Repo::at(staging, &repo_dir);
            repo.git(&["config", "user.email", "test@example.invalid"]);
            repo.git(&["config", "user.name", "Test"]);
            let ssh_cmd = support::shell_quote_posix(ssh_script.to_str().unwrap());
            repo.git(&["config", "core.sshCommand", &ssh_cmd]);
            repo.git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
            repo.commit("base.txt", "base\n", "init");
            repo.git(&["push", "-q", "-u", "origin", "main"]);
            repo.git(&["remote", "set-head", "origin", "main"]);
            repo.git(&["config", "core.sshCommand", SSH_PLACEHOLDER]);
        });
        let root = support::temp_dir(label);
        let bare = root.join("origin.git");
        let repo_dir = root.join("repo");
        support::copy_dir_all(&template.join("origin.git"), &bare);
        support::copy_dir_all(&template.join("repo"), &repo_dir);
        let ssh_script = root.join("fake-ssh.sh");
        write_ssh_shim(&ssh_script, &bare, None);
        let ssh_cmd = support::shell_quote_posix(ssh_script.to_str().unwrap());
        support::retarget_git_config_placeholder(
            &repo_dir.join(".git/config"),
            SSH_PLACEHOLDER,
            &ssh_cmd,
        );
        let repo = Repo::at(&root, &repo_dir);
        Self {
            _root: root,
            bare,
            repo,
            ssh_script,
        }
    }

    /// Create and push a feature branch to `origin`, then return to `main`.
    /// Returns the pushed tip commit SHA.
    fn push_branch(&self, branch: &str, file: &str, content: &str) -> String {
        self.repo.git(&["switch", "-q", "-c", branch]);
        let sha = self
            .repo
            .commit(file, content, &format!("work on {branch}"));
        self.repo.git(&["push", "-q", "origin", branch]);
        self.repo.git(&["switch", "-q", "main"]);
        sha
    }

    /// Push a new commit directly onto `bare`'s `refs/heads/<branch>` via a
    /// separate clone so `self.repo` does not know about it.
    fn push_from_other(&self, branch: &str, file: &str, content: &str) -> String {
        let other_dir = self
            ._root
            .join(format!("other-{}", branch.replace('/', "-")));
        if !other_dir.exists() {
            git(
                &self._root,
                &[
                    "clone",
                    "-q",
                    self.bare.to_str().unwrap(),
                    other_dir.to_str().unwrap(),
                ],
            );
            git(
                &other_dir,
                &["config", "user.email", "other@example.invalid"],
            );
            git(&other_dir, &["config", "user.name", "Other"]);
        }
        let other = Repo::at(&self._root, &other_dir);
        other.git(&["fetch", "-q", "origin"]);
        other.git(&["checkout", "-q", "-B", branch, &format!("origin/{branch}")]);
        let sha = other.commit(file, content, "concurrent remote commit");
        other.git(&["push", "-q", "origin", branch]);
        sha
    }

    fn bare_refs(&self) -> String {
        git(
            &self.bare,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }

    fn repo_refs(&self) -> String {
        self.repo
            .git(&["for-each-ref", "--format=%(refname) %(objectname)"])
    }

    fn repo_s(&self) -> &str {
        self.repo.path.to_str().unwrap()
    }
}

/// Write a POSIX shell script acting as `core.sshCommand` that redirects
/// `git-upload-pack` and `git-receive-pack` to `bare`. When `on_receive_hook`
/// is provided, that snippet runs right before `git-receive-pack` (used to
/// simulate a concurrent remote push right between backup/check and leased push).
fn write_ssh_shim(path: &Path, bare: &Path, on_receive_hook: Option<&str>) {
    let bare_s = bare.to_str().unwrap();
    let hook = on_receive_hook.unwrap_or("");
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         cmd=\"\"\n\
         for a in \"$@\"; do cmd=\"$a\"; done\n\
         case \"$cmd\" in\n\
           *git-upload-pack*) exec git-upload-pack '{bare_s}' ;;\n\
           *git-receive-pack*)\n\
             {hook}\n\
             exec git-receive-pack '{bare_s}' ;;\n\
           *) echo \"unexpected ssh cmd: $cmd\" >&2; exit 1 ;;\n\
         esac\n"
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Run `brot` with ONLY `gh` stubbed (real `git` runs directly without the
/// shell logging wrapper) when the assertion does not inspect `STUB_GIT_LOG`.
fn run_with_gh_stub(
    lab: &Lab,
    args: &[&str],
    extra_env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> (Out, GhLog) {
    let dir = support::temp_dir("p31-gh-log");
    let gh_log = dir.join("gh.log");
    let path = p05::path_with(&p05::gh_stub_bin());
    let mut envs: Vec<(&str, &str)> = vec![
        ("PATH", path.to_str().unwrap()),
        ("STUB_GH_LOG", gh_log.to_str().unwrap()),
    ];
    envs.extend_from_slice(extra_env);
    let mut cmd = lab.cmd(args, &envs);
    if let Some(d) = cwd {
        cmd.current_dir(d);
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
    let dir = support::temp_dir("p31-logs");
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
    if let Some(d) = cwd {
        cmd.current_dir(d);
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
    }
}

#[test]
fn p31_default_branch_hard_stop_cannot_be_overridden() {
    let lab = Lab::new("p31-default-branch");
    let f = GhRemoteFixture::new("p31-default-branch-repo");
    let id = lab.register(
        "main",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    // Local refs/remotes/origin/HEAD catches default branch immediately.
    let (out, _) = run_with_gh_stub(&lab, &["object", "clean", &id, "--yes"], &[], None);
    out.assert_code(5, "BROT504:default-branch");
    assert!(f.bare_refs().contains("refs/heads/main "));

    // Even when local refs/remotes/origin/HEAD is deleted, remote ls-remote --symref catches it.
    f.repo
        .git(&["symbolic-ref", "-d", "refs/remotes/origin/HEAD"]);
    let (out, _) = run_with_gh_stub(&lab, &["object", "clean", &id, "--dry-run"], &[], None);
    out.assert_code(5, "BROT504:default-branch");
    assert!(f.bare_refs().contains("refs/heads/main "));

    // Never overridable: --override BROT504:default-branch fails with BROT201 (exit 2).
    let (out, _) = run_with_gh_stub(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--force-agent",
            "--override",
            "BROT504:default-branch",
            "--reason",
            "attempt override",
        ],
        &[],
        None,
    );
    out.assert_code(2, "BROT201");
    assert!(f.bare_refs().contains("refs/heads/main "));
    assert_eq!(lab.status(&id), "active");
}

#[test]
fn p31_already_gone_remote_branch_marks_cleaned_and_prunes_tracking() {
    let lab = Lab::new("p31-already-gone");
    let f = GhRemoteFixture::new("p31-already-gone-repo");
    let _sha1 = f.push_branch("feat/gone-with-tracking", "a.txt", "a\n");
    let _sha2 = f.push_branch("feat/gone-no-tracking", "b.txt", "b\n");

    let id1 = lab.register(
        "feat/gone-with-tracking",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let id2 = lab.register(
        "feat/gone-no-tracking",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    // Simulate GitHub auto-delete on the remote for both branches.
    git(
        &f.bare,
        &["update-ref", "-d", "refs/heads/feat/gone-with-tracking"],
    );
    git(
        &f.bare,
        &["update-ref", "-d", "refs/heads/feat/gone-no-tracking"],
    );
    // Also remove local tracking ref for the second one (e.g., after `git fetch --prune`).
    f.repo.git(&[
        "update-ref",
        "-d",
        "refs/remotes/origin/feat/gone-no-tracking",
    ]);

    // Case 1: stale local tracking ref exists -> marks cleaned (`MarkOnly`) & prunes tracking ref.
    let (out1, gh_log1) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id1, "--yes", "-o", "json"],
        &[],
        None,
    );
    assert_eq!(out1.code, Some(0), "{}", out1.text());
    let doc1 = out1.json();
    assert_eq!(doc1["clean"]["objects"][0]["outcome"], "cleaned");
    assert_eq!(doc1["clean"]["objects"][0]["risk_class"], "low");
    assert_eq!(
        doc1["clean"]["objects"][0]["plan"]["effects"][0]["effect"],
        "MarkOnly"
    );
    assert_eq!(lab.status(&id1), "cleaned");
    assert!(
        !f.repo_refs()
            .contains("refs/remotes/origin/feat/gone-with-tracking "),
        "stale local tracking ref should be pruned"
    );
    assert!(
        p05::stub_calls(&gh_log1).is_empty(),
        "already-gone remote branch needs no gh call"
    );

    // Case 2: no local tracking ref at all -> still succeeds (NOT BROT502!) and marks cleaned.
    let (out2, gh_log2) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id2, "--yes", "-o", "json"],
        &[],
        None,
    );
    assert_eq!(out2.code, Some(0), "{}", out2.text());
    let doc2 = out2.json();
    assert_eq!(doc2["clean"]["objects"][0]["outcome"], "cleaned");
    assert_eq!(doc2["clean"]["objects"][0]["risk_class"], "low");
    assert_eq!(
        doc2["clean"]["objects"][0]["plan"]["effects"][0]["effect"],
        "MarkOnly"
    );
    assert_eq!(lab.status(&id2), "cleaned");
    assert!(p05::stub_calls(&gh_log2).is_empty());
}

#[test]
fn p31_merged_pr_backup_ref_leased_delete_restore_and_purge() {
    let lab = Lab::new("p31-merged-roundtrip");
    let f = GhRemoteFixture::new("p31-merged-roundtrip-repo");
    let sha = f.push_branch("feat/merged", "m.txt", "merged work\n");
    // Also push a same-named tag to prove leased delete never touches tags.
    f.repo.git(&["tag", "feat/merged", "main"]);
    f.repo
        .git(&["push", "-q", "origin", "refs/tags/feat/merged"]);
    // Delete the local branch and local tracking ref to prove brot works even
    // when the remote branch is not tracked locally yet (FR-DEL-7).
    f.repo.git(&["branch", "-D", "feat/merged"]);
    f.repo
        .git(&["update-ref", "-d", "refs/remotes/origin/feat/merged"]);

    let id = lab.register(
        "feat/merged",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let n = p05::num(&id);
    let bref1 = format!("refs/brot/backup/{n}/1");

    let pr_json = json!([{
        "number": 42,
        "url": "https://github.com/o/r/pull/42",
        "state": "MERGED",
        "headRefOid": sha,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    // Dry run: low risk, backup-ref mode, PR note, undo command, zero mutations, 1 gh call.
    let (dry, dry_gh_log) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run", "-o", "json"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(dry.code, Some(0), "{}", dry.text());
    let dry_doc = dry.json();
    let dry_obj = &dry_doc["clean"]["objects"][0];
    assert_eq!(dry_obj["outcome"], "planned");
    assert_eq!(dry_obj["risk_class"], "low");
    assert_eq!(dry_obj["plan"]["mode"], "backup-ref");
    assert_eq!(
        dry_obj["plan"]["restore_command"],
        format!("brot object restore {id}")
    );
    assert_eq!(
        dry_obj["plan"]["notes"],
        json!(["merged via PR #42 (https://github.com/o/r/pull/42)"])
    );
    assert_eq!(p05::stub_calls(&dry_gh_log).len(), 1);
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/merged {sha}"))
    );
    assert!(!f.repo_refs().contains(&bref1));

    // Real clean: fetches backup ref, records backup_refs row, deletes remote branch, keeps tag.
    let (clean, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes", "-o", "json"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(clean.code, Some(0), "{}", clean.text());
    assert_eq!(lab.status(&id), "cleaned");
    assert!(
        !f.bare_refs().contains("refs/heads/feat/merged "),
        "remote branch should be deleted: {}",
        f.bare_refs()
    );
    assert!(
        f.bare_refs().contains("refs/tags/feat/merged "),
        "same-named tag must survive"
    );
    assert_eq!(f.repo.git(&["rev-parse", &bref1]), sha);

    // `quarantine list` surfaces the held backup ref with restore command.
    let list_json = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    let brefs = list_json["backup_refs"].as_array().unwrap();
    assert_eq!(brefs.len(), 1, "{list_json}");
    assert_eq!(brefs[0]["object"], id);
    assert_eq!(brefs[0]["ref_name"], bref1);
    assert_eq!(brefs[0]["sha"], sha);
    assert_eq!(
        brefs[0]["restore_command"],
        format!("brot object restore {id}")
    );

    // `object restore`: pushes backup ref back to remote, marks restored, object active, deletes backup ref.
    let (restored, _) =
        run_with_gh_stub(&lab, &["object", "restore", &id, "-o", "json"], &[], None);
    assert_eq!(restored.code, Some(0), "{}", restored.text());
    assert_eq!(lab.status(&id), "active");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/merged {sha}")),
        "remote branch should be restored at exact SHA: {}",
        f.bare_refs()
    );
    assert!(
        !f.repo_refs().contains(&bref1),
        "consumed backup ref should be removed from git"
    );
    let state1: String = lab.one(
        "SELECT state FROM backup_refs WHERE object_id = ?1 AND ref_name = ?2",
        rusqlite::params![n, bref1],
    );
    assert_eq!(state1, "restored");

    // Clean a second time -> restore deleted the consumed git backup ref, so
    // the second clean pins `refs/brot/backup/<n>/1` again with a new held row.
    let (clean2, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(clean2.code, Some(0), "{}", clean2.text());
    assert_eq!(f.repo.git(&["rev-parse", &bref1]), sha);
    let held_count: i64 = lab.one(
        "SELECT COUNT(*) FROM backup_refs WHERE object_id = ?1 AND state = 'held'",
        [n],
    );
    assert_eq!(held_count, 1);

    // If someone recreates the remote branch, `object restore` refuses BROT507 without overwriting.
    let main_sha = git(&f.bare, &["rev-parse", "refs/heads/main"]);
    git(
        &f.bare,
        &["update-ref", "refs/heads/feat/merged", &main_sha],
    );
    let (occupied, _) = run_with_gh_stub(&lab, &["object", "restore", &id], &[], None);
    occupied.assert_code(5, "BROT507");
    assert_eq!(
        git(&f.bare, &["rev-parse", "refs/heads/feat/merged"]),
        main_sha,
        "occupied remote branch must not be overwritten"
    );
    assert_eq!(lab.status(&id), "cleaned");

    // `quarantine purge <id> --yes` deletes the newly held backup ref and marks it purged.
    let purge = lab.ok(&["quarantine", "purge", &id, "--yes", "-o", "json"]);
    let purge_doc = purge.json();
    assert_eq!(
        purge_doc["purge"]["purged_backup_refs"][0]["ref_name"],
        bref1
    );
    assert!(!f.repo_refs().contains(&bref1));
}

#[test]
fn p31_post_merge_commits_on_remote_refuse_unmerged() {
    let lab = Lab::new("p31-post-merge");
    let f = GhRemoteFixture::new("p31-post-merge-repo");
    let sha1 = f.push_branch("feat/reused", "a.txt", "v1\n");
    let sha2 = f.push_from_other("feat/reused", "b.txt", "v2 after merge\n");
    assert_ne!(sha1, sha2);

    let id = lab.register(
        "feat/reused",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let pr_json = json!([{
        "number": 12,
        "url": "https://github.com/o/r/pull/12",
        "state": "MERGED",
        "headRefOid": sha1,
        "mergedAt": "2026-12-17T08:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    let (out, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    out.assert_code(5, "BROT504:unmerged");
    assert!(out.text().contains(&sha1), "{}", out.text());
    assert!(out.text().contains(&sha2), "{}", out.text());
    assert!(
        out.text().contains("https://github.com/o/r/pull/12"),
        "{}",
        out.text()
    );
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/reused {sha2}"))
    );
    assert_eq!(lab.status(&id), "active");
}

#[test]
fn p31_closed_unmerged_pr_refuses_and_succeeds_on_override() {
    let lab = Lab::new("p31-closed-unmerged");
    let f = GhRemoteFixture::new("p31-closed-unmerged-repo");
    let sha = f.push_branch("feat/abandoned", "wip.txt", "wip\n");
    let id = lab.register(
        "feat/abandoned",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    let pr_json = json!([{
        "number": 55,
        "url": "https://github.com/o/r/pull/55",
        "state": "CLOSED",
        "headRefOid": sha,
        "mergedAt": null,
        "isCrossRepository": false
    }])
    .to_string();

    let (dry, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--dry-run", "-o", "json"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(dry.code, Some(5), "{}", dry.text());
    let dry_doc = dry.json();
    assert_eq!(dry_doc["clean"]["objects"][0]["risk_class"], "soft-risk");
    assert_eq!(
        dry_doc["clean"]["objects"][0]["plan"]["refusals"][0]["key"],
        "BROT504:pr-closed-unmerged"
    );

    let (refused, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes", "-o", "json"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    refused.assert_code(5, "BROT504:pr-closed-unmerged");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/abandoned {sha}"))
    );

    let (ok, _) = run_with_gh_stub(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--yes",
            "--force-agent",
            "--override",
            "BROT504:pr-closed-unmerged",
            "--reason",
            "abandoned WIP confirmed",
        ],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(ok.code, Some(0), "{}", ok.text());
    assert_eq!(lab.status(&id), "cleaned");
    assert!(!f.bare_refs().contains("refs/heads/feat/abandoned "));

    // Backup ref was still pinned so restore brings the abandoned WIP back.
    let (restored, _) = run_with_gh_stub(&lab, &["object", "restore", &id], &[], None);
    assert_eq!(restored.code, Some(0), "{}", restored.text());
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/abandoned {sha}"))
    );
}

#[test]
fn p31_open_pr_refuses_pr_open_even_with_older_merged_pr_and_succeeds_on_override() {
    let lab = Lab::new("p31-open-pr");
    let f = GhRemoteFixture::new("p31-open-pr-repo");
    let sha = f.push_branch("feat/live", "live.txt", "live\n");
    let id = lab.register(
        "feat/live",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    let pr_json = json!([
        {
            "number": 10,
            "url": "https://github.com/o/r/pull/10",
            "state": "MERGED",
            "headRefOid": sha,
            "mergedAt": "2026-12-01T00:00:00Z",
            "isCrossRepository": false
        },
        {
            "number": 77,
            "url": "https://github.com/o/r/pull/77",
            "state": "OPEN",
            "headRefOid": sha,
            "mergedAt": null,
            "isCrossRepository": false
        }
    ])
    .to_string();

    let (refused, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    refused.assert_code(5, "BROT504:pr-open");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/live {sha}"))
    );

    let (ok, _) = run_with_gh_stub(
        &lab,
        &[
            "object",
            "clean",
            &id,
            "--yes",
            "--force-agent",
            "--override",
            "BROT504:pr-open",
            "--reason",
            "explicitly dropping open PR branch",
        ],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    assert_eq!(ok.code, Some(0), "{}", ok.text());
    assert_eq!(lab.status(&id), "cleaned");
    assert!(!f.bare_refs().contains("refs/heads/feat/live "));
}

#[test]
fn p31_no_pr_and_offline_gh_fail_safe_to_unmerged() {
    let lab = Lab::new("p31-no-pr-offline");
    let f = GhRemoteFixture::new("p31-no-pr-offline-repo");
    let sha = f.push_branch("feat/no-pr", "n.txt", "no pr\n");
    let id = lab.register(
        "feat/no-pr",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    // No PR found -> BROT504:unmerged.
    let (empty, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[("STUB_GH_PR_LIST", "[]")],
        None,
    );
    empty.assert_code(5, "BROT504:unmerged");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/no-pr {sha}"))
    );

    // Unauthenticated / offline `gh` -> fail-safe BROT504:unmerged with hint.
    let (offline, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[
            ("STUB_GH_EXIT", "4"),
            (
                "STUB_GH_STDERR",
                "To get started with GitHub CLI, please run: gh auth login\n",
            ),
        ],
        None,
    );
    offline.assert_code(5, "BROT504:unmerged");
    assert!(
        offline.text().contains("gh auth login"),
        "{}",
        offline.text()
    );
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/no-pr {sha}"))
    );
}

#[test]
fn p31_moved_remote_sha_rejects_lease_cleanly_without_leaving_backup_ref() {
    let lab = Lab::new("p31-lease-moved");
    let f = GhRemoteFixture::new("p31-lease-moved-repo");
    let sha1 = f.push_branch("feat/race", "r.txt", "v1\n");
    let id = lab.register(
        "feat/race",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let n = p05::num(&id);
    let bref1 = format!("refs/brot/backup/{n}/1");

    // Pre-create a second commit on a side branch in bare so the ssh hook can
    // advance refs/heads/feat/race right when `git push` invokes git-receive-pack!
    let sha2 = {
        let other = f._root.join("racer");
        git(
            &f._root,
            &[
                "clone",
                "-q",
                f.bare.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(&other, &["config", "user.email", "r@e"]);
        git(&other, &["config", "user.name", "R"]);
        git(&other, &["checkout", "-q", "-B", "tmp", "origin/feat/race"]);
        std::fs::write(other.join("new.txt"), "new commit\n").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "-q", "-m", "race commit"]);
        let s = git(&other, &["rev-parse", "HEAD"]);
        git(
            &other,
            &["push", "-q", "origin", "HEAD:refs/heads/racer-hold"],
        );
        s
    };

    let bare_s = f.bare.to_str().unwrap();
    let advance_hook = format!("git -C '{bare_s}' update-ref refs/heads/feat/race '{sha2}'");
    write_ssh_shim(&f.ssh_script, &f.bare, Some(&advance_hook));

    let pr_json = json!([{
        "number": 99,
        "url": "https://github.com/o/r/pull/99",
        "state": "MERGED",
        "headRefOid": sha1,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();

    let (out, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id, "--yes"],
        &[("STUB_GH_PR_LIST", &pr_json)],
        None,
    );
    out.assert_code(5, "BROT509");
    assert!(
        out.text().contains(&sha2),
        "should report new remote head: {}",
        out.text()
    );
    assert_eq!(
        git(&f.bare, &["rev-parse", "refs/heads/feat/race"]),
        sha2,
        "newer remote commit must survive"
    );
    assert!(
        !f.repo_refs().contains(&bref1),
        "failed push must clean up unrecorded backup ref"
    );
    assert_eq!(lab.status(&id), "active");
    assert_eq!(lab.claims(&id), 0);
}

#[test]
fn p31_modes_hard_print_config_and_non_github_fallback() {
    let lab = Lab::new("p31-modes");
    let f = GhRemoteFixture::new("p31-modes-repo");
    let sha_hard = f.push_branch("feat/hard-del", "h.txt", "h\n");
    let sha_print = f.push_branch("feat/print-del", "p.txt", "p\n");

    let id_hard = lab.register(
        "feat/hard-del",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let id_print = lab.register(
        "feat/print-del",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    // 1. `--mode hard` deletes without creating a backup ref and classifies as soft-risk.
    let pr_hard = json!([{
        "number": 101,
        "url": "https://github.com/o/r/pull/101",
        "state": "MERGED",
        "headRefOid": sha_hard,
        "mergedAt": "2026-12-17T10:00:00Z",
        "isCrossRepository": false
    }])
    .to_string();
    let (hard_out, _) = run_with_gh_stub(
        &lab,
        &[
            "object", "clean", &id_hard, "--mode", "hard", "--yes", "-o", "json",
        ],
        &[("STUB_GH_PR_LIST", &pr_hard)],
        None,
    );
    assert_eq!(hard_out.code, Some(0), "{}", hard_out.text());
    let hard_doc = hard_out.json();
    assert_eq!(hard_doc["clean"]["objects"][0]["risk_class"], "soft-risk");
    assert_eq!(hard_doc["clean"]["objects"][0]["plan"]["mode"], "hard");
    assert!(!f.bare_refs().contains("refs/heads/feat/hard-del "));
    assert!(!f.repo_refs().contains("refs/brot/backup/"));
    lab.run(&["object", "restore", &id_hard])
        .assert_code(3, "BROT301");

    // 2. `--mode print` on GitHub remote runs zero network git / gh calls and prints leased push.
    let (print_out, print_logs) = run_with_stubs(
        &lab,
        &[
            "object", "clean", &id_print, "--mode", "print", "-o", "json",
        ],
        &[],
        None,
    );
    assert_eq!(print_out.code, Some(0), "{}", print_out.text());
    let print_doc = print_out.json();
    assert_eq!(print_doc["clean"]["objects"][0]["outcome"], "printed");
    assert_eq!(print_doc["clean"]["objects"][0]["plan"]["mode"], "print");
    assert_eq!(
        print_doc["clean"]["objects"][0]["plan"]["effects"][0]["effect"],
        "PrintCommand"
    );
    assert_no_network_git(&p05::stub_calls(&print_logs.git));
    assert!(p05::stub_calls(&print_logs.gh).is_empty());
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/print-del {sha_print}"))
    );
    assert_eq!(lab.status(&id_print), "active");

    // 3. Config `[delete.mode-by-type] remote-branch = "print"` keeps GitHub remote print-only
    //    without affecting local `branch`; project config forbids `remote-branch = "hard"` and
    //    forbids loosening user `remote-branch = "print"` -> `"backup-ref"`.
    write_user_config(
        &lab,
        "[delete.mode-by-type]\nbranch = \"hard\"\nremote-branch = \"print\"\n",
    );
    let (cfg_print, cfg_logs) = run_with_stubs(
        &lab,
        &["object", "clean", &id_print, "-o", "json"],
        &[],
        None,
    );
    assert_eq!(cfg_print.code, Some(0), "{}", cfg_print.text());
    assert_eq!(
        cfg_print.json()["clean"]["objects"][0]["outcome"],
        "printed"
    );
    assert_no_network_git(&p05::stub_calls(&cfg_logs.git));

    let proj_dir = support::temp_dir("p31-proj-cfg");
    write_project_config(
        &proj_dir,
        "[delete.mode-by-type]\nremote-branch = \"hard\"\n",
    );
    lab.run_in(&proj_dir, &["config", "validate", "-o", "json"])
        .assert_code(2, "BROT203");

    write_project_config(
        &proj_dir,
        "[delete.mode-by-type]\nremote-branch = \"backup-ref\"\n",
    );
    lab.run_in(&proj_dir, &["config", "validate", "-o", "json"])
        .assert_code(2, "BROT203");

    // 4. Non-GitHub remote (local bare path): defaults to `print`, explicit `--mode backup-ref`
    //    refuses `BROT504:unmerged` and deletes + restores when overridden.
    let lab2 = Lab::new("p31-nongh");
    let non_gh = Repo::init("p31-nongh-repo");
    let non_gh_bare = non_gh.add_bare_remote("origin");
    non_gh.push("origin", "main");
    non_gh.git(&["switch", "-q", "-c", "feat/local-remote"]);
    let ng_sha = non_gh.commit("x.txt", "x\n", "x");
    non_gh.git(&["push", "-q", "origin", "feat/local-remote"]);
    non_gh.git(&["switch", "-q", "main"]);
    let ng_id = lab2.register(
        "feat/local-remote",
        "branch",
        &[
            "--repo",
            non_gh.path.to_str().unwrap(),
            "--remote",
            "origin",
        ],
    );

    let (ng_default, ng_logs) =
        run_with_stubs(&lab2, &["object", "clean", &ng_id, "-o", "json"], &[], None);
    assert_eq!(ng_default.code, Some(0), "{}", ng_default.text());
    assert_eq!(
        ng_default.json()["clean"]["objects"][0]["outcome"],
        "printed"
    );
    assert_no_network_git(&p05::stub_calls(&ng_logs.git));

    let (ng_refused, _) = run_with_gh_stub(
        &lab2,
        &["object", "clean", &ng_id, "--mode", "backup-ref", "--yes"],
        &[],
        None,
    );
    ng_refused.assert_code(5, "BROT504:unmerged");

    let (ng_ok, _) = run_with_gh_stub(
        &lab2,
        &[
            "object",
            "clean",
            &ng_id,
            "--mode",
            "backup-ref",
            "--yes",
            "--force-agent",
            "--override",
            "BROT504:unmerged",
            "--reason",
            "non-github remote branch merged manually",
        ],
        &[],
        None,
    );
    assert_eq!(ng_ok.code, Some(0), "{}", ng_ok.text());
    assert!(!git(&non_gh_bare, &["for-each-ref"]).contains("refs/heads/feat/local-remote"));

    let (ng_restore, _) = run_with_gh_stub(&lab2, &["object", "restore", &ng_id], &[], None);
    assert_eq!(ng_restore.code, Some(0), "{}", ng_restore.text());
    assert_eq!(
        git(&non_gh_bare, &["rev-parse", "refs/heads/feat/local-remote"]),
        ng_sha
    );
}

#[test]
fn p31_crash_recovery_before_and_after_remote_push() {
    let lab = Lab::new("p31-crash-recovery");
    let f = GhRemoteFixture::new("p31-crash-recovery-repo");
    let sha1 = f.push_branch("feat/crash-pre", "c1.txt", "c1\n");
    let sha2 = f.push_branch("feat/crash-mid", "c2.txt", "c2\n");
    let sha3 = f.push_branch("feat/crash-post", "c3.txt", "c3\n");

    let id1 = lab.register(
        "feat/crash-pre",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let id2 = lab.register(
        "feat/crash-mid",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );
    let id3 = lab.register(
        "feat/crash-post",
        "branch",
        &["--repo", f.repo_s(), "--remote", "origin"],
    );

    let pr_for = |num: u64, sha: &str| {
        json!([{
            "number": num,
            "url": format!("https://github.com/o/r/pull/{num}"),
            "state": "MERGED",
            "headRefOid": sha,
            "mergedAt": "2026-12-17T10:00:00Z",
            "isCrossRepository": false
        }])
        .to_string()
    };

    // 1. Crash before effect_started_at (`after-claim`): doctor --fix releases back to active.
    let pr1 = pr_for(201, &sha1);
    let (c1, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id1, "--yes"],
        &[
            ("STUB_GH_PR_LIST", &pr1),
            ("BROT_TEST_CHECKPOINT", "after-claim:abort"),
        ],
        None,
    );
    c1.assert_aborted();
    assert_eq!(lab.status(&id1), "cleaning");
    let fix1 = lab.run_plain(&["doctor", "--fix", "--object", &id1, "-o", "json"]);
    assert_eq!(fix1.code, Some(0), "{}", fix1.text());
    assert_eq!(lab.status(&id1), "active");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/crash-pre {sha1}"))
    );

    // 2. Crash at `after-effect-started` (push did not run): doctor --fix probes ls-remote -> still present -> releases!
    let pr2 = pr_for(202, &sha2);
    let (c2, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id2, "--yes"],
        &[
            ("STUB_GH_PR_LIST", &pr2),
            ("BROT_TEST_CHECKPOINT", "after-effect-started:abort"),
        ],
        None,
    );
    c2.assert_aborted();
    assert_eq!(lab.status(&id2), "cleaning");
    let n2 = p05::num(&id2);
    assert!(
        f.repo_refs().contains(&format!("refs/brot/backup/{n2}/1")),
        "backup ref was fetched before crash at after-effect-started"
    );
    let fix2 = lab.run_plain(&["doctor", "--fix", "--object", &id2, "-o", "json"]);
    assert_eq!(fix2.code, Some(0), "{}", fix2.text());
    assert_eq!(lab.status(&id2), "active");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/crash-mid {sha2}"))
    );
    assert!(
        !f.repo_refs().contains(&format!("refs/brot/backup/{n2}/1")),
        "releasing an unpushed remote claim cleans up its untracked backup ref"
    );

    // 3. Crash at `after-effect` (push succeeded, remote deleted!): doctor --fix probes ls-remote -> absent -> finishes cleaned & records backup_refs!
    let pr3 = pr_for(203, &sha3);
    let (c3, _) = run_with_gh_stub(
        &lab,
        &["object", "clean", &id3, "--yes"],
        &[
            ("STUB_GH_PR_LIST", &pr3),
            ("BROT_TEST_CHECKPOINT", "after-effect:abort"),
        ],
        None,
    );
    c3.assert_aborted();
    assert_eq!(lab.status(&id3), "cleaning");
    assert!(!f.bare_refs().contains("refs/heads/feat/crash-post "));
    let fix3 = lab.run_plain(&["doctor", "--fix", "--object", &id3, "-o", "json"]);
    assert_eq!(fix3.code, Some(0), "{}", fix3.text());
    assert_eq!(lab.status(&id3), "cleaned");
    assert!(
        !f.repo_refs()
            .contains("refs/remotes/origin/feat/crash-post "),
        "doctor --fix prunes stale local tracking ref when finishing remote delete"
    );

    // Repointing `origin` refuses `object restore` with BROT507 instead of pushing to another repo.
    f.repo.git(&[
        "remote",
        "set-url",
        "origin",
        "git@github.com:other/repo.git",
    ]);
    let (repointed_restore, _) = run_with_gh_stub(&lab, &["object", "restore", &id3], &[], None);
    repointed_restore.assert_code(5, "BROT507");
    assert_eq!(lab.status(&id3), "cleaned");
    f.repo
        .git(&["remote", "set-url", "origin", "git@github.com:o/r.git"]);

    // And the backup ref recorded during crash recovery restores the branch cleanly!
    let (r3, _) = run_with_gh_stub(&lab, &["object", "restore", &id3], &[], None);
    assert_eq!(r3.code, Some(0), "{}", r3.text());
    assert_eq!(lab.status(&id3), "active");
    assert!(
        f.bare_refs()
            .contains(&format!("refs/heads/feat/crash-post {sha3}"))
    );
}
