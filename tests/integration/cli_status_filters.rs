//! `brot status` never runs a filter command that a repository's own settings
//! name (FR-STAT-1), through the real binary and the real `git`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use predicates::str::contains;
use serde_json::Value;

use crate::support::brot::Sandbox;
use crate::support::repo::git_cmd;

/// The session that registers the worktree.
const AGENT: (&str, &str) = ("CLAUDE_CODE_SESSION_ID", "c1");

fn git(cwd: &Path, args: &[&str]) {
    let out = git_cmd(cwd).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A committed repository in which every `*.txt` file uses the filter `f`.
fn repo(sb: &Sandbox, name: &str) -> PathBuf {
    let dir = sb.dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join(".gitattributes"), "*.txt filter=f\n").unwrap();
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "one"]);
    dir
}

/// A linked worktree of `main`, registered in `brot` as `obj_1`.
fn worktree(sb: &Sandbox, main: &Path) -> PathBuf {
    let wt = sb.dir.join("wt");
    git(
        main,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    sb.cmd(&["object", "register", wt.to_str().unwrap()])
        .args(["--type", "worktree"])
        .env(AGENT.0, AGENT.1)
        .assert()
        .success();
    wt
}

/// Give `file` a timestamp the index does not have, so that Git has to
/// compare its content.
fn touch(file: &Path) {
    let earlier = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(earlier)
        .unwrap();
}

/// A filter command that leaves `marker` behind when it runs.
fn marking(marker: &Path) -> String {
    format!("touch '{}'; tr a b", marker.display())
}

fn run(sb: &Sandbox, args: &[&str]) -> Value {
    let out = sb
        .cmd(args)
        .args(["--offline", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&out).unwrap()
}

/// The `K101` (working tree clean) outcome of `obj_1`.
fn k101(sb: &Sandbox) -> Value {
    k101_of(&run(sb, &["status", "--all", "--details"]))
}

fn k101_of(doc: &Value) -> Value {
    doc["items"][0]["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("{doc}"))
        .iter()
        .find(|c| c["code"] == "K101")
        .unwrap_or_else(|| panic!("no K101: {doc}"))
        .clone()
}

#[test]
fn reads_never_run_a_filter_from_the_repository() {
    for key in ["filter.f.clean", "filter.f.process"] {
        let sb = Sandbox::new("status-filter-local");
        let main = repo(&sb, "main");
        let wt = worktree(&sb, &main);
        let marker = sb.dir.join("ran");
        // Work that is not on `main` takes the reports through every check.
        std::fs::write(wt.join(".gitignore"), "*.log\n").unwrap();
        git(&wt, &["add", ".gitignore"]);
        git(&wt, &["commit", "-qm", "two"]);
        std::fs::write(wt.join("out.log"), "x").unwrap();
        git(&main, &["config", key, &marking(&marker)]);
        git(&main, &["config", "filter.f.required", "true"]);
        touch(&wt.join("a.txt"));
        for args in [
            &["status"][..],
            &["status", "--details"],
            &["session", "report"],
            &["sweep", "--dry-run"],
        ] {
            sb.cmd(args)
                .arg("--offline")
                .env(AGENT.0, AGENT.1)
                .assert()
                .success()
                .stdout(contains("obj_1"));
            assert!(!marker.exists(), "{key}: {args:?} ran the filter");
        }
        assert_eq!(k101(&sb)["state"], "pass");

        std::fs::write(wt.join("new.txt"), "x").unwrap();
        for args in [
            &["status"][..],
            &["session", "report"],
            &["sweep", "--dry-run"],
        ] {
            sb.cmd(args)
                .arg("--offline")
                .env(AGENT.0, AGENT.1)
                .assert()
                .success();
            assert!(
                !marker.exists(),
                "{key}: {args:?} ran the filter on a new file"
            );
        }
        assert_eq!(k101(&sb)["state"], "block");
    }
}

#[test]
fn a_filter_from_worktree_settings_or_an_included_file_does_not_run() {
    let sb = Sandbox::new("status-filter-scopes");
    let main = repo(&sb, "main");
    let wt = worktree(&sb, &main);
    let marker = sb.dir.join("ran");
    touch(&wt.join("a.txt"));

    let extra = sb.dir.join("extra.config");
    let extra = extra.to_str().unwrap();
    git(
        &main,
        &["config", "-f", extra, "filter.f.clean", &marking(&marker)],
    );
    git(&main, &["config", "include.path", extra]);
    k101(&sb);
    assert!(!marker.exists(), "an included filter ran");

    git(&main, &["config", "--unset", "include.path"]);
    git(&main, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &wt,
        &["config", "--worktree", "filter.f.clean", &marking(&marker)],
    );
    k101(&sb);
    assert!(!marker.exists(), "a worktree filter ran");
}

#[test]
fn a_filter_from_a_submodule_does_not_run() {
    let sb = Sandbox::new("status-filter-submodule");
    let lib = repo(&sb, "lib");
    let main = repo(&sb, "main");
    git(
        &main,
        &["submodule", "--quiet", "add", lib.to_str().unwrap(), "lib"],
    );
    git(&main, &["commit", "-qm", "lib"]);
    let wt = worktree(&sb, &main);
    git(&wt, &["submodule", "--quiet", "update", "--init"]);
    let marker = sb.dir.join("ran");
    git(
        &wt.join("lib"),
        &["config", "filter.f.clean", &marking(&marker)],
    );
    touch(&wt.join("lib/a.txt"));
    k101(&sb);
    assert!(!marker.exists(), "the submodule's filter ran");
}

/// The user's own filters, such as a global Git LFS, keep working.
#[test]
fn a_filter_from_the_users_own_settings_still_runs() {
    let sb = Sandbox::new("status-filter-global");
    let main = repo(&sb, "main");
    let wt = worktree(&sb, &main);
    let marker = sb.dir.join("ran");
    let global = sb.dir.join("user.gitconfig");
    git(
        &main,
        &[
            "config",
            "-f",
            global.to_str().unwrap(),
            "filter.f.clean",
            &marking(&marker),
        ],
    );
    touch(&wt.join("a.txt"));
    sb.cmd(&["status", "--all", "--offline"])
        .env("GIT_CONFIG_GLOBAL", &global)
        .assert()
        .success();
    assert!(marker.exists());
}

/// Without the filter, Git lists an encrypted or LFS file as modified. That
/// is not evidence of a change.
#[test]
fn a_file_that_needs_the_filter_is_unknown_not_modified() {
    let sb = Sandbox::new("status-filter-unknown");
    let main = repo(&sb, "main");
    git(&main, &["config", "filter.f.clean", "tr a b"]);
    git(&main, &["config", "filter.f.smudge", "tr b a"]);
    std::fs::write(main.join("a.txt"), "aaa\n").unwrap();
    git(&main, &["commit", "-qam", "filtered"]);
    let wt = worktree(&sb, &main);
    touch(&wt.join("a.txt"));

    let doc = run(&sb, &["status", "--all", "--details"]);
    assert_ne!(doc["items"][0]["bucket"], "ready", "{doc}");
    let check = k101(&sb);
    assert_eq!(check["state"], "unknown", "{check}");
    assert!(check.to_string().contains("filter"), "{check}");

    // A change that needs no filter is still reported as one.
    std::fs::write(wt.join("new.md"), "x").unwrap();
    let check = k101(&sb);
    assert_eq!(check["state"], "block", "{check}");
    std::fs::remove_file(wt.join("new.md")).unwrap();

    // Git refreshes its index when the user runs it, and the check passes.
    git(&wt, &["status"]);
    assert_eq!(k101(&sb)["state"], "pass");
}

/// `git -c` cannot name such a filter, so the check stops.
#[test]
fn a_filter_name_that_cannot_be_turned_off_stops_the_check() {
    let sb = Sandbox::new("status-filter-name");
    let main = repo(&sb, "main");
    let wt = worktree(&sb, &main);
    let marker = sb.dir.join("ran");
    std::fs::write(main.join(".git/info/attributes"), "*.txt filter=x=y\n").unwrap();
    git(&main, &["config", "filter.x=y.clean", &marking(&marker)]);
    touch(&wt.join("a.txt"));
    let doc = run(&sb, &["status", "--all", "--details"]);
    assert!(!marker.exists(), "the filter ran");
    assert_ne!(doc["items"][0]["bucket"], "ready", "{doc}");
}

/// Git passes the `-c` options on to submodules, so a name from the parent's
/// settings also turns off the user's own filter of that name there.
#[test]
fn a_users_filter_that_shares_a_name_is_unknown_in_a_submodule() {
    let sb = Sandbox::new("status-filter-shared-name");
    let lib = repo(&sb, "lib");
    git(&lib, &["config", "filter.f.clean", "tr a b"]);
    std::fs::write(lib.join("a.txt"), "aaa\n").unwrap();
    git(&lib, &["commit", "-qam", "filtered"]);
    let main = repo(&sb, "main");
    git(
        &main,
        &["submodule", "--quiet", "add", lib.to_str().unwrap(), "lib"],
    );
    git(&main, &["commit", "-qm", "lib"]);
    let wt = worktree(&sb, &main);
    git(&wt, &["submodule", "--quiet", "update", "--init"]);
    git(&main, &["config", "filter.f.clean", "cat"]);
    let file = wt.join("lib/a.txt");
    std::fs::write(&file, "aaa\n").unwrap();
    touch(&file);

    let global = sb.dir.join("user.gitconfig");
    std::fs::write(&global, "[filter \"f\"]\n\tclean = tr a b\n").unwrap();
    let plain = git_cmd(&wt)
        .args(["status", "--porcelain"])
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .unwrap();
    assert!(plain.status.success());
    assert_eq!(
        String::from_utf8_lossy(&plain.stdout),
        "",
        "git sees a change"
    );

    let k101 = || {
        let out = sb
            .cmd(&["status", "--all", "--details", "--offline", "-o", "json"])
            .env("GIT_CONFIG_GLOBAL", &global)
            .assert()
            .success();
        k101_of(&serde_json::from_slice(&out.get_output().stdout).unwrap())
    };
    let check = k101();
    assert_eq!(check["state"], "unknown", "{check}");

    std::fs::write(wt.join("lib/new.md"), "x").unwrap();
    assert_eq!(k101()["state"], "block");
}

#[test]
fn an_empty_filter_command_does_not_hide_a_change() {
    let sb = Sandbox::new("status-filter-empty");
    let main = repo(&sb, "main");
    let wt = worktree(&sb, &main);
    git(&main, &["config", "filter.f.clean", ""]);
    std::fs::write(wt.join("a.txt"), "changed\n").unwrap();
    assert_eq!(k101(&sb)["state"], "block");
}

/// Git runs no filter on a link's target.
#[test]
#[cfg(unix)]
fn a_changed_link_is_a_change_whatever_its_filter() {
    let sb = Sandbox::new("status-filter-link");
    let main = repo(&sb, "main");
    std::os::unix::fs::symlink("one", main.join("link.txt")).unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-qm", "link"]);
    let wt = worktree(&sb, &main);
    git(&main, &["config", "filter.f.clean", "cat"]);
    std::fs::remove_file(wt.join("link.txt")).unwrap();
    std::os::unix::fs::symlink("two", wt.join("link.txt")).unwrap();
    assert_eq!(k101(&sb)["state"], "block");
}
