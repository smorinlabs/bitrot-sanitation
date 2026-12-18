//! Delete-mode resolution (design §9.5, FR-DEL-10; P05, P23). Lane B.

use crate::config::{Config, DeleteMode};
use crate::error::{BrotError, ErrorCode};

fn invalid_mode(
    from_flag: bool,
    from: &str,
    mode: DeleteMode,
    type_label: &str,
    allowed: Option<&[DeleteMode]>,
) -> BrotError {
    let code = if from_flag {
        ErrorCode::Usage
    } else {
        ErrorCode::ConfigInvalid
    };
    let message = match allowed {
        Some(list) => {
            let names: Vec<&str> = list.iter().map(|m| m.as_str()).collect();
            format!(
                "{from} is '{}', which is not valid for {type_label} objects (allowed: {})",
                mode.as_str(),
                names.join(", ")
            )
        }
        None => format!(
            "{from} is '{}', which does not apply to {type_label} objects",
            mode.as_str()
        ),
    };
    BrotError::new(code, message)
}

/// The delete mode for one object: `--mode`, then `[delete.mode-by-type]`,
/// then the type's default (`delete.mode` for `file`/`directory`, `archive`
/// for `worktree`, `backup-ref` for local `branch`, `backup-ref` for GitHub
/// remote `branch` and `print` for non-GitHub remote `branch` via
/// `remote-branch` config key, `close` for `pr`, and `None` for `cloud` and
/// `custom`).
///
/// # Errors
/// - `BROT201` when `--mode` names a mode not valid for this object type.
/// - `BROT203` when config names an invalid mode for this object type, or
///   `trash` is selected where the platform Trash is not supported.
pub fn resolve(
    flag: Option<DeleteMode>,
    type_key: &str,
    remote_branch: bool,
    github_remote: bool,
    config: &Config,
    trash_supported: bool,
) -> Result<Option<DeleteMode>, BrotError> {
    let (config_key, type_label) = if type_key == "branch" && remote_branch {
        ("remote-branch", "remote branch")
    } else {
        (type_key, type_key)
    };

    let Some(allowed) = DeleteMode::allowed_for_type(config_key) else {
        return match flag {
            Some(m) => Err(invalid_mode(true, "--mode", m, type_label, None)),
            None => Ok(None),
        };
    };

    let (mode, from, from_flag) = match (flag, config.delete.mode_by_type.get(config_key)) {
        (Some(m), _) => (Some(m), "--mode".to_owned(), true),
        (None, Some(m)) => (Some(*m), format!("delete.mode-by-type.{config_key}"), false),
        (None, None) => match config_key {
            "file" | "directory" => (Some(config.delete.mode), "delete.mode".to_owned(), false),
            "worktree" => (Some(DeleteMode::Archive), "default".to_owned(), false),
            "branch" => (Some(DeleteMode::BackupRef), "default".to_owned(), false),
            "remote-branch" => (
                Some(if github_remote {
                    DeleteMode::BackupRef
                } else {
                    DeleteMode::Print
                }),
                "default".to_owned(),
                false,
            ),
            "pr" => (Some(DeleteMode::Close), "default".to_owned(), false),
            _ => (None, String::new(), false),
        },
    };

    let Some(mode) = mode else {
        return Ok(None);
    };

    if !allowed.contains(&mode) {
        return Err(invalid_mode(
            from_flag,
            &from,
            mode,
            type_label,
            Some(allowed),
        ));
    }

    if mode == DeleteMode::Trash && !trash_supported {
        return Err(BrotError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "{from} is 'trash', which is supported on macOS only; use 'quarantine' or 'hard'"
            ),
        ));
    }

    Ok(Some(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(global: DeleteMode, per_type: &[(&str, DeleteMode)]) -> Config {
        let mut c = Config::default();
        c.delete.mode = global;
        for (k, m) in per_type {
            c.delete.mode_by_type.insert((*k).to_owned(), *m);
        }
        c
    }

    /// P05-TS19: flag, then per-type key, then global key, then quarantine.
    #[test]
    fn ts19_mode_precedence_is_flag_type_key_global_default() {
        let d = Config::default();
        assert_eq!(
            resolve(None, "file", false, false, &d, true),
            Ok(Some(DeleteMode::Quarantine))
        );
        let c = config(DeleteMode::Hard, &[]);
        assert_eq!(
            resolve(None, "file", false, false, &c, true),
            Ok(Some(DeleteMode::Hard))
        );
        let c = config(DeleteMode::Hard, &[("directory", DeleteMode::Trash)]);
        assert_eq!(
            resolve(None, "directory", false, false, &c, true),
            Ok(Some(DeleteMode::Trash))
        );
        assert_eq!(
            resolve(None, "file", false, false, &c, true),
            Ok(Some(DeleteMode::Hard))
        );
        assert_eq!(
            resolve(
                Some(DeleteMode::Quarantine),
                "directory",
                false,
                false,
                &c,
                true
            ),
            Ok(Some(DeleteMode::Quarantine))
        );
    }

    /// P05-TS19: `trash` where there is no Trash (Linux) is `BROT203`, from
    /// the flag and from a key alike.
    #[test]
    fn ts19_trash_without_a_trash_is_brot203() {
        let e = resolve(
            Some(DeleteMode::Trash),
            "file",
            false,
            false,
            &Config::default(),
            false,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid);
        let c = config(DeleteMode::Trash, &[]);
        let e = resolve(None, "directory", false, false, &c, false).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid);
        assert!(e.message.contains("delete.mode"), "{e:?}");
    }

    /// P23-TS01 & P31-TS01: per-object-type mode resolution across `file`,
    /// `directory`, `worktree`, local and remote `branch`, `pr`, `cloud`, and
    /// `custom`; invalid `--mode` fails with `BROT201` and invalid config
    /// fails with `BROT203`.
    #[test]
    fn p23_ts01_mode_resolution_per_object_type() {
        let d = Config::default();

        // Worktree: default `archive` (P28), selectable `archive` / `backup-ref` / `hard`.
        assert_eq!(
            resolve(None, "worktree", false, false, &d, true),
            Ok(Some(DeleteMode::Archive))
        );
        assert_eq!(
            resolve(
                Some(DeleteMode::Archive),
                "worktree",
                false,
                false,
                &d,
                true
            ),
            Ok(Some(DeleteMode::Archive))
        );
        assert_eq!(
            resolve(
                Some(DeleteMode::BackupRef),
                "worktree",
                false,
                false,
                &d,
                true
            ),
            Ok(Some(DeleteMode::BackupRef))
        );
        assert_eq!(
            resolve(Some(DeleteMode::Hard), "worktree", false, false, &d, true),
            Ok(Some(DeleteMode::Hard))
        );
        let wt_cfg = config(
            DeleteMode::Quarantine,
            &[("worktree", DeleteMode::BackupRef)],
        );
        assert_eq!(
            resolve(None, "worktree", false, false, &wt_cfg, true),
            Ok(Some(DeleteMode::BackupRef))
        );
        assert_eq!(
            resolve(
                Some(DeleteMode::Hard),
                "worktree",
                false,
                false,
                &wt_cfg,
                true
            ),
            Ok(Some(DeleteMode::Hard))
        );
        for bad in [
            DeleteMode::Quarantine,
            DeleteMode::Trash,
            DeleteMode::Print,
            DeleteMode::Close,
        ] {
            let e = resolve(Some(bad), "worktree", false, false, &d, true).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "worktree + {bad}: {e:?}");
        }

        // Local branch: default `backup-ref`, selectable `backup-ref` / `hard`.
        assert_eq!(
            resolve(None, "branch", false, false, &d, true),
            Ok(Some(DeleteMode::BackupRef))
        );
        assert_eq!(
            resolve(
                Some(DeleteMode::BackupRef),
                "branch",
                false,
                false,
                &d,
                true
            ),
            Ok(Some(DeleteMode::BackupRef))
        );
        assert_eq!(
            resolve(Some(DeleteMode::Hard), "branch", false, false, &d, true),
            Ok(Some(DeleteMode::Hard))
        );
        let br_cfg = config(DeleteMode::Quarantine, &[("branch", DeleteMode::Hard)]);
        assert_eq!(
            resolve(None, "branch", false, false, &br_cfg, true),
            Ok(Some(DeleteMode::Hard))
        );
        assert_eq!(
            resolve(
                Some(DeleteMode::BackupRef),
                "branch",
                false,
                false,
                &br_cfg,
                true
            ),
            Ok(Some(DeleteMode::BackupRef))
        );
        for bad in [
            DeleteMode::Quarantine,
            DeleteMode::Trash,
            DeleteMode::Archive,
            DeleteMode::Print,
            DeleteMode::Close,
        ] {
            let e = resolve(Some(bad), "branch", false, false, &d, true).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "branch + {bad}: {e:?}");
        }

        // Remote branch (P31): default `backup-ref` for GitHub remotes, `print`
        // for non-GitHub remotes; selectable `backup-ref` / `print` / `hard`;
        // local `branch` config does NOT affect remote branches, and
        // `remote-branch` config does NOT affect local branches.
        assert_eq!(
            resolve(None, "branch", true, true, &d, true),
            Ok(Some(DeleteMode::BackupRef))
        );
        assert_eq!(
            resolve(None, "branch", true, false, &d, true),
            Ok(Some(DeleteMode::Print))
        );
        assert_eq!(
            resolve(None, "branch", true, true, &br_cfg, true),
            Ok(Some(DeleteMode::BackupRef))
        );
        assert_eq!(
            resolve(None, "branch", true, false, &br_cfg, true),
            Ok(Some(DeleteMode::Print))
        );
        let rb_cfg = config(
            DeleteMode::Quarantine,
            &[("remote-branch", DeleteMode::Print)],
        );
        assert_eq!(
            resolve(None, "branch", true, true, &rb_cfg, true),
            Ok(Some(DeleteMode::Print))
        );
        assert_eq!(
            resolve(None, "branch", false, false, &rb_cfg, true),
            Ok(Some(DeleteMode::BackupRef))
        );
        for ok in [DeleteMode::BackupRef, DeleteMode::Print, DeleteMode::Hard] {
            assert_eq!(
                resolve(Some(ok), "branch", true, true, &rb_cfg, true),
                Ok(Some(ok))
            );
            assert_eq!(
                resolve(Some(ok), "branch", true, false, &d, true),
                Ok(Some(ok))
            );
        }
        for bad in [
            DeleteMode::Quarantine,
            DeleteMode::Trash,
            DeleteMode::Archive,
            DeleteMode::Close,
        ] {
            let e = resolve(Some(bad), "branch", true, true, &d, true).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "remote branch + {bad}: {e:?}");
            let bad_cfg = config(DeleteMode::Quarantine, &[("remote-branch", bad)]);
            let e = resolve(None, "branch", true, true, &bad_cfg, true).unwrap_err();
            assert_eq!(
                e.code,
                ErrorCode::ConfigInvalid,
                "remote branch cfg {bad}: {e:?}"
            );
        }

        // PR: default `close`, selectable `close` only.
        assert_eq!(
            resolve(None, "pr", false, false, &d, true),
            Ok(Some(DeleteMode::Close))
        );
        assert_eq!(
            resolve(Some(DeleteMode::Close), "pr", false, false, &d, true),
            Ok(Some(DeleteMode::Close))
        );
        for bad in [
            DeleteMode::Quarantine,
            DeleteMode::Trash,
            DeleteMode::Hard,
            DeleteMode::Archive,
            DeleteMode::BackupRef,
            DeleteMode::Print,
        ] {
            let e = resolve(Some(bad), "pr", false, false, &d, true).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "pr + {bad}: {e:?}");
        }

        // File/directory reject non-path modes from flag (BROT201) and config (BROT203).
        for ty in ["file", "directory"] {
            for bad in [
                DeleteMode::Archive,
                DeleteMode::BackupRef,
                DeleteMode::Print,
                DeleteMode::Close,
            ] {
                let e = resolve(Some(bad), ty, false, false, &d, true).unwrap_err();
                assert_eq!(e.code, ErrorCode::Usage, "{ty} + {bad}: {e:?}");
                let bad_cfg = config(DeleteMode::Quarantine, &[(ty, bad)]);
                let e = resolve(None, ty, false, false, &bad_cfg, true).unwrap_err();
                assert_eq!(e.code, ErrorCode::ConfigInvalid, "{ty} cfg {bad}: {e:?}");
            }
        }

        // Cloud and custom have no selectable mode: None -> Ok(None), flag -> BROT201.
        for ty in ["cloud", "custom"] {
            assert_eq!(resolve(None, ty, false, false, &d, true), Ok(None));
            let e = resolve(Some(DeleteMode::Hard), ty, false, false, &d, true).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "{ty} + hard: {e:?}");
        }
    }
}
