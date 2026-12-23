//! `<db-dir>` (design §9 "Identifiers") and the `CleanEnv` the facade
//! builds once per run.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use bitrot_sanitation::clean_env::clean_env;
use bitrot_sanitation::paths::{Dirs, db_dir};

/// A database reached through a symlink has one `<db-dir>`: the target's
/// directory, with the final component followed.
#[test]
fn db_dir_follows_the_final_symlink() {
    let base = support::temp_dir("db-dir");
    std::fs::create_dir_all(base.join("real")).unwrap();
    std::fs::write(base.join("real/brot.db"), b"").unwrap();
    std::os::unix::fs::symlink(base.join("real/brot.db"), base.join("link.db")).unwrap();
    assert_eq!(db_dir(&base.join("link.db")).unwrap(), base.join("real"));
    assert_eq!(
        db_dir(&base.join("real/brot.db")).unwrap(),
        base.join("real")
    );
    // Not created yet: through its parent, or as given.
    assert_eq!(
        db_dir(&base.join("real/new.db")).unwrap(),
        base.join("real")
    );
    assert_eq!(
        db_dir(&base.join("absent/new.db")).unwrap(),
        base.join("absent")
    );
}

#[test]
fn the_clean_env_names_the_resolved_paths() {
    let base = support::temp_dir("clean-env");
    std::fs::create_dir_all(base.join("real")).unwrap();
    std::fs::write(base.join("real/brot.db"), b"").unwrap();
    std::os::unix::fs::symlink(base.join("real"), base.join("data")).unwrap();
    let dirs = Dirs::from_process_env().unwrap();
    let env = clean_env(&dirs, &base.join("data/brot.db"), base.to_path_buf()).unwrap();
    assert_eq!(env.db_dir, base.join("real"));
    assert_eq!(env.db_file, base.join("real/brot.db"));
    assert_eq!(env.central_area(), base.join("real/quarantine"));
    assert_eq!(env.locks_dir(), base.join("real/locks"));
    assert_eq!(
        env.beside_area_name(),
        format!(".brot-quarantine-{}", env.uid)
    );
    assert_eq!(env.home, base.path());
    // The files the load used come from the load (review M1, P14).
    assert_eq!(env.config_paths, [dirs.config_dir().to_path_buf()]);
}

/// `brot <args>` in `cwd` with a session, and `BROT_CONFIG` when given:
/// the exit code and stderr.
fn run_in(
    sb: &support::brot::Sandbox,
    cwd: &std::path::Path,
    brot_config: Option<&str>,
    args: &[&str],
) -> (i32, String) {
    let mut c = sb.cmd_in(Some(cwd));
    c.args(args).env("CODEX_THREAD_ID", "s-deny-config");
    if let Some(v) = brot_config {
        c.env("BROT_CONFIG", v);
    }
    let out = c.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A directory object `work/<name>` holding `my.toml`, registered and
/// validated; returns the sandbox, `work/` and the object's ID.
fn config_holder(label: &str) -> (support::brot::Sandbox, std::path::PathBuf, String) {
    let sb = support::brot::Sandbox::new(label);
    let work = sb.dir.join("work");
    let d = work.join("d");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("my.toml"), "# a config\n").unwrap();
    std::fs::write(d.join("data.txt"), "x\n").unwrap();
    std::fs::write(work.join("outside.toml"), "# a config\n").unwrap();
    let (c, err) = run_in(
        &sb,
        &work,
        None,
        &[
            "object",
            "register",
            d.to_str().unwrap(),
            "--type",
            "directory",
        ],
    );
    assert_eq!(c, 0, "{err}");
    let (c, err) = run_in(&sb, &work, None, &["object", "validate", "obj_1"]);
    assert_eq!(c, 0, "{err}");
    (sb, work, "obj_1".to_owned())
}

/// Review M1 (P14): the file `--config <PATH>` names is the one the run
/// loads, so the deny list protects it: a clean of the directory holding
/// it refuses with `BROT505` naming it, given absolute or relative. The
/// control run without `--config` plans the clean.
#[test]
fn the_config_file_named_by_the_flag_is_protected() {
    let (sb, work, id) = config_holder("deny-config-flag");
    let (c, err) = run_in(&sb, &work, None, &["object", "clean", &id, "--dry-run"]);
    assert_eq!(c, 0, "control: {err}");
    let abs = work.join("d/my.toml");
    for given in [abs.to_str().unwrap(), "d/my.toml"] {
        let (c, err) = run_in(
            &sb,
            &work,
            None,
            &["object", "clean", &id, "--dry-run", "--config", given],
        );
        assert_eq!(c, 5, "{given}: {err}");
        assert!(err.contains("BROT505"), "{given}: {err}");
        assert!(err.contains("my.toml"), "{given}: {err}");
    }
    assert!(abs.is_file());
}

/// Review m3 (P14): a relative `BROT_CONFIG` is read against the working
/// directory for the deny list too, as the load reads it: a clean is
/// planned (no `BROT000`), and a clean of the directory holding that file
/// refuses with `BROT505` naming it.
#[test]
fn a_relative_brot_config_is_resolved_against_the_working_directory() {
    let (sb, work, id) = config_holder("deny-config-env");
    let (c, err) = run_in(
        &sb,
        &work,
        Some("outside.toml"),
        &["object", "clean", &id, "--dry-run"],
    );
    assert_eq!(c, 0, "{err}");
    let (c, err) = run_in(
        &sb,
        &work,
        Some("d/my.toml"),
        &["object", "clean", &id, "--dry-run"],
    );
    assert_eq!(c, 5, "{err}");
    assert!(err.contains("BROT505"), "{err}");
    assert!(err.contains("my.toml"), "{err}");
}

/// Review m8 (P14), not slow: the project file the run loads reaches the
/// deny list. The object is a subdirectory of a repository root (a root
/// itself refuses as a primary repository root, whatever was loaded) that
/// holds `.brot/brot_config.toml`. Run from inside it, the clean refuses
/// with `BROT505` naming that `.brot`; run from outside the repository,
/// the same `.brot` is an ordinary directory and the clean is planned.
#[test]
fn the_loaded_project_file_reaches_the_deny_list() {
    let sb = support::brot::Sandbox::new("deny-project");
    let repo = sb.dir.join("work/repo");
    let sub = repo.join("sub");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(sub.join(".brot")).unwrap();
    std::fs::write(sub.join(".brot/brot_config.toml"), "# project\n").unwrap();
    std::fs::write(sub.join("data.txt"), "x\n").unwrap();
    let outside = sb.dir.join("work");
    let (c, err) = run_in(
        &sb,
        &outside,
        None,
        &[
            "object",
            "register",
            sub.to_str().unwrap(),
            "--type",
            "directory",
        ],
    );
    assert_eq!(c, 0, "{err}");
    let (c, err) = run_in(&sb, &outside, None, &["object", "validate", "obj_1"]);
    assert_eq!(c, 0, "{err}");
    let (c, err) = run_in(
        &sb,
        &outside,
        None,
        &["object", "clean", "obj_1", "--dry-run"],
    );
    assert_eq!(c, 0, "control: {err}");
    let (c, err) = run_in(&sb, &sub, None, &["object", "clean", "obj_1", "--dry-run"]);
    assert_eq!(c, 5, "{err}");
    assert!(err.contains("BROT505"), "{err}");
    assert!(err.contains(".brot"), "{err}");
}
