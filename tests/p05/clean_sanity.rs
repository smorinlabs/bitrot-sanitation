//! P05-TS03 on the real file system and real git (design §9.1 steps
//! 6a–6d): the deny list in both forms, escaping symlinks, and linked
//! worktrees, submodules and primary repositories as git itself makes
//! them. Every tree is made under `support::temp_dir`; the sanity pass
//! only reads.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::Path;
use std::process::Command;

use bitrot_sanitation::adapters::{GitCli, SystemFs};
use bitrot_sanitation::fs::SystemFsAt;
use bitrot_sanitation::git_run::GitRunner;
use bitrot_sanitation::mounts::SystemMounts;
use bitrot_sanitation_core::clean::deny::{DenyList, is_linked_worktree};
use bitrot_sanitation_core::clean::sanity::{SanityReport, run};
use bitrot_sanitation_core::clean::{CleanEnv, CleanPlan, Effect, RefusalKey, Root};
use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::error::{BrotError, ErrorCode};
use bitrot_sanitation_core::fakes::FakeForgeEffects;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::types::CheckPorts;

struct World {
    base: support::TempDirGuard,
    env: CleanEnv,
    at: SystemFsAt,
    forge: FakeForgeEffects,
}

impl World {
    fn new(label: &str) -> Self {
        let base = support::temp_dir(label);
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let data = home.join(".local/share/brot");
        Self {
            env: CleanEnv {
                db_dir: data.clone(),
                db_file: data.join("brot.db"),
                uid: 501,
                home,
                data_dir: data,
                config_paths: Vec::new(),
            },
            base,
            at: SystemFsAt::new(),
            forge: FakeForgeEffects::new(),
        }
    }

    fn run(&self, plan: &CleanPlan, config: &Config) -> Result<SanityReport, BrotError> {
        let ports = CheckPorts {
            local: Ports {
                fs: &SystemFs,
                git: &GitCli,
            },
            at: &self.at,
            mounts: &SystemMounts,
            git: &GitRunner,
            forge: &self.forge,
            check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &self.env,
        };
        run(plan, &ports, &DenyList::build(&self.env, config).unwrap())
    }
}

fn plan(root: &Path) -> CleanPlan {
    CleanPlan {
        effects: vec![Effect::Quarantine {
            root: root.to_path_buf(),
        }],
        roots: vec![Root {
            path: root.to_path_buf(),
            must_be_absent: false,
        }],
        ..CleanPlan::default()
    }
}

fn worktree_plan(root: &Path, common: &Path) -> CleanPlan {
    CleanPlan {
        effects: vec![Effect::GitWorktreeRemove {
            common_dir: common.to_path_buf(),
            path: root.to_path_buf(),
            force: false,
            stale_entry: false,
        }],
        ..plan(root)
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("README"), b"r").unwrap();
    git(dir, &["add", "README"]);
    git(dir, &["commit", "-q", "-m", "one"]);
}

fn code(r: Result<SanityReport, BrotError>) -> ErrorCode {
    r.unwrap_err().code
}

/// P05-TS03: `/etc` also matches `/private/etc` on macOS.
#[cfg(target_os = "macos")]
#[test]
fn ts03_etc_matches_private_etc() {
    let w = World::new("sanity-etc");
    let list = DenyList::build(&w.env, &Config::default()).unwrap();
    for p in ["/private/etc/hosts", "/etc/hosts", "/private/etc"] {
        assert!(
            list.matches(Path::new(p), &SystemFs).unwrap().is_some(),
            "{p}"
        );
    }
}

/// P05-TS03: a symlinked `~/.ssh` matches through its target, and so does
/// a `deny.paths` entry whose final component is a symlink.
#[test]
fn ts03_symlinked_entries_match_through_their_targets() {
    let w = World::new("sanity-links");
    let keys = w.base.join("keys");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("id"), b"k").unwrap();
    std::os::unix::fs::symlink(&keys, w.env.home.join(".ssh")).unwrap();
    assert_eq!(
        code(w.run(&plan(&keys), &Config::default())),
        ErrorCode::DenyList
    );

    let real = w.base.join("data/real");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, w.env.home.join("link")).unwrap();
    let mut c = Config::default();
    c.deny.paths = vec!["~/link".into()];
    assert_eq!(code(w.run(&plan(&real), &c)), ErrorCode::DenyList);
    assert!(w.run(&plan(&real), &Config::default()).is_ok());
}

/// P05-TS03 (coordinator's reading of 6d): a link inside a tree that
/// points into a denied area is `BROT506:escaping-symlink`, not
/// `BROT505`, and its target is untouched; a source whose resolved
/// directory components land under a deny entry is `BROT505`.
#[test]
fn ts03_a_link_into_a_denied_area_is_an_escaping_symlink() {
    let w = World::new("sanity-escape");
    let job = w.base.join("job");
    std::fs::create_dir_all(job.join("bin")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/env", job.join("bin/python")).unwrap();
    std::os::unix::fs::symlink("../README", job.join("bin/inside")).unwrap();
    std::fs::write(job.join("README"), b"r").unwrap();
    let r = w.run(&plan(&job), &Config::default()).unwrap();
    assert_eq!(r.refusals.len(), 1);
    assert_eq!(r.refusals[0].key, RefusalKey::EscapingSymlink);
    assert!(r.refusals[0].evidence[0].contains("bin/python"), "{r:?}");
    assert_eq!(r.refusals[0].evidence.len(), 1, "{r:?}");
    assert!(Path::new("/usr/bin/env").exists());

    // A root reached through a symlinked parent that resolves under a
    // deny entry: `~/.gnupg` through `link-home/.gnupg/x`.
    let gnupg = w.env.home.join(".gnupg/x");
    std::fs::create_dir_all(&gnupg).unwrap();
    let alias = w.base.join("alias");
    std::os::unix::fs::symlink(w.env.home.join(".gnupg"), &alias).unwrap();
    assert_eq!(
        code(w.run(&plan(&alias.join("x")), &Config::default())),
        ErrorCode::DenyList
    );
}

/// P05-TS03 on real git: a linked worktree, one nested below it under
/// `.claude/worktrees/`, a submodule and a primary checkout.
#[test]
fn ts03_real_git_worktrees_submodules_and_repositories() {
    let w = World::new("sanity-git");
    let app = w.base.join("app");
    repo(&app);
    let wt = w.base.join("wt");
    git(&app, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let nested = wt.join(".claude/worktrees/nested");
    git(&app, &["worktree", "add", "-q", nested.to_str().unwrap()]);
    let holder = w.base.join("holder");
    repo(&holder);
    git(
        &holder,
        &["submodule", "add", "-q", app.to_str().unwrap(), "sub"],
    );
    let sub = holder.join("sub");
    let common = app.join(".git");

    let ports = Ports {
        fs: &SystemFs,
        git: &GitCli,
    };
    assert!(is_linked_worktree(&ports, &wt).unwrap());
    assert!(is_linked_worktree(&ports, &nested).unwrap());
    assert!(!is_linked_worktree(&ports, &sub).unwrap());
    assert!(!is_linked_worktree(&ports, &app).unwrap());

    let none = Config::default();
    // A directory object that is a linked worktree.
    assert_eq!(code(w.run(&plan(&nested), &none)), ErrorCode::DenyList);
    // A worktree plan with a worktree nested below its root.
    let e = w.run(&worktree_plan(&wt, &common), &none).unwrap_err();
    assert_eq!(e.code, ErrorCode::DenyList);
    assert!(e.message.contains("lies inside it"), "{e:?}");
    // Without it, the worktree plan passes: a linked worktree registered
    // as `worktree` is not a repository root.
    git(&app, &["worktree", "remove", nested.to_str().unwrap()]);
    assert!(w.run(&worktree_plan(&wt, &common), &none).is_ok());
    // A linked worktree contained in a directory plan.
    let outer = w.base.join("outer");
    git(
        &app,
        &["worktree", "add", "-q", outer.join("in").to_str().unwrap()],
    );
    assert_eq!(code(w.run(&plan(&outer), &none)), ErrorCode::DenyList);
    // A submodule is not a linked worktree.
    assert!(w.run(&plan(&sub), &none).is_ok());
    // A primary repository root, and its git directory, refuse ...
    for root in [app.clone(), common.clone(), common.join("objects")] {
        assert_eq!(
            code(w.run(&plan(&root), &none)),
            ErrorCode::DenyList,
            "{root:?}"
        );
    }
    // A link to the checkout inside a tree is an escaping symlink, not a
    // repository root; a symlink root to it is matched where it lies.
    let tree = w.base.join("links");
    std::fs::create_dir_all(&tree).unwrap();
    std::os::unix::fs::symlink(&app, tree.join("app")).unwrap();
    let r = w.run(&plan(&tree), &none).unwrap();
    assert_eq!(r.refusals[0].key, RefusalKey::EscapingSymlink);
    assert!(w.run(&plan(&tree.join("app")), &none).is_ok());
    // ... until it is unprotected; the walk then includes its `.git`.
    // (Its linked worktrees live outside it, so none is nested.)
    let mut c = Config::default();
    c.deny.unprotect = vec![app.to_str().unwrap().to_owned()];
    let r = w.run(&plan(&app), &c).unwrap();
    let m = r.manifests[0].1.as_ref().unwrap();
    assert!(m.entries.iter().any(|e| e.rel.starts_with(".git")));
}

/// Bare repositories through the binary (updated for P25 D-F):
/// - a bare repository at the root itself (`obj_2`) refuses with `BROT505` in
///   both `quarantine` and `hard` mode (lifted only by exact `deny.unprotect`);
/// - a `directory` object holding a nested bare repository (`obj_1`) refuses
///   with `BROT505` in `hard` mode, and raises `BROT506:nested-repository` in
///   reversible `quarantine` mode (exit 5, untouched without override; cleared
///   and restorable when `--override BROT506:nested-repository` is passed).
#[test]
fn a_bare_repository_refuses_in_every_mode() {
    use support::brot::Sandbox;
    let sb = Sandbox::new("sanity-bare");
    let holder = sb.dir.join("work/holder");
    let bare = holder.join("project.git");
    std::fs::create_dir_all(&holder).unwrap();
    git(&holder, &["init", "-q", "--bare", "project.git"]);
    assert!(bare.join("HEAD").is_file());
    let brot = |args: &[&str]| {
        // An agent caller: its registration needs no validation.
        let out = sb
            .cmd(args)
            .env("CLAUDE_CODE_SESSION_ID", "s-bare")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    // 1. Register `holder` (`obj_1`) first (before registering the nested bare repo
    //    as its own object, which triggers Step 6e contained-object protection).
    let (c, err) = brot(&[
        "object",
        "register",
        holder.to_str().unwrap(),
        "--type",
        "directory",
    ]);
    assert_eq!(c, 0, "{err}");
    // Hard mode stays hard BROT505.
    let (c, err) = brot(&["object", "clean", "obj_1", "--mode", "hard", "--yes"]);
    assert_eq!(c, 5, "obj_1 hard: {err}");
    assert!(err.contains("BROT505"), "obj_1 hard: {err}");
    assert!(bare.join("HEAD").is_file(), "obj_1 hard: nothing moved");
    // Reversible quarantine raises BROT506:nested-repository and leaves files
    // untouched until explicitly overridden.
    let (c, err) = brot(&["object", "clean", "obj_1", "--mode", "quarantine", "--yes"]);
    assert_eq!(c, 5, "obj_1 quarantine: {err}");
    assert!(
        err.contains("BROT506:nested-repository"),
        "obj_1 quarantine: {err}"
    );
    assert!(
        bare.join("HEAD").is_file(),
        "obj_1 quarantine: nothing moved without override"
    );
    // Explicit override clears `BROT506:nested-repository` in reversible quarantine,
    // and `object restore` brings it back cleanly.
    let (c, err) = brot(&[
        "object",
        "clean",
        "obj_1",
        "--mode",
        "quarantine",
        "--force-agent",
        "--override",
        "BROT506:nested-repository",
        "--reason",
        "reversible quarantine",
        "--yes",
    ]);
    assert_eq!(c, 0, "obj_1 overridden quarantine: {err}");
    assert!(!holder.exists(), "quarantined");
    let (c, err) = brot(&["object", "restore", "obj_1"]);
    assert_eq!(c, 0, "obj_1 restore: {err}");
    assert!(bare.join("HEAD").is_file(), "restored intact");

    // 2. Register the bare repo itself (`obj_2`): root-level bare repo stays
    //    hard BROT505 in both modes until exact `deny.unprotect`.
    let (c, err) = brot(&[
        "object",
        "register",
        bare.to_str().unwrap(),
        "--type",
        "directory",
    ]);
    assert_eq!(c, 0, "{err}");
    for mode in ["quarantine", "hard"] {
        let (c, err) = brot(&["object", "clean", "obj_2", "--mode", mode, "--yes"]);
        assert_eq!(c, 5, "obj_2 {mode}: {err}");
        assert!(err.contains("BROT505"), "obj_2 {mode}: {err}");
        assert!(bare.join("HEAD").is_file(), "obj_2 {mode}: nothing moved");
    }

    // Exact `deny.unprotect` still lets the root-level bare repo clean without override.
    let config = sb.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!("[deny]\nunprotect = [\"{}\"]\n", bare.display()),
    )
    .unwrap();
    let (c, err) = brot(&["object", "clean", "obj_2", "--mode", "quarantine", "--yes"]);
    assert_eq!(c, 0, "{err}");
    assert!(
        !bare.exists(),
        "the unprotected clean moved it to quarantine"
    );
}

/// Coordinator's decision, on real git and through the binary: the work
/// tree of a `git init --separate-git-dir` repository refuses with
/// `BROT505` as the object and as content of a walked directory, in
/// `quarantine` and `hard` mode, and nothing moves; unprotecting it by
/// exact path lets a clean of its holder through.
#[test]
fn a_separate_git_dir_work_tree_refuses_in_every_mode() {
    use support::brot::Sandbox;
    let sb = Sandbox::new("sanity-sepgit");
    let holder = sb.dir.join("work/holder");
    let repo = holder.join("repo");
    let data = sb.dir.join("gitdata");
    std::fs::create_dir_all(&repo).unwrap();
    git(
        &repo,
        &["init", "-q", "--separate-git-dir", data.to_str().unwrap()],
    );
    std::fs::write(repo.join("README"), b"r").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    assert!(repo.join(".git").is_file());
    let brot = |args: &[&str]| {
        let out = sb
            .cmd(args)
            .env("CLAUDE_CODE_SESSION_ID", "s-sepgit")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    // The work tree itself as the object, then its holder.
    for (path, id) in [(&repo, "obj_1"), (&holder, "obj_2")] {
        let (c, err) = brot(&[
            "object",
            "register",
            path.to_str().unwrap(),
            "--type",
            "directory",
        ]);
        assert_eq!(c, 0, "{err}");
        for mode in ["quarantine", "hard"] {
            let (c, err) = brot(&["object", "clean", id, "--mode", mode, "--yes"]);
            assert_eq!(c, 5, "{id} {mode}: {err}");
            assert!(err.contains("BROT505"), "{id} {mode}: {err}");
            assert!(repo.join("README").is_file(), "{id} {mode}: nothing moved");
        }
    }
    let config = sb.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!("[deny]\nunprotect = [\"{}\"]\n", repo.display()),
    )
    .unwrap();
    let (c, err) = brot(&["object", "clean", "obj_1", "--mode", "quarantine", "--yes"]);
    assert_eq!(c, 0, "{err}");
    assert!(
        !repo.exists(),
        "the unprotected clean moved it to quarantine"
    );
    assert!(
        data.join("HEAD").is_file(),
        "the git directory is untouched"
    );
}

/// Review 3 (R3-M1), on real git: a live linked worktree with a checked-out
/// submodule, itself holding a nested submodule, raises nothing from the
/// submodules in stage 6 (their git directories live under the worktree's
/// administrative entry, `<common>/worktrees/<wt>/modules/`), as a
/// worktree plan and as a directory plan of the submodule checkout.
#[test]
fn r3_a_worktree_with_checked_out_submodules_passes_stage_6() {
    let w = World::new("sanity-wt-sub");
    let inner = w.base.join("inner");
    repo(&inner);
    let lib = w.base.join("lib");
    repo(&lib);
    git(
        &lib,
        &["submodule", "add", "-q", inner.to_str().unwrap(), "inner"],
    );
    git(&lib, &["commit", "-q", "-m", "add inner"]);
    let app = w.base.join("app");
    repo(&app);
    git(
        &app,
        &["submodule", "add", "-q", lib.to_str().unwrap(), "lib"],
    );
    git(&app, &["commit", "-q", "-m", "add lib"]);
    let wt = w.base.join("wt");
    git(&app, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    git(&wt, &["submodule", "update", "-q", "--init", "--recursive"]);
    assert!(wt.join("lib/.git").is_file());
    assert!(wt.join("lib/inner/.git").is_file());

    let none = Config::default();
    let r = w
        .run(&worktree_plan(&wt, &app.join(".git")), &none)
        .unwrap();
    assert!(r.refusals.is_empty(), "{r:?}");
    for root in [wt.join("lib"), wt.join("lib/inner")] {
        assert!(w.run(&plan(&root), &none).is_ok(), "{root:?}");
    }
    // The same submodule checkout in the primary work tree, for contrast.
    git(
        &app,
        &["submodule", "update", "-q", "--init", "--recursive"],
    );
    assert!(w.run(&plan(&app.join("lib")), &none).is_ok());
}

/// Dogfood fix: an empty `.git` directory (for example a test-sandbox ceiling
/// marker like `target/tmp/sandbox/.git`) is not a primary repository root and
/// must not trigger `BROT505` or `BROT506:*`, while turning it into a real
/// `.git` directory (`HEAD`, `objects/`, `refs/`) triggers the normal repo rules.
#[test]
fn empty_dot_git_marker_does_not_trigger_brot505() {
    use bitrot_sanitation_core::config::DeleteMode;

    let w = World::new("sanity-empty-git");
    // Host `wt_tree` inside an isolated throwaway repo so in-process `GitCli`
    // calls (without `GIT_CEILING_DIRECTORIES`) never ascend to the host checkout
    // and its sibling worktrees during Stage 6d borrower scanning.
    let outer = w.base.join("outer");
    repo(&outer);
    let wt_tree = outer.join("tree");
    std::fs::create_dir_all(wt_tree.join("target/tmp/sandbox/.git")).unwrap();
    std::fs::write(wt_tree.join("README.md"), "ok\n").unwrap();

    let none = Config::default();
    let r = w.run(&plan(&wt_tree), &none).unwrap();
    assert!(r.refusals.is_empty(), "{r:?}");
    assert!(r.nested_repos.is_empty(), "{r:?}");
    assert!(
        w.run(&plan(&wt_tree.join("target/tmp/sandbox")), &none)
            .is_ok()
    );

    // Contrast: turning it into a real git directory triggers BROT505 at the
    // repo root and in hard mode, and BROT506:nested-repository in reversible mode.
    let dot_git = wt_tree.join("target/tmp/sandbox/.git");
    std::fs::write(dot_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(dot_git.join("objects")).unwrap();
    std::fs::create_dir_all(dot_git.join("refs")).unwrap();

    let e_root = w
        .run(&plan(&wt_tree.join("target/tmp/sandbox")), &none)
        .unwrap_err();
    assert_eq!(e_root.code, ErrorCode::DenyList);
    assert!(
        e_root.message.contains("primary repository root"),
        "{e_root:?}"
    );

    let r_nested = w.run(&plan(&wt_tree), &none).unwrap();
    assert_eq!(r_nested.refusals.len(), 1, "{r_nested:?}");
    assert_eq!(r_nested.refusals[0].key, RefusalKey::NestedRepository);

    let mut hard = plan(&wt_tree);
    hard.effects = vec![Effect::Unlink {
        root: wt_tree.clone(),
    }];
    hard.mode = Some(DeleteMode::Hard);
    let e_hard = w.run(&hard, &none).unwrap_err();
    assert_eq!(e_hard.code, ErrorCode::DenyList);
}

/// Real-git e2e (Option 2): escaping symlinks strictly inside a gitignored
/// worktree directory (such as `.venv/bin/python -> /usr/bin/env`) are surfaced
/// as a `plan.notes` entry at `risk: low` and clean cleanly without
/// `--force-agent`, while a non-ignored escaping symlink in the same worktree
/// still refuses with `BROT506:escaping-symlink`.
#[test]
fn ignored_venv_escaping_symlinks_in_worktree_clean_without_override() {
    use support::brot::Sandbox;

    let sb = Sandbox::new("sanity-ignored-venv-link");
    let origin = sb.dir.join("origin.git");
    let app = sb.dir.join("app");
    let wt = sb.dir.join("wt");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    repo(&app);
    std::fs::write(app.join(".gitignore"), ".venv/\n").unwrap();
    git(&app, &["add", ".gitignore"]);
    git(&app, &["commit", "-q", "-m", "ignore venv"]);
    git(&app, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&app, &["push", "-q", "-u", "origin", "main"]);
    git(
        &app,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    git(&wt, &["push", "-q", "-u", "origin", "topic"]);

    // Create typical uv/venv symlinks inside gitignored `.venv/bin/`.
    let venv_bin = wt.join(".venv/bin");
    std::fs::create_dir_all(&venv_bin).unwrap();
    std::os::unix::fs::symlink("/usr/bin/env", venv_bin.join("python")).unwrap();
    std::os::unix::fs::symlink("python", venv_bin.join("python3")).unwrap();

    let brot = |args: &[&str]| {
        let out = sb
            .cmd(args)
            .env("CLAUDE_CODE_SESSION_ID", "s-ignored-venv")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (c, _, err) = brot(&[
        "object",
        "register",
        wt.to_str().unwrap(),
        "--type",
        "worktree",
    ]);
    assert_eq!(c, 0, "{err}");

    // 1. Non-ignored escaping symlink in the same worktree still refuses (exit 5).
    let non_ignored = wt.join("escape-link");
    std::os::unix::fs::symlink("/usr/bin/env", &non_ignored).unwrap();
    let (c, out, err) = brot(&["object", "clean", "obj_1", "--dry-run", "-o", "json"]);
    assert_eq!(c, 5, "stdout={out}\nstderr={err}");
    let v_refused: serde_json::Value = serde_json::from_str(&out).unwrap();
    let refusals = v_refused["clean"]["objects"][0]["plan"]["refusals"]
        .as_array()
        .expect("refusals");
    assert!(
        refusals
            .iter()
            .any(|r| r["key"] == "BROT506:escaping-symlink"),
        "{v_refused}"
    );
    std::fs::remove_file(&non_ignored).unwrap();

    // 2. With only `.venv/bin/*` symlinks, dry-run succeeds at `risk: low`
    //    with zero refusals and a `plan.notes` entry.
    let (c, out, err) = brot(&["object", "clean", "obj_1", "--dry-run", "-o", "json"]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let plan = &v["clean"]["objects"][0]["plan"];
    assert_eq!(plan["risk_class"], "low", "{v}");
    assert!(plan.get("refusals").is_none(), "{v}");
    let notes = plan["notes"].as_array().expect("plan notes");
    assert!(
        notes.iter().any(|n| n
            .as_str()
            .is_some_and(|s| s.contains("2 escaping symlinks") && s.contains(".venv/bin/python"))),
        "{notes:?}"
    );

    // 3. Real clean succeeds without `--force-agent` or `--override`, and target is untouched.
    let (c, out, err) = brot(&["object", "clean", "obj_1"]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    assert!(!wt.exists());
    assert!(std::path::Path::new("/usr/bin/env").exists());
}

/// Spin-off 1 real-git e2e: self-contained gitignored repo + linked worktrees
/// (both standard absolute paths and Git 2.48+ relative paths) become
/// `BROT506:ignored-repository` and clean cleanly with `--override
/// BROT506:ignored-repository`, while every escape/hazard (external repo,
/// outer repo, mixed internal+external, locked, stale/missing, paused rebase,
/// symlinked `.git`, symlink-escaped `commondir`, and `ReversibleDirectory`
/// plans) stays hard `BROT505`.
#[test]
fn self_contained_ignored_linked_worktrees_real_git_e2e() {
    use support::brot::Sandbox;

    let sb = Sandbox::new("sanity-self-contained-wt");
    let origin = sb.dir.join("origin.git");
    let app = sb.dir.join("app");
    let wt = sb.dir.join("wt");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    repo(&app);
    std::fs::write(app.join(".gitignore"), "target/\n").unwrap();
    git(&app, &["add", ".gitignore"]);
    git(&app, &["commit", "-q", "-m", "ignore target"]);
    git(&app, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&app, &["push", "-q", "-u", "origin", "main"]);
    git(
        &app,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    git(&wt, &["push", "-q", "-u", "origin", "topic"]);

    // Inside `wt/target/sandbox/`, create a self-contained test repo + linked worktree.
    let sandbox = wt.join("target/sandbox");
    let inner_repo = sandbox.join("repo");
    let inner_wt = sandbox.join("linked");
    repo(&inner_repo);
    git(
        &inner_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "inner-feat",
            inner_wt.to_str().unwrap(),
        ],
    );

    let brot = |args: &[&str]| {
        let out = sb
            .cmd(args)
            .env("CLAUDE_CODE_SESSION_ID", "s-self-contained-wt")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (c, _, err) = brot(&[
        "object",
        "register",
        wt.to_str().unwrap(),
        "--type",
        "worktree",
    ]);
    assert_eq!(c, 0, "{err}");

    // 1. Dry-run without override -> BROT506:ignored-repository, inventory lists worktrees.
    let (c, out, err) = brot(&["object", "clean", "obj_1", "--dry-run", "-o", "json"]);
    assert_eq!(c, 5, "stdout={out}\nstderr={err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let plan = &v["clean"]["objects"][0]["plan"];
    assert_eq!(
        plan["refusals"][0]["key"], "BROT506:ignored-repository",
        "{v}"
    );
    let nested = plan["nested_repositories"]
        .as_array()
        .expect("nested repos");
    assert_eq!(nested.len(), 1, "{nested:?}");
    assert_eq!(nested[0]["rel_path"], "target/sandbox/repo");
    assert_eq!(
        nested[0]["worktrees"],
        serde_json::json!(["target/sandbox/linked"])
    );

    // 2. Dry-run with `--override BROT506:ignored-repository` -> exit 0!
    let (c, out, err) = brot(&[
        "object",
        "clean",
        "obj_1",
        "--dry-run",
        "--force-agent",
        "--override",
        "BROT506:ignored-repository",
        "--reason",
        "test preview",
    ]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    assert!(out.contains("worktrees: target/sandbox/linked"), "{out}");

    // 3. Relative `gitdir` / `commondir` paths (Git 2.48+ `worktree.useRelativePaths` style).
    let inner_wt_rel = sandbox.join("linked-rel");
    git(
        &inner_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "inner-rel",
            inner_wt_rel.to_str().unwrap(),
        ],
    );
    let rel_entry = inner_repo.join(".git/worktrees/linked-rel");
    std::fs::write(
        inner_wt_rel.join(".git"),
        "gitdir: ../repo/.git/worktrees/linked-rel\n",
    )
    .unwrap();
    std::fs::write(rel_entry.join("gitdir"), "../../../../linked-rel/.git\n").unwrap();
    std::fs::write(rel_entry.join("commondir"), "../..\n").unwrap();
    let (c, out, err) = brot(&[
        "object",
        "clean",
        "obj_1",
        "--dry-run",
        "--force-agent",
        "--override",
        "BROT506:ignored-repository",
        "--reason",
        "relative paths",
        "-o",
        "json",
    ]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v["clean"]["objects"][0]["plan"]["nested_repositories"][0]["worktrees"],
        serde_json::json!(["target/sandbox/linked", "target/sandbox/linked-rel"])
    );

    // Helper: assert `--dry-run` with `--override BROT506:ignored-repository` fails with BROT505.
    let assert_hard_505 = |label: &str| {
        let (c, out, err) = brot(&[
            "object",
            "clean",
            "obj_1",
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT506:ignored-repository",
            "--reason",
            label,
            "-o",
            "json",
        ]);
        assert_eq!(c, 5, "{label}: stdout={out}\nstderr={err}");
        let env: serde_json::Value = serde_json::from_str(&err).unwrap();
        assert_eq!(env["error"]["code"], "BROT505", "{label}: {env}");
    };

    // 4. Locked self-contained linked worktree -> BROT505.
    git(
        &inner_repo,
        &["worktree", "lock", inner_wt.to_str().unwrap()],
    );
    assert_hard_505("locked");
    git(
        &inner_repo,
        &["worktree", "unlock", inner_wt.to_str().unwrap()],
    );

    // 5. Paused rebase in self-contained linked worktree -> BROT505.
    let linked_entry = inner_repo.join(".git/worktrees/linked");
    std::fs::create_dir_all(linked_entry.join("rebase-merge")).unwrap();
    assert_hard_505("paused-rebase");
    std::fs::remove_dir(linked_entry.join("rebase-merge")).unwrap();

    // 6. Symlinked `.git` file on self-contained linked worktree -> BROT505.
    let orig_gitfile = std::fs::read(inner_wt.join(".git")).unwrap();
    let real_gitfile = sandbox.join("real-gitfile");
    std::fs::write(&real_gitfile, &orig_gitfile).unwrap();
    std::fs::remove_file(inner_wt.join(".git")).unwrap();
    std::os::unix::fs::symlink(&real_gitfile, inner_wt.join(".git")).unwrap();
    assert_hard_505("symlink-dot-git");
    std::fs::remove_file(inner_wt.join(".git")).unwrap();
    std::fs::write(inner_wt.join(".git"), &orig_gitfile).unwrap();
    std::fs::remove_file(&real_gitfile).unwrap();

    // 7. Symlinked `commondir` -> BROT505.
    let orig_commondir = std::fs::read(linked_entry.join("commondir")).unwrap();
    let real_commondir = sandbox.join("real-commondir");
    std::fs::write(&real_commondir, &orig_commondir).unwrap();
    std::fs::remove_file(linked_entry.join("commondir")).unwrap();
    std::os::unix::fs::symlink(&real_commondir, linked_entry.join("commondir")).unwrap();
    assert_hard_505("symlink-commondir");
    std::fs::remove_file(linked_entry.join("commondir")).unwrap();
    std::fs::write(linked_entry.join("commondir"), &orig_commondir).unwrap();
    std::fs::remove_file(&real_commondir).unwrap();

    // 8. Ignored repo with one internal + one external worktree -> BROT505.
    let outside_wt = sb.dir.join("outside-wt");
    git(
        &inner_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "outside-branch",
            outside_wt.to_str().unwrap(),
        ],
    );
    assert_hard_505("mixed-internal-and-external");
    git(
        &inner_repo,
        &["worktree", "remove", outside_wt.to_str().unwrap()],
    );

    // 9. Stale/missing worktree entry -> BROT505.
    let stale_wt = sandbox.join("stale-wt");
    git(
        &inner_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "stale-branch",
            stale_wt.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&stale_wt).unwrap();
    assert_hard_505("stale-worktree");
    git(&inner_repo, &["worktree", "prune"]);

    // 10. Linked worktree inside `target/` pointing to an external repo -> BROT505.
    let ext_repo = sb.dir.join("ext-repo");
    repo(&ext_repo);
    let ext_in_target = sandbox.join("ext-linked");
    git(
        &ext_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "ext-feat",
            ext_in_target.to_str().unwrap(),
        ],
    );
    assert_hard_505("external-repo-worktree");
    git(
        &ext_repo,
        &["worktree", "remove", ext_in_target.to_str().unwrap()],
    );

    // 11. Linked worktree inside `target/` pointing to the outer repo -> BROT505.
    let outer_in_target = sandbox.join("outer-linked");
    git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "outer-nested",
            outer_in_target.to_str().unwrap(),
        ],
    );
    assert_hard_505("outer-repo-worktree");
    git(
        &app,
        &["worktree", "remove", outer_in_target.to_str().unwrap()],
    );

    // 12. `ReversibleDirectory` plan on `wt/target` STILL refuses with BROT505!
    //     Use a separate sandbox DB so `obj_2` does not stay registered inside
    //     `sb` and trip step 6e when cleaning `obj_1` in step 13.
    {
        let sb_dir = Sandbox::new("sanity-self-contained-dir-plan");
        let brot_dir = |args: &[&str]| {
            let out = sb_dir
                .cmd(args)
                .env("CLAUDE_CODE_SESSION_ID", "s-self-contained-dir-plan")
                .output()
                .unwrap();
            (
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let target_dir = wt.join("target");
        let (c, out, err) = brot_dir(&[
            "object",
            "register",
            target_dir.to_str().unwrap(),
            "--type",
            "directory",
        ]);
        assert_eq!(c, 0, "stdout={out}\nstderr={err}");
        let (c, _out, err) = brot_dir(&[
            "object",
            "clean",
            "obj_1",
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT506:nested-repository",
            "--reason",
            "dir plan must refuse linked wt",
            "-o",
            "json",
        ]);
        assert_eq!(c, 5, "stderr={err}");
        let env: serde_json::Value = serde_json::from_str(&err).unwrap();
        assert_eq!(env["error"]["code"], "BROT505", "{env}");
    }

    // 13. Real clean of `obj_1` with `--override BROT506:ignored-repository` succeeds!
    let (c, out, err) = brot(&[
        "object",
        "clean",
        "obj_1",
        "--force-agent",
        "--override",
        "BROT506:ignored-repository",
        "--reason",
        "clean self-contained test worktrees",
        "--yes",
    ]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    assert!(!wt.exists(), "outer worktree removed cleanly");
}

/// Spin-off 1 Part 3 real-git e2e: running `brot object clean` when `cwd` is
/// inside the worktree being removed emits a non-blocking plan note (with
/// `(e.g. cd <primary>)`) in both `--dry-run` and real runs, while a sibling
/// prefix (`/wt2`) or outside directory emits no note.
#[test]
fn cwd_inside_vs_sibling_vs_outside_worktree_plan_note_e2e() {
    use support::brot::Sandbox;

    let sb = Sandbox::new("sanity-cwd-note");
    let origin = sb.dir.join("origin.git");
    let app = sb.dir.join("app");
    let wt = sb.dir.join("wt");
    let wt2 = sb.dir.join("wt2");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    repo(&app);
    git(&app, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&app, &["push", "-q", "-u", "origin", "main"]);
    git(
        &app,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    git(&wt, &["push", "-q", "-u", "origin", "topic"]);
    let sub = wt.join("nested");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&wt2).unwrap();

    let run_in = |cwd: &Path, args: &[&str]| {
        let out = sb
            .cmd_in(Some(cwd))
            .args(args)
            .env("CLAUDE_CODE_SESSION_ID", "s-cwd-note")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (c, _, err) = run_in(
        &app,
        &[
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
        ],
    );
    assert_eq!(c, 0, "{err}");

    // 1. Inside worktree root -> note present in table and JSON dry-run.
    let (c, out, err) = run_in(&wt, &["object", "clean", "obj_1", "--dry-run"]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    assert!(
        out.contains("inside the worktree being removed")
            && out.contains(&format!("(e.g. cd {})", app.display())),
        "{out}"
    );

    // 2. Inside subdirectory of worktree -> note present in JSON dry-run.
    let (c, out, err) = run_in(
        &sub,
        &["object", "clean", "obj_1", "--dry-run", "-o", "json"],
    );
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let notes = v["clean"]["objects"][0]["plan"]["notes"]
        .as_array()
        .expect("notes array");
    assert!(
        notes.iter().any(|n| n
            .as_str()
            .is_some_and(|s| s.contains("inside the worktree being removed"))),
        "{notes:?}"
    );

    // 3. Sibling `/wt2` and outside `/app` -> NO cwd note.
    for outside in [&wt2, &app] {
        let (c, out, err) = run_in(
            outside,
            &["object", "clean", "obj_1", "--dry-run", "-o", "json"],
        );
        assert_eq!(c, 0, "stdout={out}\nstderr={err}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(
            v["clean"]["objects"][0]["plan"].get("notes").is_none(),
            "outside {}: {v}",
            outside.display()
        );
    }

    // 4. Real run from inside the worktree still succeeds (non-blocking) and emits the note!
    let (c, out, err) = run_in(&sub, &["object", "clean", "obj_1", "--yes"]);
    assert_eq!(c, 0, "stdout={out}\nstderr={err}");
    assert!(
        out.contains("inside the worktree being removed")
            && out.contains(&format!("(e.g. cd {})", app.display())),
        "{out}"
    );
    assert!(!wt.exists(), "worktree was removed");
}

/// Spin-off 1 Part 2: `TempDirGuard` and `TempDb` remove their directories on
/// normal drop (including read-only contents) and preserve them when the
/// current thread is panicking.
#[test]
fn raii_temp_dir_and_temp_db_cleanup_on_drop_and_preserve_on_panic() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Normal drop removes TempDirGuard (even with read-only subdir/file).
    let dir_path = {
        let guard = support::temp_dir("raii-drop-dir");
        let ro_dir = guard.join("ro");
        std::fs::create_dir(&ro_dir).unwrap();
        let ro_file = ro_dir.join("file.txt");
        std::fs::write(&ro_file, "x").unwrap();
        std::fs::set_permissions(&ro_file, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let p = guard.to_path_buf();
        assert!(p.is_dir());
        p
    };
    assert!(
        !dir_path.exists(),
        "TempDirGuard must clean up on normal drop: {}",
        dir_path.display()
    );

    // 2. Normal drop removes TempDb and its enclosing directory.
    let db_dir = {
        let db = support::fresh_migrated_db("raii-drop-db");
        assert!(db.path().is_file());
        db.dir().to_path_buf()
    };
    assert!(
        !db_dir.exists(),
        "TempDb must clean up its enclosing directory on normal drop: {}",
        db_dir.display()
    );

    // 3. Panic drop preserves both TempDirGuard and TempDb on disk.
    let preserved_dir = std::sync::Arc::new(std::sync::Mutex::new(None));
    let preserved_db_dir = std::sync::Arc::new(std::sync::Mutex::new(None));
    let d1 = std::sync::Arc::clone(&preserved_dir);
    let d2 = std::sync::Arc::clone(&preserved_db_dir);
    let res = std::panic::catch_unwind(move || {
        let g = support::temp_dir("raii-panic-dir");
        let db = support::fresh_db("raii-panic-db");
        *d1.lock().unwrap() = Some(g.to_path_buf());
        *d2.lock().unwrap() = Some(db.dir().to_path_buf());
        panic!("intentional test panic to verify preservation");
    });
    assert!(res.is_err());
    let p_dir = preserved_dir.lock().unwrap().take().unwrap();
    let p_db_dir = preserved_db_dir.lock().unwrap().take().unwrap();
    assert!(
        p_dir.is_dir(),
        "TempDirGuard must be preserved on panic: {}",
        p_dir.display()
    );
    assert!(
        p_db_dir.is_dir(),
        "TempDb dir must be preserved on panic: {}",
        p_db_dir.display()
    );
    // Clean up the intentionally preserved panic fixtures so the sandbox stays spotless.
    support::cleanup_temp_dir(&p_dir);
    support::cleanup_temp_dir(&p_db_dir);
    assert!(!p_dir.exists());
    assert!(!p_db_dir.exists());
}
