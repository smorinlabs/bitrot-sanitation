//! Production OS adapter for [`SkillInstallPort`] (`brot skill status`,
//! `install`, `uninstall`).
//!
//! Safety guarantees:
//! - Keeps OS [`PathBuf`] values verbatim without lossy string conversion (`M7`).
//! - Checks every managed component (including `skills/brot` parent dirs) for
//!   symlinks and refuses any write or removal through a symlink (`C1`, `H1`).
//! - Serializes cooperating writers via an advisory `flock` lock under
//!   `$XDG_STATE_HOME/brot/locks/skill.lock` and revalidates [`ExpectedPrior`]
//!   under lock before committing (`H5`).
//! - Creates temporary files `0600` with `create_new(true)`, retries on
//!   collision, attaches cleanup ownership ONLY after creation succeeds, sets
//!   final permissions before `sync_all` + `rename`, and syncs the parent
//!   directory (`H6`).
//! - Reads non-blocking with a 1 MiB cap and never quotes file contents in
//!   error messages (`M6`, `src/harness_config.rs` parity).

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::skill::install::{
    ExpectedPrior, FileState, HarnessTargetPaths, SkillInstallPort,
};
use bitrot_sanitation_core::skill::json_hooks::MAX_SETTINGS_BYTES;
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// Maximum bytes read or written for a single skill or hook file (1 MiB).
const MAX_FILE_BYTES: u64 = MAX_SETTINGS_BYTES as u64;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolved harness root directories for `brot skill status|install|uninstall`.
#[derive(Debug, Clone)]
pub struct SystemSkillInstall {
    home: Option<PathBuf>,
    claude_code: Option<PathBuf>,
    codex: Option<PathBuf>,
    muse_config: Option<PathBuf>,
    muse_data: Option<PathBuf>,
    opencode: Option<PathBuf>,
    antigravity: Option<PathBuf>,
    workspace: Option<PathBuf>,
    lock_dir: Option<PathBuf>,
}

impl SystemSkillInstall {
    /// Resolve harness locations from `var` (the process environment or a test
    /// table) plus optional working directory for `--project`.
    #[must_use]
    pub fn from_env(var: impl Fn(&str) -> Option<OsString>, cwd: Option<PathBuf>) -> Self {
        let get = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = get("HOME");
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        let config_home = get("XDG_CONFIG_HOME").or_else(|| under_home(".config"));
        let data_home = get("XDG_DATA_HOME").or_else(|| under_home(".local/share"));
        let state_home = get("XDG_STATE_HOME").or_else(|| under_home(".local/state"));
        let workspace = cwd.map(|c| resolve_workspace_root(&c));
        Self {
            claude_code: get("CLAUDE_CONFIG_DIR").or_else(|| under_home(".claude")),
            codex: get("CODEX_HOME").or_else(|| under_home(".codex")),
            muse_config: config_home.as_ref().map(|d| d.join("muse")),
            muse_data: data_home.map(|d| d.join("muse")),
            opencode: get("OPENCODE_CONFIG_DIR")
                .or_else(|| config_home.map(|d| d.join("opencode"))),
            antigravity: under_home(".gemini/config"),
            lock_dir: state_home.map(|d| d.join("brot/locks")),
            home,
            workspace,
        }
    }

    fn user_shared_skill_path(&self) -> Option<PathBuf> {
        self.home
            .as_ref()
            .map(|h| h.join(".agents/skills/brot/SKILL.md"))
    }

    fn is_user_detected(&self, harness: Harness) -> bool {
        match harness {
            Harness::ClaudeCode => self.claude_code.as_deref().is_some_and(Path::is_dir),
            Harness::Codex => self.codex.as_deref().is_some_and(Path::is_dir),
            Harness::Muse => {
                self.muse_config.as_deref().is_some_and(Path::is_dir)
                    || self.muse_data.as_deref().is_some_and(Path::is_dir)
            }
            Harness::OpenCode => self.opencode.as_deref().is_some_and(Path::is_dir),
            Harness::Antigravity => self.antigravity.as_deref().is_some_and(Path::is_dir),
            Harness::Other => false,
        }
    }

    /// The verified base root above `path` from which every descendant path
    /// component must be checked for symlinks (`C1`, `H1`).
    fn managed_root_for(&self, path: &Path) -> Option<&Path> {
        let candidates: [Option<&Path>; 7] = [
            self.workspace.as_deref(),
            self.claude_code.as_deref(),
            self.codex.as_deref(),
            self.opencode.as_deref(),
            self.antigravity.as_deref(),
            self.muse_config.as_deref(),
            self.home.as_deref(),
        ];
        // Pick the deepest matching root so we check every managed child
        // component beneath it (e.g. `.agents`, `skills`, `brot`, `SKILL.md`).
        candidates
            .into_iter()
            .flatten()
            .filter(|root| path.starts_with(root) && path != *root)
            .max_by_key(|root| root.components().count())
    }

    /// Check whether `path` or any managed parent component beneath its root is
    /// a symlink (`C1`, `H1`).
    fn detect_symlink(&self, path: &Path) -> Result<Option<bool>, String> {
        let Some(root) = self.managed_root_for(path) else {
            return match fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_symlink() => Ok(Some(false)),
                Ok(_) => Ok(None),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("cannot stat {} ({})", path.display(), e.kind())),
            };
        };

        // Check the root itself ONLY when it is a harness-owned dotdir (e.g.
        // `~/.claude` or `~/.gemini/config` symlinked somewhere else? Actually
        // check every component strictly under `home` or `workspace`!).
        let base = if self
            .workspace
            .as_deref()
            .is_some_and(|ws| path.starts_with(ws) && path != ws)
        {
            self.workspace.as_deref().unwrap_or(root)
        } else if self
            .home
            .as_deref()
            .is_some_and(|h| path.starts_with(h) && path != h)
        {
            self.home.as_deref().unwrap_or(root)
        } else {
            root
        };

        let Ok(rel) = path.strip_prefix(base) else {
            return Ok(None);
        };
        let mut cur = base.to_path_buf();
        let components: Vec<_> = rel.components().collect();
        for (idx, comp) in components.iter().enumerate() {
            cur.push(comp);
            let is_final = idx + 1 == components.len();
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Ok(Some(!is_final));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // Ancestor or final file doesn't exist yet.
                    return Ok(None);
                }
                Err(e) => {
                    return Err(format!("cannot stat {} ({})", cur.display(), e.kind()));
                }
            }
        }
        Ok(None)
    }

    /// Acquire an exclusive advisory lock serializing concurrent `brot skill`
    /// read-modify-write operations (`H5`).
    fn acquire_skill_lock(&self) -> Result<Option<SkillLockGuard>, BrotError> {
        #[cfg(unix)]
        {
            let Some(dir) = &self.lock_dir else {
                return Ok(None);
            };
            fs::create_dir_all(dir).map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("creating lock directory {}: {}", dir.display(), e.kind()),
                )
            })?;
            let lock_path = dir.join("skill.lock");
            use std::os::unix::fs::OpenOptionsExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&lock_path)
                .map_err(|e| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!("opening lock {}: {}", lock_path.display(), e.kind()),
                    )
                })?;
            rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("locking {}: {e}", lock_path.display()),
                )
            })?;
            Ok(Some(SkillLockGuard { _file: file }))
        }
        #[cfg(not(unix))]
        {
            Ok(None)
        }
    }
}

struct SkillLockGuard {
    _file: File,
}

/// Resolve repository root by walking upward for `.git` (`M4`), falling back to
/// `cwd` when outside any Git repository.
fn resolve_workspace_root(cwd: &Path) -> PathBuf {
    let mut cur = cwd;
    loop {
        if cur.join(".git").exists() {
            return cur.to_path_buf();
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => return cwd.to_path_buf(),
        }
    }
}

/// RAII cleanup guard attached ONLY after `create_new(true)` succeeds (`H6`).
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p);
        }
    }
}

impl SkillInstallPort for SystemSkillInstall {
    fn harness_paths(&self, harness: Harness, project: bool) -> HarnessTargetPaths {
        if project {
            let Some(ws) = self.workspace.as_deref() else {
                return HarnessTargetPaths {
                    detected: false,
                    skill_path: None,
                    hook_path: None,
                    hook_unavailable_reason: Some(
                        "current working directory unavailable".to_owned(),
                    ),
                };
            };
            // M4: require harness-specific project evidence (NOT bare `.agents/`,
            // which installing the shared fallback skill itself creates!).
            let detected = self.is_user_detected(harness)
                || match harness {
                    Harness::ClaudeCode => ws.join(".claude").is_dir(),
                    Harness::Codex => ws.join(".codex").is_dir(),
                    Harness::Antigravity => {
                        ws.join(".agents/hooks.json").exists()
                            || ws.join(".agents/plugins").is_dir()
                    }
                    _ => false,
                };
            let (skill_path, hook_path, reason) = match harness {
                Harness::ClaudeCode => (
                    Some(ws.join(".claude/skills/brot/SKILL.md")),
                    Some(ws.join(".claude/settings.json")),
                    None,
                ),
                Harness::Codex => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    Some(ws.join(".codex/hooks.json")),
                    None,
                ),
                Harness::Muse => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    None,
                    Some("Muse hooks require a native verified plugin".to_owned()),
                ),
                Harness::OpenCode => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    None,
                    Some("OpenCode plugin files are user-scoped".to_owned()),
                ),
                Harness::Antigravity => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    Some(ws.join(".agents/hooks.json")),
                    None,
                ),
                Harness::Other => (None, None, Some("unsupported harness".to_owned())),
            };
            return HarnessTargetPaths {
                detected,
                skill_path,
                hook_path,
                hook_unavailable_reason: reason,
            };
        }

        let detected = self.is_user_detected(harness);
        let shared_skill = self.user_shared_skill_path();
        let (skill_path, hook_path, reason) = match harness {
            Harness::ClaudeCode => (
                self.claude_code
                    .as_ref()
                    .map(|d| d.join("skills/brot/SKILL.md")),
                self.claude_code.as_ref().map(|d| d.join("settings.json")),
                None,
            ),
            Harness::Codex => (
                shared_skill,
                self.codex.as_ref().map(|d| d.join("hooks.json")),
                None,
            ),
            Harness::Muse => (
                shared_skill,
                None,
                Some("Muse hooks require a native verified plugin".to_owned()),
            ),
            Harness::OpenCode => (
                shared_skill,
                self.opencode.as_ref().map(|d| d.join("plugins/brot.js")),
                None,
            ),
            Harness::Antigravity => (
                shared_skill,
                self.antigravity.as_ref().map(|d| d.join("hooks.json")),
                None,
            ),
            Harness::Other => (None, None, Some("unsupported harness".to_owned())),
        };
        HarnessTargetPaths {
            detected,
            skill_path,
            hook_path,
            hook_unavailable_reason: reason,
        }
    }

    fn shared_skill_path(&self, project: bool) -> Option<PathBuf> {
        if project {
            self.workspace
                .as_ref()
                .map(|ws| ws.join(".agents/skills/brot/SKILL.md"))
        } else {
            self.user_shared_skill_path()
        }
    }

    fn opencode_legacy_skill_path(&self, project: bool) -> Option<PathBuf> {
        if project {
            None
        } else {
            self.opencode
                .as_ref()
                .map(|d| d.join("skills/brot/SKILL.md"))
        }
    }

    fn workspace_root(&self) -> Option<PathBuf> {
        self.workspace.clone()
    }

    fn read_file(&self, path: &Path) -> FileState {
        // Check managed parent components AND final component for symlinks (`C1`, `H1`).
        match self.detect_symlink(path) {
            Err(msg) => return FileState::Unreadable(msg),
            Ok(Some(via_parent)) => {
                // Bounded read-only inspection of the symlink target (never mutated).
                let content = read_bounded_utf8(path).ok();
                return FileState::Symlink {
                    via_parent,
                    content,
                };
            }
            Ok(None) => {}
        }

        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return FileState::Missing,
            Err(e) => {
                return FileState::Unreadable(format!(
                    "cannot stat {} ({})",
                    path.display(),
                    e.kind()
                ));
            }
        };
        if !meta.file_type().is_file() {
            return FileState::Unreadable(format!("{} is not a regular file", path.display()));
        }
        match read_bounded_utf8(path) {
            Ok(text) => FileState::File(text),
            Err(msg) => FileState::Unreadable(msg),
        }
    }

    fn commit_write(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        content: &str,
        is_settings_json: bool,
    ) -> Result<(), BrotError> {
        if (content.len() as u64) > MAX_FILE_BYTES {
            return Err(BrotError::new(
                ErrorCode::NotCleanable,
                format!(
                    "{}: content exceeds {} byte limit",
                    path.display(),
                    MAX_FILE_BYTES
                ),
            ));
        }
        let _lock = self.acquire_skill_lock()?;

        // Revalidate prior state under lock before touching disk (`H1`, `H5`).
        let current = self.read_file(path);
        revalidate_prior(path, expected, &current)?;

        let Some(parent) = path.parent() else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("cannot determine parent directory for {}", path.display()),
            ));
        };
        fs::create_dir_all(parent).map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("creating directory {}: {}", parent.display(), e.kind()),
            )
        })?;

        // Re-check symlink after dir creation and propagate metadata errors (`H6`).
        let existing_perms = match fs::symlink_metadata(path) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(BrotError::new(
                        ErrorCode::NotCleanable,
                        format!("refusing to write through symlink {}", path.display()),
                    ));
                }
                Some(m.permissions())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("cannot stat {}: {}", path.display(), e.kind()),
                ));
            }
        };

        // Create temp file privately (0600) with retry on collision; attach
        // RAII cleanup ONLY after create_new succeeds (`H6`).
        let (mut file, tmp_path) = create_private_temp(parent, path)?;
        let mut guard = TempFileGuard::new(tmp_path.clone());

        file.write_all(content.as_bytes()).map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("writing {}: {}", path.display(), e.kind()),
            )
        })?;
        if let Some(perms) = existing_perms {
            file.set_permissions(perms).map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("setting permissions on {}: {}", path.display(), e.kind()),
                )
            })?;
        } else if !is_settings_json {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Non-settings files (SKILL.md / brot.js) use 0644; settings
                // files remain 0600 from creation (`H6`).
                file.set_permissions(fs::Permissions::from_mode(0o644))
                    .map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!("setting permissions on {}: {}", path.display(), e.kind()),
                        )
                    })?;
            }
        }
        file.sync_all().map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("syncing {}: {}", path.display(), e.kind()),
            )
        })?;
        drop(file);

        // Final symlink & drift check before rename (for Missing, prefer
        // exclusive link+unlink or verify non-existence right before rename).
        if matches!(expected, ExpectedPrior::Missing) && path.exists() {
            return Err(BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "{} appeared while installing; re-run command",
                    path.display()
                ),
            ));
        }

        fs::rename(&tmp_path, path).map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("renaming into {}: {}", path.display(), e.kind()),
            )
        })?;
        guard.disarm();
        sync_parent_dir(parent);
        Ok(())
    }

    fn commit_remove(&self, path: &Path, expected: &ExpectedPrior) -> Result<(), BrotError> {
        let _lock = self.acquire_skill_lock()?;
        let current = self.read_file(path);
        revalidate_prior(path, expected, &current)?;

        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!("{} was already removed since planning", path.display()),
                ));
            }
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("removing {}: {}", path.display(), e.kind()),
                ));
            }
        }
        if let Some(parent) = path.parent() {
            sync_parent_dir(parent);
            if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
                && parent.file_name().and_then(|n| n.to_str()) == Some("brot")
            {
                let _ = fs::remove_dir(parent);
            }
        }
        Ok(())
    }
}

fn revalidate_prior(
    path: &Path,
    expected: &ExpectedPrior,
    current: &FileState,
) -> Result<(), BrotError> {
    match (expected, current) {
        (ExpectedPrior::Missing, FileState::Missing) => Ok(()),
        (ExpectedPrior::ExactContent(want), FileState::File(got)) if want == got => Ok(()),
        (_, FileState::Symlink { .. }) => Err(BrotError::new(
            ErrorCode::NotCleanable,
            format!("refusing to mutate through symlink {}", path.display()),
        )),
        (_, FileState::Unreadable(msg)) => Err(BrotError::new(ErrorCode::Io, msg.clone())),
        _ => Err(BrotError::new(
            ErrorCode::TargetChanged,
            format!(
                "{} changed since planning; re-run command without clobbering concurrent edits",
                path.display()
            ),
        )),
    }
}

fn create_private_temp(parent: &Path, target: &Path) -> Result<(File, PathBuf), BrotError> {
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("brot");
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(
            ".{base_name}.brot-tmp-{}-{seq}",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp_path) {
            Ok(f) => return Ok((f, tmp_path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!(
                        "creating temporary file in {}: {}",
                        parent.display(),
                        e.kind()
                    ),
                ));
            }
        }
    }
    Err(BrotError::new(
        ErrorCode::Io,
        format!(
            "could not allocate unique temporary file in {}",
            parent.display()
        ),
    ))
}

fn sync_parent_dir(parent: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = parent;
}

fn read_bounded_utf8(path: &Path) -> Result<String, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open {} ({})", path.display(), e.kind()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {} ({})", path.display(), e.kind()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} exceeds the {} byte read limit",
            path.display(),
            MAX_FILE_BYTES
        ));
    }
    let mut buf = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {} ({})", path.display(), e.kind()))?;
    if (buf.len() as u64) > MAX_FILE_BYTES {
        return Err(format!(
            "{} exceeds the {} byte read limit",
            path.display(),
            MAX_FILE_BYTES
        ));
    }
    String::from_utf8(buf).map_err(|_| format!("{} is not valid UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn non_utf8_env_paths_are_preserved_verbatim() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let raw_dir = OsString::from_vec(b"/tmp/claude-\xff-dir".to_vec());
        let expected_skill = PathBuf::from(&raw_dir).join("skills/brot/SKILL.md");
        let port = SystemSkillInstall::from_env(
            |k| (k == "CLAUDE_CONFIG_DIR").then(|| raw_dir.clone()),
            None,
        );
        let paths = port.harness_paths(Harness::ClaudeCode, false);
        assert_eq!(paths.skill_path.as_deref(), Some(expected_skill.as_path()));
        assert!(
            paths
                .skill_path
                .as_ref()
                .unwrap()
                .as_os_str()
                .as_bytes()
                .windows(1)
                .any(|w| w == [0xff])
        );
    }

    #[test]
    fn commit_write_rejects_concurrent_drift_under_lock() {
        let base =
            std::env::temp_dir().join(format!("brot-skill-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let target = base.join("settings.json");
        fs::write(&target, "{\"v\":1}\n").unwrap();

        let port = SystemSkillInstall::from_env(
            |k| match k {
                "HOME" | "XDG_STATE_HOME" => Some(base.clone().into_os_string()),
                _ => None,
            },
            None,
        );

        // Expecting `{"v":0}\n` when disk has `{"v":1}\n` must fail with BROT509 (TargetChanged).
        let err = port
            .commit_write(
                &target,
                &ExpectedPrior::ExactContent("{\"v\":0}\n".to_owned()),
                "{\"v\":2}\n",
                true,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TargetChanged);
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":1}\n");

        let _ = fs::remove_dir_all(&base);
    }
}
