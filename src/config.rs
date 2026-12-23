//! Finding and reading configuration files (design §13; R5.1–R5.3).
//!
//! This module only locates and parses files; every rule (known keys,
//! precedence, what a layer may set) lives in
//! [`bitrot_sanitation_core::config`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::config::{Config, ConfigSources, Layer, LayerTable};
use bitrot_sanitation_core::rules;
use bitrot_sanitation_core::{BrotError, ErrorCode};

use crate::paths::Dirs;

/// The configuration file name in every directory.
pub const FILE_NAME: &str = "brot_config.toml";

/// The `$XDG_CONFIG_DIRS` entries' `brot/brot_config.toml`, most important
/// first. Relative entries are ignored (the XDG spec requires absolute
/// ones); unset or empty means `/etc/xdg`.
#[must_use]
pub fn system_files(xdg_config_dirs: Option<OsString>) -> Vec<PathBuf> {
    let raw = xdg_config_dirs.filter(|v| !v.is_empty());
    let dirs: Vec<PathBuf> = match &raw {
        Some(v) => std::env::split_paths(v)
            .filter(|p| p.is_absolute())
            .collect(),
        None => Vec::new(),
    };
    let dirs = if dirs.is_empty() {
        vec![PathBuf::from("/etc/xdg")]
    } else {
        dirs
    };
    dirs.into_iter()
        .map(|d| d.join(crate::paths::TOOL_NAME).join(FILE_NAME))
        .collect()
}

/// The project file: the nearest `.brot/brot_config.toml` from `cwd` up to
/// the repository root (the nearest ancestor holding `.git`). Outside a
/// repository there is no project file.
#[must_use]
pub fn project_file(cwd: &Path) -> Option<PathBuf> {
    project_file_under(cwd, &|d| d.join(".git").exists())
}

/// [`project_file`] with the repository-root test passed in.
fn project_file_under(cwd: &Path, is_root: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let root = cwd.ancestors().find(|d| is_root(d))?;
    cwd.ancestors()
        .take_while(|d| d.starts_with(root))
        .map(|d| d.join(".brot").join(FILE_NAME))
        .find(|f| f.is_file())
}

/// The file an explicit configuration path (`--config` / `BROT_CONFIG`)
/// names: a relative one is read against `cwd`, or, without one, against
/// the process's directory (it is returned unchanged). The one rule
/// [`load`] and the hook's refresh hand-off both use (P08-T01).
#[must_use]
pub fn explicit_path(explicit: &Path, cwd: Option<&Path>) -> PathBuf {
    cwd.map_or_else(|| explicit.to_path_buf(), |c| c.join(explicit))
}

/// Read every layer and resolve the effective configuration. `explicit`
/// (`--config` / `BROT_CONFIG`) replaces the user file and must exist; a
/// relative one is read against `cwd`. Without a readable `cwd` no project
/// file is read.
///
/// # Errors
/// `BROT104` when a file cannot be read (or `explicit` is missing),
/// `BROT202` when one does not parse, `BROT203` for invalid values.
pub fn load(
    dirs: &Dirs,
    system: &[PathBuf],
    explicit: Option<&Path>,
    cwd: Option<&Path>,
) -> Result<Config, BrotError> {
    let mut layers = Vec::new();
    // Least important system file first: `resolve` keeps order within a layer.
    for path in system.iter().rev() {
        layers.extend(read_layer(Layer::System, path, false)?);
    }
    let explicit = explicit
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| explicit_path(p, cwd));
    match &explicit {
        Some(p) => layers.extend(read_layer(Layer::User, p, true)?),
        None => layers.extend(read_layer(Layer::User, &dirs.user_config(), false)?),
    }
    // One lookup: the file read here is the one the deny list protects
    // (review m1, P14).
    let project = cwd.and_then(project_file);
    if let Some(p) = &project {
        layers.extend(read_layer(Layer::Project, p, false)?);
    }
    let mut config = rules::resolve_config(&layers)?;
    config.sources = ConfigSources {
        system: system.to_vec(),
        explicit,
        project,
    };
    Ok(config)
}

fn read_layer(layer: Layer, path: &Path, required: bool) -> Result<Option<LayerTable>, BrotError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => return Ok(None),
        Err(e) => {
            return Err(BrotError::new(
                ErrorCode::ConfigUnreadable,
                format!("reading config {}: {e}", path.display()),
            ));
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| {
        BrotError::new(
            ErrorCode::ConfigParse,
            format!("config {} does not parse: it is not UTF-8", path.display()),
        )
    })?;
    let table: serde_json::Value = toml::from_str(&text).map_err(|e| {
        BrotError::new(
            ErrorCode::ConfigParse,
            format!("config {} does not parse: {}", path.display(), e.message()),
        )
    })?;
    Ok(Some(LayerTable {
        layer,
        origin: path.display().to_string(),
        table,
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use bitrot_sanitation_core::config::{DeleteMode, Trigger};

    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "brot-config-{label}-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    struct Fake(PathBuf);

    impl etcetera::BaseStrategy for Fake {
        fn home_dir(&self) -> &Path {
            &self.0
        }
        fn config_dir(&self) -> PathBuf {
            self.0.join("config")
        }
        fn data_dir(&self) -> PathBuf {
            self.0.join("data")
        }
        fn cache_dir(&self) -> PathBuf {
            self.0.join("cache")
        }
        fn state_dir(&self) -> Option<PathBuf> {
            None
        }
        fn runtime_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    fn dirs(root: &Path) -> Dirs {
        Dirs::from_strategy(&Fake(root.to_path_buf()))
    }

    #[test]
    fn system_files_follow_xdg_config_dirs_order() {
        assert_eq!(
            system_files(None),
            vec![PathBuf::from("/etc/xdg/brot/brot_config.toml")]
        );
        assert_eq!(
            system_files(Some("".into())),
            vec![PathBuf::from("/etc/xdg/brot/brot_config.toml")]
        );
        assert_eq!(
            system_files(Some("/a:relative:/b".into())),
            vec![
                PathBuf::from("/a/brot/brot_config.toml"),
                PathBuf::from("/b/brot/brot_config.toml")
            ]
        );
    }

    #[test]
    fn project_file_is_the_nearest_inside_the_repository() {
        let root = temp("project");
        let repo = root.join("repo");
        let deep = repo.join("a/b");
        fs::create_dir_all(&deep).unwrap();
        // Outside a repository: none, even with a file in cwd. Roots above
        // `root` are ignored, so this holds even when TMPDIR is itself
        // inside a work tree.
        write(&deep.join(".brot").join(FILE_NAME), "");
        let inside = |d: &Path| d.starts_with(&root) && d.join(".git").exists();
        assert_eq!(project_file_under(&deep, &inside), None);
        fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(
            project_file(&deep),
            Some(deep.join(".brot").join(FILE_NAME))
        );
        fs::remove_file(deep.join(".brot").join(FILE_NAME)).unwrap();
        assert_eq!(project_file(&deep), None);
        write(&repo.join(".brot").join(FILE_NAME), "");
        assert_eq!(
            project_file(&deep),
            Some(repo.join(".brot").join(FILE_NAME))
        );
        // Above the repository root: never read.
        fs::remove_file(repo.join(".brot").join(FILE_NAME)).unwrap();
        write(&root.join(".brot").join(FILE_NAME), "");
        assert_eq!(project_file(&deep), None);
    }

    #[test]
    fn a_worktree_git_file_also_marks_the_root() {
        let root = temp("worktree");
        fs::create_dir_all(root.join("sub")).unwrap();
        write(&root.join(".git"), "gitdir: /elsewhere\n");
        write(&root.join(".brot").join(FILE_NAME), "");
        assert_eq!(
            project_file(&root.join("sub")),
            Some(root.join(".brot").join(FILE_NAME))
        );
    }

    #[test]
    fn layers_merge_with_project_highest() {
        let root = temp("layers");
        let d = dirs(&root);
        let system = root.join("etc/brot").join(FILE_NAME);
        write(&system, "[delete]\nmode = \"hard\"\n");
        write(&d.user_config(), "[evaluate]\ntriggers = [\"on-demand\"]\n");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(
            &repo.join(".brot").join(FILE_NAME),
            "[delete]\nmode = \"trash\"\n",
        );
        let c = load(&d, std::slice::from_ref(&system), None, Some(&repo)).unwrap();
        assert_eq!(c.evaluate.triggers, vec![Trigger::OnDemand]);
        assert_eq!(c.delete.mode, DeleteMode::Trash);
        assert_eq!(
            c.origins["delete.mode"],
            repo.join(".brot").join(FILE_NAME).display().to_string()
        );
    }

    #[test]
    fn the_first_xdg_config_dir_wins() {
        let root = temp("system-order");
        let first = root.join("first/brot").join(FILE_NAME);
        let second = root.join("second/brot").join(FILE_NAME);
        write(&first, "[liveness]\nstale-after = \"1h\"\n");
        write(
            &second,
            "[liveness]\nstale-after = \"2h\"\n[delete]\nmode = \"trash\"\n",
        );
        let c = load(&dirs(&root), &[first, second], None, Some(&root)).unwrap();
        assert_eq!(c.liveness.stale_after.text, "1h");
        assert_eq!(
            c.delete.mode,
            DeleteMode::Trash,
            "a lower file still contributes"
        );
    }

    #[test]
    fn missing_default_files_are_skipped() {
        let root = temp("missing");
        let mut c = load(&dirs(&root), &[root.join("nope.toml")], None, Some(&root)).unwrap();
        assert_eq!(c.sources.system, [root.join("nope.toml")]);
        c.sources = ConfigSources::default();
        assert_eq!(c, Config::default());
    }

    /// Review M1 and m1 (P14): the load records the files it used, for the
    /// deny list: the system files, the explicit file resolved against
    /// `cwd` as it was read, and the project file its one lookup found.
    #[test]
    fn the_load_records_the_files_it_used() {
        let root = temp("sources");
        let d = dirs(&root);
        let system = root.join("etc/brot").join(FILE_NAME);
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let project = repo.join(".brot").join(FILE_NAME);
        write(&project, "");
        write(&repo.join("my.toml"), "");
        let c = load(
            &d,
            std::slice::from_ref(&system),
            Some(Path::new("my.toml")),
            Some(&repo),
        )
        .unwrap();
        assert_eq!(c.sources.system, std::slice::from_ref(&system));
        assert_eq!(c.sources.explicit, Some(repo.join("my.toml")));
        assert_eq!(c.sources.project, Some(project));
        assert_eq!(
            c.sources.protected(),
            [system, repo.join("my.toml"), repo.join(".brot")]
        );
        // No explicit file, no project file: neither is recorded.
        let c = load(&d, &[], None, Some(&root)).unwrap();
        assert_eq!(c.sources, ConfigSources::default());
    }

    #[test]
    fn explicit_file_replaces_the_user_file_and_must_exist() {
        let root = temp("explicit");
        let d = dirs(&root);
        write(&d.user_config(), "[liveness]\nstale-after = \"1h\"\n");
        let explicit = root.join("other.toml");
        write(&explicit, "[delete]\nmode = \"trash\"\n");
        let c = load(&d, &[], Some(&explicit), Some(&root)).unwrap();
        assert_eq!(c.delete.mode, DeleteMode::Trash);
        assert_eq!(c.liveness.stale_after.text, "6h", "user file not read");
        let e = load(&d, &[], Some(&root.join("absent.toml")), Some(&root)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigUnreadable);
    }

    #[test]
    fn parse_failures_and_invalid_values_have_their_codes() {
        let root = temp("codes");
        let d = dirs(&root);
        write(&d.user_config(), "[evaluate\n");
        let e = load(&d, &[], None, Some(&root)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigParse);
        assert!(e.message.contains(FILE_NAME), "{}", e.message);
        fs::write(d.user_config(), [0x5b, 0xff, 0xfe, 0x5d]).unwrap();
        let e = load(&d, &[], None, Some(&root)).unwrap_err();
        assert_eq!(
            e.code,
            ErrorCode::ConfigParse,
            "not UTF-8 is a parse error: {e:?}"
        );
        write(&d.user_config(), "[evaluate]\ntriggers = [\"scheduled\"]\n");
        let e = load(&d, &[], None, Some(&root)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid);
        // A directory where the file should be cannot be read.
        fs::remove_file(d.user_config()).unwrap();
        fs::create_dir_all(d.user_config()).unwrap();
        let e = load(&d, &[], None, Some(&root)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigUnreadable);
    }
}
