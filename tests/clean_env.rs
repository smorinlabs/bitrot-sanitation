//! `<db-dir>` (design §9 "Identifiers") and the `CleanEnv` the facade
//! builds once per run.
mod support;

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
    let env = clean_env(
        &dirs,
        &base.join("data/brot.db"),
        base.clone(),
        Some(base.join("xdg").into_os_string()),
        Some(&base.join("cfg.toml")),
        Some(&base.join("proj/.brot/brot_config.toml")),
    )
    .unwrap();
    assert_eq!(env.db_dir, base.join("real"));
    assert_eq!(env.db_file, base.join("real/brot.db"));
    assert_eq!(env.central_area(), base.join("real/quarantine"));
    assert_eq!(env.locks_dir(), base.join("real/locks"));
    assert_eq!(
        env.beside_area_name(),
        format!(".brot-quarantine-{}", env.uid)
    );
    assert_eq!(env.home, base);
    assert!(env.config_paths.contains(&base.join("cfg.toml")));
    assert!(env.config_paths.contains(&dirs.config_dir().to_path_buf()));
    // The loaded project file's `.brot/` directory (P14).
    assert!(env.config_paths.contains(&base.join("proj/.brot")));
}
