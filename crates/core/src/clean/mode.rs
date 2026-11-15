//! Delete-mode resolution (design §9.5, FR-DEL-10). Lane B.

use crate::config::{Config, DeleteMode};
use crate::error::{BrotError, ErrorCode};

/// The mode for one object: the `--mode` flag, then the per-type key,
/// then the global key, then `quarantine`. `Ok(None)` for every type but
/// `file` and `directory` (`mode: not applicable`).
///
/// # Errors
/// `BROT203` for `trash` where the Trash is not supported.
pub fn resolve(
    flag: Option<DeleteMode>,
    type_key: &str,
    config: &Config,
    trash_supported: bool,
) -> Result<Option<DeleteMode>, BrotError> {
    if !matches!(type_key, "file" | "directory") {
        return Ok(None);
    }
    let (mode, from) = match (flag, config.delete.mode_by_type.get(type_key)) {
        (Some(m), _) => (m, "--mode".to_owned()),
        (None, Some(m)) => (*m, format!("delete.mode-by-type.{type_key}")),
        (None, None) => (config.delete.mode, "delete.mode".to_owned()),
    };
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
            resolve(None, "file", &d, true),
            Ok(Some(DeleteMode::Quarantine))
        );
        let c = config(DeleteMode::Hard, &[]);
        assert_eq!(resolve(None, "file", &c, true), Ok(Some(DeleteMode::Hard)));
        let c = config(DeleteMode::Hard, &[("directory", DeleteMode::Trash)]);
        assert_eq!(
            resolve(None, "directory", &c, true),
            Ok(Some(DeleteMode::Trash))
        );
        assert_eq!(resolve(None, "file", &c, true), Ok(Some(DeleteMode::Hard)));
        assert_eq!(
            resolve(Some(DeleteMode::Quarantine), "directory", &c, true),
            Ok(Some(DeleteMode::Quarantine))
        );
    }

    /// P05-TS19: `trash` where there is no Trash (Linux) is `BROT203`, from
    /// the flag and from a key alike.
    #[test]
    fn ts19_trash_without_a_trash_is_brot203() {
        let e = resolve(Some(DeleteMode::Trash), "file", &Config::default(), false).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid);
        let c = config(DeleteMode::Trash, &[]);
        let e = resolve(None, "directory", &c, false).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid);
        assert!(e.message.contains("delete.mode"), "{e:?}");
    }

    /// P05-TS19: other types have no mode; the flag is accepted and has no
    /// effect (`mode: not applicable`), even `trash` where there is none.
    #[test]
    fn ts19_other_types_have_no_mode() {
        for key in ["worktree", "branch", "pr", "custom", "cloud"] {
            assert_eq!(
                resolve(Some(DeleteMode::Trash), key, &Config::default(), false),
                Ok(None),
                "{key}"
            );
        }
    }
}
