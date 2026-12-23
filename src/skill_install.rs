//! Production OS adapter for [`SkillInstallPort`] (`brot skill status`,
//! `install`, `uninstall`).
//!
//! Safety guarantees:
//! - Keeps OS [`PathBuf`] values verbatim without lossy string conversion (`M7`).
//! - Checks managed components, harness roots, and ancestors of external roots
//!   (excluding OS-provided macOS `/tmp`, `/var`, `/etc` top-level links) for
//!   symlinks and refuses any write, removal, or lock creation through a
//!   symlink (`C1`, `H1`).
//! - Serializes cooperating writers via an `O_NOFOLLOW` advisory `flock` lock
//!   under `$XDG_STATE_HOME/brot/locks/skill.lock`, polling [`SignalPort`]
//!   while waiting (`H5`, `H14`).
//! - Binds mutations to an open `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` parent
//!   directory handle (`OwnedFd` on Unix), revalidates exact bytes AND
//!   `(dev, ino)` file identity under lock via `openat(..., O_NOFOLLOW)`, uses
//!   atomic exclusive `renameat_with(..., RenameFlags::NOREPLACE)` for absent
//!   destinations (no non-exclusive rename fallback), and checks
//!   [`SignalPort`] immediately before the single commit syscall (`H1`, `H5`,
//!   `H6`, `H14`).
//! - Creates temporary files `0600` with `O_CREAT | O_EXCL | O_NOFOLLOW`,
//!   retries on collision, attaches RAII cleanup ONLY after creation succeeds,
//!   applies final permissions before `sync_all`, and syncs the parent
//!   directory (`H6`).
//! - Reads non-blocking with a 1 MiB cap and never quotes file contents in
//!   error messages (`M6`, `src/harness_config.rs` parity).

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(unix)]
use std::os::fd::{AsFd, OwnedFd};

use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::SignalPort;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use bitrot_sanitation_setup::install::{
    ExpectedPrior, FileState, HarnessTargetPaths, SkillInstallPort,
};
use bitrot_sanitation_setup::json_hooks::MAX_SETTINGS_BYTES;
use bitrot_sanitation_setup::receipts::{
    InstallReceipt, RECEIPTS_SUBDIR, ReceiptOp, receipt_filename,
};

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
    opencode_home: Option<PathBuf>,
    antigravity: Option<PathBuf>,
    borg1: Option<PathBuf>,
    pi: Option<PathBuf>,
    deepseek_harness: Option<PathBuf>,
    workspace: Option<PathBuf>,
    lock_dir: Option<PathBuf>,
    receipts_dir: Option<PathBuf>,
}

fn expand_tilde(raw: OsString, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(s) = raw.to_str() {
        if s == "~" {
            return home.map(Path::to_path_buf);
        }
        if let Some(rest) = s.strip_prefix("~/") {
            return home.map(|h| h.join(rest));
        }
    }
    Some(PathBuf::from(raw))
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
        let explicit_opencode = get("OPENCODE_CONFIG_DIR");
        let opencode_home = if explicit_opencode.is_none() {
            under_home(".opencode")
        } else {
            None
        };
        let pi = var("PI_CODING_AGENT_DIR")
            .filter(|v| !v.is_empty())
            .and_then(|v| expand_tilde(v, home.as_deref()))
            .or_else(|| under_home(".pi/agent"));
        let deepseek_harness = var("DSH_HOME")
            .filter(|v| !v.is_empty())
            .and_then(|v| expand_tilde(v, home.as_deref()))
            .or_else(|| under_home(".dsh"));
        Self {
            claude_code: get("CLAUDE_CONFIG_DIR").or_else(|| under_home(".claude")),
            codex: get("CODEX_HOME").or_else(|| under_home(".codex")),
            muse_config: config_home.as_ref().map(|d| d.join("muse")),
            muse_data: data_home.map(|d| d.join("muse")),
            opencode: explicit_opencode.or_else(|| config_home.map(|d| d.join("opencode"))),
            opencode_home,
            antigravity: under_home(".gemini/config"),
            borg1: under_home(".borg1"),
            pi,
            deepseek_harness,
            lock_dir: state_home.as_ref().map(|d| d.join("brot/locks")),
            receipts_dir: state_home.map(|d| d.join("brot").join(RECEIPTS_SUBDIR)),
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
            Harness::OpenCode => {
                self.opencode.as_deref().is_some_and(Path::is_dir)
                    || self.opencode_home.as_deref().is_some_and(Path::is_dir)
            }
            Harness::Antigravity => self.antigravity.as_deref().is_some_and(Path::is_dir),
            Harness::Borg1 => self.borg1.as_deref().is_some_and(Path::is_dir),
            Harness::Pi => self.pi.as_deref().is_some_and(Path::is_dir),
            Harness::DeepSeekHarness => self.deepseek_harness.as_deref().is_some_and(Path::is_dir),
            Harness::Other => false,
        }
    }

    /// The deepest managed root containing `path`.
    fn managed_root_for(&self, path: &Path) -> Option<&Path> {
        let candidates: [Option<&Path>; 11] = [
            self.workspace.as_deref(),
            self.claude_code.as_deref(),
            self.codex.as_deref(),
            self.opencode.as_deref(),
            self.opencode_home.as_deref(),
            self.antigravity.as_deref(),
            self.muse_config.as_deref(),
            self.borg1.as_deref(),
            self.pi.as_deref(),
            self.deepseek_harness.as_deref(),
            self.home.as_deref(),
        ];
        candidates
            .into_iter()
            .flatten()
            .filter(|root| path.starts_with(root) && path != *root)
            .max_by_key(|root| root.components().count())
    }

    /// Check whether `path`, its selected harness root, any symlinked ancestor
    /// of an externally configured root (excluding OS-provided macOS `/tmp`,
    /// `/var`, `/etc`), or any managed parent component is a symlink (`C1`, `H1`).
    fn detect_symlink(&self, path: &Path) -> Result<Option<bool>, String> {
        let under_ws = self
            .workspace
            .as_deref()
            .is_some_and(|ws| path.starts_with(ws) && path != ws);
        let under_home = self
            .home
            .as_deref()
            .is_some_and(|h| path.starts_with(h) && path != h);

        if under_ws || under_home {
            // Check from the containing workspace or home root downward.
            let base = if under_ws {
                self.workspace.as_deref().unwrap_or(path)
            } else {
                self.home.as_deref().unwrap_or(path)
            };
            return check_descendants_for_symlink(base, path);
        }

        // H1: For externally configured roots outside both home and workspace
        // (e.g. `CLAUDE_CONFIG_DIR=/tmp/sym-parent/claude`), walk EVERY
        // ancestor from `/` downward, skipping only top-level OS system links
        // (`/tmp`, `/var`, `/etc` on macOS).
        if self.managed_root_for(path).is_some() || path.is_absolute() {
            return check_absolute_ancestors_for_symlink(path);
        }

        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => Ok(Some(false)),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot stat {} ({})", path.display(), e.kind())),
        }
    }

    /// Preflight the per-entry receipt directory and filename for symlinks
    /// BEFORE mutating any target file, so a symlinked receipt store fails
    /// cleanly with zero partial mutation (`C1`, `H1`, `Q6.B`).
    fn preflight_receipt_path(&self, target_path: &Path, op: &ReceiptOp) -> Result<(), BrotError> {
        if matches!(op, ReceiptOp::Keep) {
            return Ok(());
        }
        let Some(dir) = self.receipts_dir.as_deref() else {
            return Ok(());
        };
        let receipt_path = dir.join(receipt_filename(target_path));
        if let Ok(Some(_)) = self.detect_symlink(&receipt_path) {
            return Err(BrotError::new(
                ErrorCode::NotCleanable,
                format!(
                    "refusing to mutate install receipt through symlink {}",
                    receipt_path.display()
                ),
            ));
        }
        Ok(())
    }

    /// Apply `op` to `target_path`'s per-entry receipt under the caller's
    /// already-held `skill.lock` (`Q6.B`).
    fn apply_receipt_op_locked(&self, target_path: &Path, op: &ReceiptOp) -> Result<(), BrotError> {
        let Some(dir) = self.receipts_dir.as_deref() else {
            return Ok(());
        };
        let filename = receipt_filename(target_path);
        let receipt_path = dir.join(&filename);
        match op {
            ReceiptOp::Keep => Ok(()),
            ReceiptOp::Write(receipt) => {
                self.preflight_receipt_path(target_path, op)?;
                let body = receipt.to_json_pretty().map_err(|e| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!(
                            "serializing install receipt {}: {e}",
                            receipt_path.display()
                        ),
                    )
                })?;
                #[cfg(unix)]
                {
                    let dir_fd = ensure_verified_dir(dir, self)?;
                    let file_name = OsStr::new(&filename);
                    match rustix::fs::statat(
                        &dir_fd,
                        file_name,
                        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
                    ) {
                        Ok(st)
                            if rustix::fs::FileType::from_raw_mode(st.st_mode)
                                == rustix::fs::FileType::Symlink =>
                        {
                            return Err(BrotError::new(
                                ErrorCode::NotCleanable,
                                format!(
                                    "refusing to replace symlinked install receipt {}",
                                    receipt_path.display()
                                ),
                            ));
                        }
                        Ok(_) | Err(rustix::io::Errno::NOENT) => {}
                        Err(e) => {
                            return Err(BrotError::new(
                                ErrorCode::Io,
                                format!("statting install receipt {}: {e}", receipt_path.display()),
                            ));
                        }
                    }
                    let (mut file, tmp_name) =
                        create_private_temp_at(&dir_fd, file_name, &receipt_path)?;
                    let mut guard = DirTempFileGuard::new(&dir_fd, tmp_name.clone());
                    file.write_all(body.as_bytes()).map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!(
                                "writing install receipt {}: {}",
                                receipt_path.display(),
                                e.kind()
                            ),
                        )
                    })?;
                    file.sync_all().map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!(
                                "syncing install receipt {}: {}",
                                receipt_path.display(),
                                e.kind()
                            ),
                        )
                    })?;
                    drop(file);
                    rustix::fs::renameat(&dir_fd, tmp_name.as_os_str(), &dir_fd, file_name)
                        .map_err(|e| {
                            BrotError::new(
                                ErrorCode::Io,
                                format!(
                                    "committing install receipt {}: {e}",
                                    receipt_path.display()
                                ),
                            )
                        })?;
                    guard.disarm();
                    let _ = rustix::fs::fsync(&dir_fd);
                    Ok(())
                }
                #[cfg(not(unix))]
                {
                    fs::create_dir_all(dir).map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!("creating directory {}: {}", dir.display(), e.kind()),
                        )
                    })?;
                    let file_name = OsStr::new(&filename);
                    let (mut file, tmp_path) = create_private_temp_path(dir, file_name)?;
                    let mut guard = PathTempFileGuard::new(tmp_path.clone());
                    file.write_all(body.as_bytes()).map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!(
                                "writing install receipt {}: {}",
                                receipt_path.display(),
                                e.kind()
                            ),
                        )
                    })?;
                    file.sync_all().map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!(
                                "syncing install receipt {}: {}",
                                receipt_path.display(),
                                e.kind()
                            ),
                        )
                    })?;
                    drop(file);
                    fs::rename(&tmp_path, &receipt_path).map_err(|e| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!(
                                "committing install receipt {}: {}",
                                receipt_path.display(),
                                e.kind()
                            ),
                        )
                    })?;
                    guard.disarm();
                    Ok(())
                }
            }
            ReceiptOp::Remove => {
                self.preflight_receipt_path(target_path, op)?;
                match fs::symlink_metadata(dir) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Ok(m) if m.file_type().is_symlink() => {
                        return Err(BrotError::new(
                            ErrorCode::NotCleanable,
                            format!(
                                "refusing to remove install receipt through symlinked dir {}",
                                dir.display()
                            ),
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        return Err(BrotError::new(
                            ErrorCode::Io,
                            format!("statting receipt directory {}: {}", dir.display(), e.kind()),
                        ));
                    }
                }
                #[cfg(unix)]
                {
                    let dir_fd = open_verified_dir(dir, self)?;
                    let file_name = OsStr::new(&filename);
                    match rustix::fs::statat(
                        &dir_fd,
                        file_name,
                        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
                    ) {
                        Err(rustix::io::Errno::NOENT) => return Ok(()),
                        Ok(st)
                            if rustix::fs::FileType::from_raw_mode(st.st_mode)
                                == rustix::fs::FileType::Symlink =>
                        {
                            return Err(BrotError::new(
                                ErrorCode::NotCleanable,
                                format!(
                                    "refusing to remove symlinked install receipt {}",
                                    receipt_path.display()
                                ),
                            ));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            return Err(BrotError::new(
                                ErrorCode::Io,
                                format!("statting install receipt {}: {e}", receipt_path.display()),
                            ));
                        }
                    }
                    match rustix::fs::unlinkat(&dir_fd, file_name, rustix::fs::AtFlags::empty()) {
                        Ok(()) | Err(rustix::io::Errno::NOENT) => {
                            let _ = rustix::fs::fsync(&dir_fd);
                            Ok(())
                        }
                        Err(e) => Err(BrotError::new(
                            ErrorCode::Io,
                            format!("removing install receipt {}: {e}", receipt_path.display()),
                        )),
                    }
                }
                #[cfg(not(unix))]
                {
                    match fs::remove_file(&receipt_path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(BrotError::new(
                            ErrorCode::Io,
                            format!(
                                "removing install receipt {}: {}",
                                receipt_path.display(),
                                e.kind()
                            ),
                        )),
                    }
                }
            }
        }
    }

    /// Acquire an exclusive advisory lock serializing concurrent `brot skill`
    /// read-modify-write operations while refusing symlinks (`O_NOFOLLOW`) and
    /// polling `signals` so `SIGINT`, `SIGTERM`, and `SIGHUP` interrupt
    /// immediately during contention (`H1`, `H5`, `H14`).
    fn acquire_skill_lock(
        &self,
        signals: &dyn SignalPort,
    ) -> Result<Option<SkillLockGuard>, BrotError> {
        if let Some(sig) = signals.pending() {
            return Err(BrotError::new(
                sig,
                "interrupted by signal before locking skill state",
            ));
        }
        #[cfg(unix)]
        {
            let Some(dir) = &self.lock_dir else {
                return Ok(None);
            };
            let lock_path = dir.join("skill.lock");
            if let Ok(Some(_)) = self.detect_symlink(&lock_path) {
                return Err(BrotError::new(
                    ErrorCode::NotCleanable,
                    format!("refusing to lock through symlink {}", lock_path.display()),
                ));
            }
            let dir_fd = ensure_verified_dir(dir, self)?;
            let fd = rustix::fs::openat(
                &dir_fd,
                "skill.lock",
                rustix::fs::OFlags::RDWR
                    | rustix::fs::OFlags::CREATE
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::from_raw_mode(0o600),
            )
            .map_err(|e| {
                if e == rustix::io::Errno::LOOP {
                    BrotError::new(
                        ErrorCode::NotCleanable,
                        format!("refusing to open symlinked lock {}", lock_path.display()),
                    )
                } else {
                    BrotError::new(
                        ErrorCode::Io,
                        format!("opening lock {}: {e}", lock_path.display()),
                    )
                }
            })?;
            let file = File::from(fd);
            loop {
                if let Some(sig) = signals.pending() {
                    return Err(BrotError::new(
                        sig,
                        "interrupted by signal while waiting for skill lock",
                    ));
                }
                match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                {
                    Ok(()) => break,
                    Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => {
                        return Err(BrotError::new(
                            ErrorCode::Io,
                            format!("locking {}: {e}", lock_path.display()),
                        ));
                    }
                }
            }
            if let Some(sig) = signals.pending() {
                return Err(BrotError::new(
                    sig,
                    "interrupted by signal after acquiring skill lock",
                ));
            }
            Ok(Some(SkillLockGuard { _file: file }))
        }
        #[cfg(not(unix))]
        {
            Ok(None)
        }
    }
}

/// Check every component below `base` up to `path` for symlinks.
fn check_descendants_for_symlink(base: &Path, path: &Path) -> Result<Option<bool>, String> {
    let Ok(rel) = path.strip_prefix(base) else {
        return Ok(None);
    };
    let mut cur = base.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        cur.push(comp);
        let is_final = idx + 1 == components.len();
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return Ok(Some(!is_final)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot stat {} ({})", cur.display(), e.kind())),
        }
    }
    Ok(None)
}

/// Walk every component of an absolute external path from `/` downward,
/// skipping only OS-provided depth-1 system symlinks (`/tmp`, `/var`, `/etc`)
/// so external roots beneath symlinked parents are caught (`H1`).
fn check_absolute_ancestors_for_symlink(path: &Path) -> Result<Option<bool>, String> {
    let mut cur = PathBuf::new();
    let components: Vec<_> = path.components().collect();
    let mut normal_depth = 0usize;
    for (idx, comp) in components.iter().enumerate() {
        cur.push(comp);
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        normal_depth += 1;
        let is_final = idx + 1 == components.len();
        if !is_final
            && normal_depth == 1
            && matches!(comp.as_os_str().to_str(), Some("tmp" | "var" | "etc"))
        {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return Ok(Some(!is_final)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot stat {} ({})", cur.display(), e.kind())),
        }
    }
    Ok(None)
}

struct SkillLockGuard {
    _file: File,
}

/// Resolve repository root by walking upward for `.git` (`M4`, `NEW-H3`),
/// falling back to `cwd` when outside any Git repository.
#[must_use]
pub fn resolve_workspace_root(cwd: &Path) -> PathBuf {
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

/// RAII cleanup guard attached ONLY after `O_CREAT | O_EXCL` succeeds (`H6`),
/// unlinking through the verified parent directory descriptor on Unix.
#[cfg(unix)]
struct DirTempFileGuard<'a> {
    dir: &'a OwnedFd,
    name: Option<OsString>,
}

#[cfg(unix)]
impl<'a> DirTempFileGuard<'a> {
    fn new(dir: &'a OwnedFd, name: OsString) -> Self {
        Self {
            dir,
            name: Some(name),
        }
    }

    fn disarm(&mut self) {
        self.name = None;
    }
}

#[cfg(unix)]
impl Drop for DirTempFileGuard<'_> {
    fn drop(&mut self) {
        if let Some(name) = self.name.take() {
            let _ = rustix::fs::unlinkat(self.dir, name.as_os_str(), rustix::fs::AtFlags::empty());
        }
    }
}

#[cfg(not(unix))]
struct PathTempFileGuard {
    path: Option<PathBuf>,
}

#[cfg(not(unix))]
impl PathTempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

#[cfg(not(unix))]
impl Drop for PathTempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Ensure directory `dir` exists without crossing symlinks and return an open
/// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` descriptor (`H1`, `H5`).
#[cfg(unix)]
fn ensure_verified_dir(dir: &Path, port: &SystemSkillInstall) -> Result<OwnedFd, BrotError> {
    if let Ok(Some(_)) = port.detect_symlink(dir) {
        return Err(BrotError::new(
            ErrorCode::NotCleanable,
            format!(
                "refusing to create or use symlinked directory {}",
                dir.display()
            ),
        ));
    }
    fs::create_dir_all(dir).map_err(|e| {
        BrotError::new(
            ErrorCode::Io,
            format!("creating directory {}: {}", dir.display(), e.kind()),
        )
    })?;
    if let Ok(Some(_)) = port.detect_symlink(dir) {
        return Err(BrotError::new(
            ErrorCode::NotCleanable,
            format!("refusing to use symlinked directory {}", dir.display()),
        ));
    }
    open_verified_dir(dir, port)
}

#[cfg(unix)]
fn open_verified_dir(dir: &Path, port: &SystemSkillInstall) -> Result<OwnedFd, BrotError> {
    if let Ok(Some(_)) = port.detect_symlink(dir) {
        return Err(BrotError::new(
            ErrorCode::NotCleanable,
            format!(
                "refusing to mutate inside symlinked directory {}",
                dir.display()
            ),
        ));
    }
    let fd = rustix::fs::open(
        dir,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| {
        if e == rustix::io::Errno::LOOP || e == rustix::io::Errno::NOTDIR {
            BrotError::new(
                ErrorCode::NotCleanable,
                format!(
                    "refusing to mutate through non-directory/symlink {}",
                    dir.display()
                ),
            )
        } else {
            BrotError::new(
                ErrorCode::Io,
                format!("opening directory {}: {e}", dir.display()),
            )
        }
    })?;
    Ok(fd)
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
                    Harness::Borg1 => ws.join(".borg1").is_dir(),
                    Harness::Pi => ws.join(".pi").is_dir(),
                    Harness::DeepSeekHarness => ws.join(".dsh").is_dir(),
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
                Harness::Borg1 => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    None,
                    Some("Borg One hooks live in config.toml".to_owned()),
                ),
                Harness::Pi => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    None,
                    Some("Pi extensions are managed via pi install or .pi/extensions/".to_owned()),
                ),
                Harness::DeepSeekHarness => (
                    Some(ws.join(".agents/skills/brot/SKILL.md")),
                    None,
                    Some(
                        "DeepSeek Harness Cordis plugins are managed via dsh plugin or ~/.dsh/cordis.patch.yml"
                            .to_owned(),
                    ),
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
            Harness::Borg1 => (
                shared_skill,
                None,
                Some("Borg One hooks live in config.toml".to_owned()),
            ),
            Harness::Pi => (
                shared_skill,
                None,
                Some(
                    "Pi extensions are managed via pi install or ~/.pi/agent/extensions/"
                        .to_owned(),
                ),
            ),
            Harness::DeepSeekHarness => (
                shared_skill,
                None,
                Some(
                    "DeepSeek Harness Cordis plugins are managed via dsh plugin or ~/.dsh/cordis.patch.yml"
                        .to_owned(),
                ),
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

    fn alternate_skill_paths(&self, harness: Harness, project: bool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !out.contains(&p) {
                out.push(p);
            }
        };
        if project {
            if let Some(ws) = self.workspace.as_deref() {
                match harness {
                    Harness::Borg1 => push_unique(ws.join(".borg1/skills/brot/SKILL.md")),
                    Harness::Pi => push_unique(ws.join(".pi/skills/brot/SKILL.md")),
                    Harness::DeepSeekHarness => push_unique(ws.join(".dsh/skills/brot/SKILL.md")),
                    _ => {}
                }
            }
            return out;
        }
        match harness {
            Harness::OpenCode => {
                // M2: inspect all four OpenCode native skill locations (`docs/research/opencode.md`).
                if let Some(d) = &self.opencode {
                    push_unique(d.join("skills/brot/SKILL.md"));
                    push_unique(d.join("skill/brot/SKILL.md"));
                }
                if let Some(h) = &self.opencode_home {
                    push_unique(h.join("skills/brot/SKILL.md"));
                    push_unique(h.join("skill/brot/SKILL.md"));
                }
            }
            Harness::Borg1 => {
                // NEW2-M2: inspect Borg One's documented native skills directory.
                if let Some(d) = &self.borg1 {
                    push_unique(d.join("skills/brot/SKILL.md"));
                }
            }
            Harness::Pi => {
                if let Some(d) = &self.pi {
                    push_unique(d.join("skills/brot/SKILL.md"));
                }
            }
            Harness::DeepSeekHarness => {
                if let Some(d) = &self.deepseek_harness {
                    push_unique(d.join("skills/brot/SKILL.md"));
                }
            }
            _ => {}
        }
        out
    }

    fn workspace_root(&self) -> Option<PathBuf> {
        self.workspace.clone()
    }

    fn read_file(&self, path: &Path) -> FileState {
        // Check managed parent components, external ancestors, AND final
        // component for symlinks (`C1`, `H1`).
        match self.detect_symlink(path) {
            Err(msg) => return FileState::Unreadable(msg),
            Ok(Some(via_parent)) => {
                let content = read_bounded_utf8_with_id(path).ok().map(|(c, _)| c);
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
        match read_bounded_utf8_with_id(path) {
            Ok((content, file_id)) => FileState::File { content, file_id },
            Err(msg) => FileState::Unreadable(msg),
        }
    }

    fn read_receipt(&self, path: &Path) -> Option<InstallReceipt> {
        let dir = self.receipts_dir.as_deref()?;
        let filename = receipt_filename(path);
        let receipt_path = dir.join(&filename);
        // Fail closed on any symlink anywhere along the receipt path or dir.
        if !matches!(self.detect_symlink(&receipt_path), Ok(None)) {
            return None;
        }
        #[cfg(unix)]
        {
            let dir_fd = open_verified_dir(dir, self).ok()?;
            match read_file_at(&dir_fd, OsStr::new(&filename), &receipt_path) {
                FileState::File { content, .. } => InstallReceipt::parse_json(&content),
                _ => None,
            }
        }
        #[cfg(not(unix))]
        {
            let (content, _) = read_bounded_utf8_with_id(&receipt_path).ok()?;
            InstallReceipt::parse_json(&content)
        }
    }

    fn commit_write(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        content: &str,
        is_settings_json: bool,
        receipt_op: &ReceiptOp,
        signals: &dyn SignalPort,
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
        let _lock = self.acquire_skill_lock(signals)?;
        self.preflight_receipt_path(path, receipt_op)?;

        let Some(parent) = path.parent() else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("cannot determine parent directory for {}", path.display()),
            ));
        };
        let Some(target_name) = path.file_name() else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("cannot determine filename for {}", path.display()),
            ));
        };

        // Initial prior-state validation under lock before creating dirs/temp file.
        let initial = self.read_file(path);
        revalidate_prior(path, expected, &initial)?;

        #[cfg(unix)]
        {
            let parent_fd = ensure_verified_dir(parent, self)?;

            // Capture existing permissions via FD-relative statat (no symlinks).
            let existing_mode = match rustix::fs::statat(
                &parent_fd,
                target_name,
                rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            ) {
                Ok(st) => {
                    if rustix::fs::FileType::from_raw_mode(st.st_mode)
                        == rustix::fs::FileType::Symlink
                    {
                        return Err(BrotError::new(
                            ErrorCode::NotCleanable,
                            format!("refusing to write through symlink {}", path.display()),
                        ));
                    }
                    Some(st.st_mode & 0o7777)
                }
                Err(rustix::io::Errno::NOENT) => None,
                Err(e) => {
                    return Err(BrotError::new(
                        ErrorCode::Io,
                        format!("cannot stat {}: {e}", path.display()),
                    ));
                }
            };

            // Create private 0600 temp file inside `parent_fd` with O_EXCL | O_NOFOLLOW (`H6`).
            let (mut file, tmp_name) = create_private_temp_at(&parent_fd, target_name, path)?;
            let mut guard = DirTempFileGuard::new(&parent_fd, tmp_name.clone());

            file.write_all(content.as_bytes()).map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("writing {}: {}", path.display(), e.kind()),
                )
            })?;
            let final_mode = match existing_mode {
                Some(m) => m,
                None if is_settings_json => 0o600,
                None => 0o644,
            };
            rustix::fs::fchmod(file.as_fd(), rustix::fs::Mode::from_raw_mode(final_mode)).map_err(
                |e| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!("setting permissions on {}: {e}", path.display()),
                    )
                },
            )?;
            file.sync_all().map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("syncing {}: {}", path.display(), e.kind()),
                )
            })?;
            let tmp_id = {
                use std::os::unix::fs::MetadataExt;
                file.metadata().map(|m| (m.dev(), m.ino())).map_err(|e| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!("statting temp file for {}: {}", path.display(), e.kind()),
                    )
                })?
            };
            drop(file);

            // H5: Final FD-relative revalidation of exact bytes AND (dev, ino)
            // immediately prior to commit.
            let rechecked = read_file_at(&parent_fd, target_name, path);
            revalidate_prior(path, expected, &rechecked)?;

            // H14: Final signal check runs AFTER final revalidation and
            // IMMEDIATELY BEFORE the single irreversible commit syscall.
            if let Some(sig) = signals.pending() {
                return Err(BrotError::new(
                    sig,
                    "interrupted by signal before committing skill write",
                ));
            }

            if matches!(expected, ExpectedPrior::Missing) {
                // H5: Atomic exclusive rename via `renameat_with(NOREPLACE)`
                // (RENAME_EXCL on macOS, RENAME_NOREPLACE on Linux) — zero
                // fallback to non-exclusive rename.
                rustix::fs::renameat_with(
                    &parent_fd,
                    tmp_name.as_os_str(),
                    &parent_fd,
                    target_name,
                    rustix::fs::RenameFlags::NOREPLACE,
                )
                .map_err(|e| {
                    if e == rustix::io::Errno::EXIST {
                        BrotError::new(
                            ErrorCode::TargetChanged,
                            format!(
                                "{} appeared while installing; re-run command",
                                path.display()
                            ),
                        )
                    } else {
                        BrotError::new(
                            ErrorCode::Io,
                            format!("atomically creating {}: {e}", path.display()),
                        )
                    }
                })?;
                guard.disarm();
                let _ = rustix::fs::fsync(&parent_fd);
                self.apply_receipt_op_locked(path, receipt_op)?;
                Ok(())
            } else {
                commit_exchange_existing(
                    &ExchangeTarget {
                        parent_fd: &parent_fd,
                        parent,
                        tmp_name: tmp_name.as_os_str(),
                        tmp_id,
                        proposed_content: content,
                        target_name,
                        path,
                        expected,
                    },
                    &mut guard,
                )?;
                self.apply_receipt_op_locked(path, receipt_op)?;
                Ok(())
            }
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(parent).map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("creating directory {}: {}", parent.display(), e.kind()),
                )
            })?;
            let (mut file, tmp_path) = create_private_temp_path(parent, target_name)?;
            let mut guard = PathTempFileGuard::new(tmp_path.clone());
            file.write_all(content.as_bytes()).map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("writing {}: {}", path.display(), e.kind()),
                )
            })?;
            file.sync_all().map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("syncing {}: {}", path.display(), e.kind()),
                )
            })?;
            drop(file);
            let rechecked = self.read_file(path);
            revalidate_prior(path, expected, &rechecked)?;
            if let Some(sig) = signals.pending() {
                return Err(BrotError::new(
                    sig,
                    "interrupted by signal before committing skill write",
                ));
            }
            if matches!(expected, ExpectedPrior::Missing) {
                fs::hard_link(&tmp_path, path).map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        BrotError::new(
                            ErrorCode::TargetChanged,
                            format!(
                                "{} appeared while installing; re-run command",
                                path.display()
                            ),
                        )
                    } else {
                        BrotError::new(
                            ErrorCode::Io,
                            format!("creating {}: {}", path.display(), e.kind()),
                        )
                    }
                })?;
                guard.disarm();
                let _ = fs::remove_file(&tmp_path);
            } else {
                fs::rename(&tmp_path, path).map_err(|e| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!("renaming {}: {}", path.display(), e.kind()),
                    )
                })?;
                guard.disarm();
            }
            self.apply_receipt_op_locked(path, receipt_op)?;
            Ok(())
        }
    }

    fn commit_remove(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError> {
        let _lock = self.acquire_skill_lock(signals)?;
        self.preflight_receipt_path(path, &ReceiptOp::Remove)?;
        let Some(parent) = path.parent() else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("cannot determine parent directory for {}", path.display()),
            ));
        };
        let Some(target_name) = path.file_name() else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("cannot determine filename for {}", path.display()),
            ));
        };

        #[cfg(unix)]
        {
            let parent_fd = open_verified_dir(parent, self)?;
            let current = read_file_at(&parent_fd, target_name, path);
            revalidate_prior(path, expected, &current)?;

            // H14: Final signal check runs AFTER final content/inode
            // revalidation and IMMEDIATELY BEFORE atomic removal staging.
            if let Some(sig) = signals.pending() {
                return Err(BrotError::new(
                    sig,
                    "interrupted by signal before removing skill file",
                ));
            }

            stage_verify_and_remove(&parent_fd, parent, target_name, path, expected)?;
            drop(parent_fd);
            if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
                && parent.file_name().and_then(|n| n.to_str()) == Some("brot")
            {
                let _ = fs::remove_dir(parent);
            }
            self.apply_receipt_op_locked(path, &ReceiptOp::Remove)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let current = self.read_file(path);
            revalidate_prior(path, expected, &current)?;
            if let Some(sig) = signals.pending() {
                return Err(BrotError::new(
                    sig,
                    "interrupted by signal before removing skill file",
                ));
            }
            fs::remove_file(path).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    BrotError::new(
                        ErrorCode::TargetChanged,
                        format!("{} was already removed since planning", path.display()),
                    )
                } else {
                    BrotError::new(
                        ErrorCode::Io,
                        format!("removing {}: {}", path.display(), e.kind()),
                    )
                }
            })?;
            if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
                && parent.file_name().and_then(|n| n.to_str()) == Some("brot")
            {
                let _ = fs::remove_dir(parent);
            }
            self.apply_receipt_op_locked(path, &ReceiptOp::Remove)?;
            Ok(())
        }
    }

    fn bootstrap_receipt(
        &self,
        path: &Path,
        receipt: &InstallReceipt,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError> {
        let _lock = self.acquire_skill_lock(signals)?;
        match self.read_file(path) {
            FileState::File { content, .. } if receipt.matches(receipt.kind, &content) => {}
            FileState::Symlink { .. } => {
                return Err(BrotError::new(
                    ErrorCode::NotCleanable,
                    format!(
                        "refusing to bootstrap receipt for symlink {}",
                        path.display()
                    ),
                ));
            }
            FileState::Unreadable(msg) => return Err(BrotError::new(ErrorCode::Io, msg)),
            _ => {
                return Err(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!(
                        "{} changed before bootstrapping install receipt",
                        path.display()
                    ),
                ));
            }
        }
        if let Some(sig) = signals.pending() {
            return Err(BrotError::new(
                sig,
                "interrupted by signal before bootstrapping install receipt",
            ));
        }
        self.apply_receipt_op_locked(path, &ReceiptOp::Write(receipt.clone()))
    }
}

#[cfg(unix)]
fn is_unmodified_proposed(state: &FileState, tmp_id: (u64, u64), proposed: &str) -> bool {
    matches!(
        state,
        FileState::File {
            content,
            file_id: Some(id),
        } if *id == tmp_id && content == proposed
    )
}

#[cfg(unix)]
fn recovery_conflict_error(path: &Path, recovery: &Path, context: &str) -> BrotError {
    BrotError::new(
        ErrorCode::TargetChanged,
        format!(
            "{} changed concurrently during {context}; displaced concurrent edit preserved at {}",
            path.display(),
            recovery.display()
        ),
    )
}

#[cfg(unix)]
struct ExchangeTarget<'a> {
    parent_fd: &'a OwnedFd,
    parent: &'a Path,
    tmp_name: &'a OsStr,
    tmp_id: (u64, u64),
    proposed_content: &'a str,
    target_name: &'a OsStr,
    path: &'a Path,
    expected: &'a ExpectedPrior,
}

/// Atomically swap `tmp_name` and `target_name` via `RENAME_EXCHANGE` (`RENAME_SWAP`
/// on macOS, `RENAME_EXCHANGE` on Linux), verify the displaced prior file still matches
/// `expected` (content + `(dev, ino)`), and roll back if a concurrent writer raced the
/// final window (`H5`).
///
/// On any post-exchange rollback, `tmp_id` was transiently visible at `target_name`, so
/// we verify BOTH `(dev, ino)` AND exact `proposed_content` before deciding whether to
/// restore `v1` vs. leave a newer concurrent edit `v2` live, and we ALWAYS disarm temp
/// cleanup (`guard.disarm()`) and report the exact recovery path in `BROT509` so even a
/// late write through a surviving non-truncating open file descriptor is never unlinked.
#[cfg(unix)]
fn commit_exchange_existing(
    tx: &ExchangeTarget<'_>,
    guard: &mut DirTempFileGuard<'_>,
) -> Result<(), BrotError> {
    commit_exchange_existing_with_hooks(tx, guard, || {}, || {})
}

#[cfg(unix)]
fn commit_exchange_existing_with_hooks<F1, F2>(
    tx: &ExchangeTarget<'_>,
    guard: &mut DirTempFileGuard<'_>,
    before_precheck: F1,
    before_rollback: F2,
) -> Result<(), BrotError>
where
    F1: FnOnce(),
    F2: FnOnce(),
{
    let ExchangeTarget {
        parent_fd,
        parent,
        tmp_name,
        tmp_id,
        proposed_content,
        target_name,
        path,
        expected,
    } = *tx;
    rustix::fs::renameat_with(
        parent_fd,
        tmp_name,
        parent_fd,
        target_name,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .map_err(|e| {
        if e == rustix::io::Errno::NOENT {
            BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "{} vanished while installing; re-run command",
                    path.display()
                ),
            )
        } else {
            BrotError::new(
                ErrorCode::Io,
                format!("atomically exchanging {}: {e}", path.display()),
            )
        }
    })?;

    let swapped_prior = read_file_at(parent_fd, tmp_name, path);
    if revalidate_prior(path, expected, &swapped_prior).is_err() {
        let recovery_path = parent.join(tmp_name);
        before_precheck();
        let target_still_ours = is_unmodified_proposed(
            &read_file_at(parent_fd, target_name, path),
            tmp_id,
            proposed_content,
        );
        if !target_still_ours {
            // A second concurrent writer already modified `target_name` (via
            // rename OR in-place write): keep their newer edit live and
            // preserve the first displaced edit at `recovery_path`.
            guard.disarm();
            let _ = rustix::fs::fsync(parent_fd);
            return Err(recovery_conflict_error(
                path,
                &recovery_path,
                "write rollback",
            ));
        }
        before_rollback();
        if rustix::fs::renameat_with(
            parent_fd,
            tmp_name,
            parent_fd,
            target_name,
            rustix::fs::RenameFlags::EXCHANGE,
        )
        .is_err()
        {
            guard.disarm();
            let _ = rustix::fs::fsync(parent_fd);
            return Err(recovery_conflict_error(
                path,
                &recovery_path,
                "write rollback",
            ));
        }
        let tmp_is_ours = is_unmodified_proposed(
            &read_file_at(parent_fd, tmp_name, path),
            tmp_id,
            proposed_content,
        );
        if !tmp_is_ours {
            // Another writer modified `target_name` (in-place or via rename)
            // between our precheck and rollback exchange: swap their newer edit
            // back to `target_name`, disarm cleanup, and report `recovery_path`.
            let _ = rustix::fs::renameat_with(
                parent_fd,
                tmp_name,
                parent_fd,
                target_name,
                rustix::fs::RenameFlags::EXCHANGE,
            );
            guard.disarm();
            let _ = rustix::fs::fsync(parent_fd);
            return Err(recovery_conflict_error(
                path,
                &recovery_path,
                "write rollback",
            ));
        }
        // Even when `tmp_name` still matches `tmp_id` + `proposed_content`, an
        // external editor could have opened a non-truncating writable FD while
        // `tmp_id` was transiently visible at `target_name`. Disarm cleanup on
        // every post-exchange rollback and report `recovery_path` with neutral
        // wording (prior file was restored; staged file is retained in case of
        // late writes through a surviving open FD) (`H5`).
        guard.disarm();
        let _ = rustix::fs::fsync(parent_fd);
        return Err(BrotError::new(
            ErrorCode::TargetChanged,
            format!(
                "{} changed concurrently during write rollback; prior file restored and staged file retained at {} in case of late writes through an open file descriptor",
                path.display(),
                recovery_path.display()
            ),
        ));
    }
    // `tmp_name` now holds the verified superseded prior file; `guard` unlinks it.
    let _ = rustix::fs::fsync(parent_fd);
    Ok(())
}

/// Atomically move `target_name` to a private staging name via `renameat_with(NOREPLACE)`,
/// verify exact bytes and `(dev, ino)` privately, and either unlink the verified file or
/// restore it with `NOREPLACE` if a concurrent writer modified/replaced it (`H5`).
/// If another writer already recreated `target_name` before restoration, preserves the
/// displaced edit at its staging path and reports that recovery path in `BROT509`.
#[cfg(unix)]
fn stage_verify_and_remove(
    parent_fd: &OwnedFd,
    parent: &Path,
    target_name: &OsStr,
    path: &Path,
    expected: &ExpectedPrior,
) -> Result<(), BrotError> {
    stage_verify_and_remove_with_hook(parent_fd, parent, target_name, path, expected, || {})
}

#[cfg(unix)]
fn stage_verify_and_remove_with_hook<F>(
    parent_fd: &OwnedFd,
    parent: &Path,
    target_name: &OsStr,
    path: &Path,
    expected: &ExpectedPrior,
    before_restore: F,
) -> Result<(), BrotError>
where
    F: FnOnce(),
{
    let base_name = target_name.to_str().unwrap_or("brot");
    let mut staged_name = None;
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate =
            OsString::from(format!(".{base_name}.brot-rm-{}-{seq}", std::process::id()));
        match rustix::fs::renameat_with(
            parent_fd,
            target_name,
            parent_fd,
            candidate.as_os_str(),
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                staged_name = Some(candidate);
                break;
            }
            Err(rustix::io::Errno::EXIST) => continue,
            Err(rustix::io::Errno::NOENT) => {
                return Err(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!("{} was already removed since planning", path.display()),
                ));
            }
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("staging {} for removal: {e}", path.display()),
                ));
            }
        }
    }
    let Some(stage_name) = staged_name else {
        return Err(BrotError::new(
            ErrorCode::Io,
            format!(
                "could not allocate removal staging name for {}",
                path.display()
            ),
        ));
    };

    let staged = read_file_at(parent_fd, stage_name.as_os_str(), path);
    if let Err(drift_err) = revalidate_prior(path, expected, &staged) {
        before_restore();
        let restore_res = rustix::fs::renameat_with(
            parent_fd,
            stage_name.as_os_str(),
            parent_fd,
            target_name,
            rustix::fs::RenameFlags::NOREPLACE,
        );
        let _ = rustix::fs::fsync(parent_fd);
        if restore_res.is_err() {
            let recovery_path = parent.join(&stage_name);
            return Err(recovery_conflict_error(
                path,
                &recovery_path,
                "removal rollback",
            ));
        }
        return Err(drift_err);
    }

    rustix::fs::unlinkat(
        parent_fd,
        stage_name.as_os_str(),
        rustix::fs::AtFlags::empty(),
    )
    .map_err(|e| BrotError::new(ErrorCode::Io, format!("removing {}: {e}", path.display())))?;
    let _ = rustix::fs::fsync(parent_fd);
    Ok(())
}

/// FD-relative non-blocking bounded UTF-8 read + `(dev, ino)` capture (`H1`, `H5`).
#[cfg(unix)]
fn read_file_at(parent_fd: &OwnedFd, name: &OsStr, display_path: &Path) -> FileState {
    use std::os::unix::fs::MetadataExt;
    match rustix::fs::openat(
        parent_fd,
        name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) {
        Ok(fd) => {
            let file = File::from(fd);
            let meta = match file.metadata() {
                Ok(m) => m,
                Err(e) => {
                    return FileState::Unreadable(format!(
                        "cannot stat {} ({})",
                        display_path.display(),
                        e.kind()
                    ));
                }
            };
            if !meta.is_file() {
                return FileState::Unreadable(format!(
                    "{} is not a regular file",
                    display_path.display()
                ));
            }
            if meta.len() > MAX_FILE_BYTES {
                return FileState::Unreadable(format!(
                    "{} exceeds the {} byte read limit",
                    display_path.display(),
                    MAX_FILE_BYTES
                ));
            }
            let file_id = Some((meta.dev(), meta.ino()));
            let mut buf = Vec::new();
            if let Err(e) = file.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf) {
                return FileState::Unreadable(format!(
                    "cannot read {} ({})",
                    display_path.display(),
                    e.kind()
                ));
            }
            if (buf.len() as u64) > MAX_FILE_BYTES {
                return FileState::Unreadable(format!(
                    "{} exceeds the {} byte read limit",
                    display_path.display(),
                    MAX_FILE_BYTES
                ));
            }
            match String::from_utf8(buf) {
                Ok(content) => FileState::File { content, file_id },
                Err(_) => {
                    FileState::Unreadable(format!("{} is not valid UTF-8", display_path.display()))
                }
            }
        }
        Err(rustix::io::Errno::NOENT) => FileState::Missing,
        Err(rustix::io::Errno::LOOP) => FileState::Symlink {
            via_parent: false,
            content: None,
        },
        Err(e) => FileState::Unreadable(format!("cannot open {} ({e})", display_path.display())),
    }
}

fn revalidate_prior(
    path: &Path,
    expected: &ExpectedPrior,
    current: &FileState,
) -> Result<(), BrotError> {
    match (expected, current) {
        (ExpectedPrior::Missing, FileState::Missing) => Ok(()),
        (
            ExpectedPrior::ExactContent {
                content: want,
                file_id: want_id,
            },
            FileState::File {
                content: got,
                file_id: got_id,
            },
        ) if want == got && (want_id.is_none() || want_id == got_id) => Ok(()),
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

#[cfg(unix)]
fn create_private_temp_at(
    parent_fd: &OwnedFd,
    target_name: &OsStr,
    display_path: &Path,
) -> Result<(File, OsString), BrotError> {
    let base_name = target_name.to_str().unwrap_or("brot");
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = OsString::from(format!(
            ".{base_name}.brot-tmp-{}-{seq}",
            std::process::id()
        ));
        match rustix::fs::openat(
            parent_fd,
            tmp_name.as_os_str(),
            rustix::fs::OFlags::WRONLY
                | rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::EXCL
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::from_raw_mode(0o600),
        ) {
            Ok(fd) => return Ok((File::from(fd), tmp_name)),
            Err(rustix::io::Errno::EXIST) => continue,
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!(
                        "creating temporary file for {}: {e}",
                        display_path.display()
                    ),
                ));
            }
        }
    }
    Err(BrotError::new(
        ErrorCode::Io,
        format!(
            "could not allocate unique temporary file for {}",
            display_path.display()
        ),
    ))
}

#[cfg(not(unix))]
fn create_private_temp_path(
    parent: &Path,
    target_name: &OsStr,
) -> Result<(File, PathBuf), BrotError> {
    let base_name = target_name.to_str().unwrap_or("brot");
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(
            ".{base_name}.brot-tmp-{}-{seq}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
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

fn read_bounded_utf8_with_id(path: &Path) -> Result<(String, Option<(u64, u64)>), String> {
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
    #[cfg(unix)]
    let file_id = {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let file_id = None;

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
    let text =
        String::from_utf8(buf).map_err(|_| format!("{} is not valid UTF-8", path.display()))?;
    Ok((text, file_id))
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
    fn commit_write_and_remove_enforce_inode_identity_symlinks_and_signals() {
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

        let sig = bitrot_sanitation_core::fakes::FakeSignals::new();
        let err = port
            .commit_write(
                &target,
                &ExpectedPrior::ExactContent {
                    content: "{\"v\":0}\n".to_owned(),
                    file_id: None,
                },
                "{\"v\":2}\n",
                true,
                &ReceiptOp::Keep,
                &sig,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TargetChanged);
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":1}\n");

        // H5: Identical-content file replaced with a different inode is rejected on uninstall.
        #[cfg(unix)]
        {
            let prior = port.read_file(&target);
            let FileState::File { content, file_id } = prior else {
                panic!("expected regular file");
            };
            let replacement = base.join("replacement.json");
            fs::write(&replacement, &content).unwrap();
            fs::rename(&replacement, &target).unwrap();
            let ino_err = port
                .commit_remove(
                    &target,
                    &ExpectedPrior::ExactContent { content, file_id },
                    &sig,
                )
                .unwrap_err();
            assert_eq!(ino_err.code, ErrorCode::TargetChanged);
            assert!(
                target.exists(),
                "different-inode replacement must not be deleted"
            );
        }

        // H1: Symlinked parent ABOVE external CLAUDE_CONFIG_DIR is detected & refused.
        #[cfg(unix)]
        {
            let real_parent = base.join("real-parent");
            let sym_parent = base.join("sym-parent");
            fs::create_dir_all(real_parent.join("claude")).unwrap();
            std::os::unix::fs::symlink(&real_parent, &sym_parent).unwrap();
            let ext_root = sym_parent.join("claude");
            let port_sym = SystemSkillInstall::from_env(
                |k| (k == "CLAUDE_CONFIG_DIR").then(|| ext_root.clone().into_os_string()),
                None,
            );
            let skill_p = ext_root.join("skills/brot/SKILL.md");
            assert!(matches!(
                port_sym.read_file(&skill_p),
                FileState::Symlink {
                    via_parent: true,
                    ..
                }
            ));
        }

        // H1: Dangling symlink at skill.lock is refused without creating its target.
        #[cfg(unix)]
        {
            let lock_state = base.join("dangling-state");
            fs::create_dir_all(lock_state.join("brot/locks")).unwrap();
            let secret_target = base.join("should-not-be-created");
            std::os::unix::fs::symlink(&secret_target, lock_state.join("brot/locks/skill.lock"))
                .unwrap();
            let port_lock = SystemSkillInstall::from_env(
                |k| match k {
                    "HOME" => Some(base.clone().into_os_string()),
                    "XDG_STATE_HOME" => Some(lock_state.clone().into_os_string()),
                    _ => None,
                },
                None,
            );
            let lock_err = port_lock
                .commit_write(
                    &base.join("new.json"),
                    &ExpectedPrior::Missing,
                    "{}\n",
                    true,
                    &ReceiptOp::Keep,
                    &sig,
                )
                .unwrap_err();
            assert_eq!(lock_err.code, ErrorCode::NotCleanable);
            assert!(!secret_target.exists());
        }

        // H14: signal raised while waiting on an active advisory lock aborts immediately.
        #[cfg(unix)]
        {
            let lock_file = base.join("brot/locks/skill.lock");
            let held = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_file)
                .unwrap();
            rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
            sig.raise(ErrorCode::Terminated);
            let sig_err = port
                .commit_write(
                    &target,
                    &ExpectedPrior::ExactContent {
                        content: "{\"v\":1}\n".to_owned(),
                        file_id: None,
                    },
                    "{\"v\":2}\n",
                    true,
                    &ReceiptOp::Keep,
                    &sig,
                )
                .unwrap_err();
            assert_eq!(sig_err.code, ErrorCode::Terminated);
            assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":1}\n");
            drop(held);
        }

        // H5: Direct atomic RENAME_EXCHANGE rollback & stage-verify-remove rollback
        // prove zero data loss when an external writer modifies `target` AFTER
        // the pre-commit check and BEFORE the commit syscall.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let race_target = base.join("race-settings.json");
            fs::write(&race_target, "{\"concurrent\":\"user-edit\"}\n").unwrap();
            let parent_fd = open_verified_dir(&base, &port).unwrap();
            let target_name = OsStr::new("race-settings.json");
            let (mut tmp_file, tmp_name) =
                create_private_temp_at(&parent_fd, target_name, &race_target).unwrap();
            tmp_file.write_all(b"{\"brot\":\"stale-write\"}\n").unwrap();
            tmp_file.sync_all().unwrap();
            let tmp_meta = tmp_file.metadata().unwrap();
            let tmp_id = (tmp_meta.dev(), tmp_meta.ino());
            drop(tmp_file);
            let mut guard = DirTempFileGuard::new(&parent_fd, tmp_name.clone());
            let stale_expected = ExpectedPrior::ExactContent {
                content: "{\"original\":1}\n".to_owned(),
                file_id: None,
            };
            let proposed = "{\"brot\":\"stale-write\"}\n";
            let ex_err = commit_exchange_existing(
                &ExchangeTarget {
                    parent_fd: &parent_fd,
                    parent: &base,
                    tmp_name: tmp_name.as_os_str(),
                    tmp_id,
                    proposed_content: proposed,
                    target_name,
                    path: &race_target,
                    expected: &stale_expected,
                },
                &mut guard,
            )
            .unwrap_err();
            drop(guard);
            let race_recovery = base.join(&tmp_name);
            assert_eq!(ex_err.code, ErrorCode::TargetChanged);
            assert!(
                ex_err
                    .message
                    .contains(&race_recovery.display().to_string())
                    && ex_err
                        .message
                        .contains("prior file restored and staged file retained at")
                    && !ex_err.message.contains("displaced concurrent edit"),
                "BROT509 on restored rollback must use neutral retention wording and report path: {}",
                ex_err.message
            );
            assert_eq!(
                fs::read_to_string(&race_target).unwrap(),
                "{\"concurrent\":\"user-edit\"}\n",
                "RENAME_EXCHANGE rollback must restore concurrent writer's edit intact"
            );
            assert!(
                race_recovery.exists(),
                "post-exchange rollback must preserve tmp file on disk for any surviving open FD"
            );

            // H5 surviving open-FD test: an editor opens a non-truncating writable
            // FD while `tmp_id` is transiently at `target`, rollback finishes and
            // returns BROT509 with recovery path, and the editor writes AFTER
            // rollback + guard drop -> late write lands intact at recovery path!
            let dw4_target = base.join("dw4-settings.json");
            let dw4_name = OsStr::new("dw4-settings.json");
            fs::write(&dw4_target, "{\"edit\":1}\n").unwrap();
            let (mut dw4_tmp, dw4_tmp_name) =
                create_private_temp_at(&parent_fd, dw4_name, &dw4_target).unwrap();
            dw4_tmp.write_all(proposed.as_bytes()).unwrap();
            dw4_tmp.sync_all().unwrap();
            let dw4_meta = dw4_tmp.metadata().unwrap();
            let dw4_tmp_id = (dw4_meta.dev(), dw4_meta.ino());
            drop(dw4_tmp);
            let mut dw4_guard = DirTempFileGuard::new(&parent_fd, dw4_tmp_name.clone());
            let mut held_writer_fd: Option<File> = None;
            let dw4_err = commit_exchange_existing_with_hooks(
                &ExchangeTarget {
                    parent_fd: &parent_fd,
                    parent: &base,
                    tmp_name: dw4_tmp_name.as_os_str(),
                    tmp_id: dw4_tmp_id,
                    proposed_content: proposed,
                    target_name: dw4_name,
                    path: &dw4_target,
                    expected: &stale_expected,
                },
                &mut dw4_guard,
                || {},
                || {
                    // Open for writing WITHOUT truncating while `tmp_id` is at `dw4_target`.
                    held_writer_fd =
                        Some(OpenOptions::new().write(true).open(&dw4_target).unwrap());
                },
            )
            .unwrap_err();
            drop(dw4_guard);
            let dw4_recovery = base.join(&dw4_tmp_name);
            assert_eq!(dw4_err.code, ErrorCode::TargetChanged);
            assert!(
                dw4_err
                    .message
                    .contains(&dw4_recovery.display().to_string()),
                "BROT509 must report recovery path for surviving FD: {}",
                dw4_err.message
            );
            // Editor writes AFTER rollback and guard drop complete!
            {
                let mut f = held_writer_fd.take().unwrap();
                f.set_len(0).unwrap();
                f.write_all(b"{\"late-fd-write\":true}\n").unwrap();
                f.sync_all().unwrap();
            }
            assert_eq!(
                fs::read_to_string(&dw4_target).unwrap(),
                "{\"edit\":1}\n",
                "first edit must remain restored at destination"
            );
            assert_eq!(
                fs::read_to_string(&dw4_recovery).unwrap(),
                "{\"late-fd-write\":true}\n",
                "late write through surviving open FD must persist intact at recovery path"
            );

            // H5 double-writer test #1: second writer overwrites `target` IN-PLACE
            // (preserving `tmp_id`!) before pre-rollback check -> `v2` stays live,
            // `v1` is preserved at recovery path, and BROT509 reports the recovery path.
            let dw1_target = base.join("dw1-settings.json");
            let dw1_name = OsStr::new("dw1-settings.json");
            fs::write(&dw1_target, "{\"edit\":1}\n").unwrap();
            let (mut dw1_tmp, dw1_tmp_name) =
                create_private_temp_at(&parent_fd, dw1_name, &dw1_target).unwrap();
            dw1_tmp.write_all(proposed.as_bytes()).unwrap();
            dw1_tmp.sync_all().unwrap();
            let dw1_meta = dw1_tmp.metadata().unwrap();
            let dw1_tmp_id = (dw1_meta.dev(), dw1_meta.ino());
            drop(dw1_tmp);
            let mut dw1_guard = DirTempFileGuard::new(&parent_fd, dw1_tmp_name.clone());
            let dw1_err = commit_exchange_existing_with_hooks(
                &ExchangeTarget {
                    parent_fd: &parent_fd,
                    parent: &base,
                    tmp_name: dw1_tmp_name.as_os_str(),
                    tmp_id: dw1_tmp_id,
                    proposed_content: proposed,
                    target_name: dw1_name,
                    path: &dw1_target,
                    expected: &stale_expected,
                },
                &mut dw1_guard,
                || {
                    // In-place truncate+write keeps the exact same (dev, ino) == dw1_tmp_id!
                    let mut f = OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&dw1_target)
                        .unwrap();
                    f.write_all(b"{\"edit\":2-inplace}\n").unwrap();
                    f.sync_all().unwrap();
                },
                || {},
            )
            .unwrap_err();
            drop(dw1_guard);
            let dw1_recovery = base.join(&dw1_tmp_name);
            assert_eq!(dw1_err.code, ErrorCode::TargetChanged);
            assert!(
                dw1_err
                    .message
                    .contains(&dw1_recovery.display().to_string()),
                "BROT509 must report recovery path: {}",
                dw1_err.message
            );
            assert_eq!(
                fs::read_to_string(&dw1_target).unwrap(),
                "{\"edit\":2-inplace}\n",
                "second writer's in-place edit must remain live"
            );
            assert_eq!(
                fs::read_to_string(&dw1_recovery).unwrap(),
                "{\"edit\":1}\n",
                "first displaced edit must be preserved at recovery path"
            );

            // H5 double-writer test #2: second writer overwrites `target` IN-PLACE
            // BETWEEN precheck and rollback exchange -> post-rollback content check
            // swaps `v2` right back to destination and preserves `v1` at recovery path!
            let dw2_target = base.join("dw2-settings.json");
            let dw2_name = OsStr::new("dw2-settings.json");
            fs::write(&dw2_target, "{\"edit\":1}\n").unwrap();
            let (mut dw2_tmp, dw2_tmp_name) =
                create_private_temp_at(&parent_fd, dw2_name, &dw2_target).unwrap();
            dw2_tmp.write_all(proposed.as_bytes()).unwrap();
            dw2_tmp.sync_all().unwrap();
            let dw2_meta = dw2_tmp.metadata().unwrap();
            let dw2_tmp_id = (dw2_meta.dev(), dw2_meta.ino());
            drop(dw2_tmp);
            let mut dw2_guard = DirTempFileGuard::new(&parent_fd, dw2_tmp_name.clone());
            let dw2_err = commit_exchange_existing_with_hooks(
                &ExchangeTarget {
                    parent_fd: &parent_fd,
                    parent: &base,
                    tmp_name: dw2_tmp_name.as_os_str(),
                    tmp_id: dw2_tmp_id,
                    proposed_content: proposed,
                    target_name: dw2_name,
                    path: &dw2_target,
                    expected: &stale_expected,
                },
                &mut dw2_guard,
                || {},
                || {
                    let mut f = OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&dw2_target)
                        .unwrap();
                    f.write_all(b"{\"edit\":2-mid-rollback}\n").unwrap();
                    f.sync_all().unwrap();
                },
            )
            .unwrap_err();
            drop(dw2_guard);
            let dw2_recovery = base.join(&dw2_tmp_name);
            assert_eq!(dw2_err.code, ErrorCode::TargetChanged);
            assert!(
                dw2_err
                    .message
                    .contains(&dw2_recovery.display().to_string()),
                "BROT509 must report recovery path: {}",
                dw2_err.message
            );
            assert_eq!(
                fs::read_to_string(&dw2_target).unwrap(),
                "{\"edit\":2-mid-rollback}\n",
                "second writer's mid-rollback in-place edit must be restored to destination"
            );
            assert_eq!(
                fs::read_to_string(&dw2_recovery).unwrap(),
                "{\"edit\":1}\n",
                "first displaced edit must be preserved at recovery path"
            );

            // Stage-verify-remove rollback restores concurrent edit intact on uninstall.
            let rm_err = stage_verify_and_remove(
                &parent_fd,
                &base,
                target_name,
                &race_target,
                &stale_expected,
            )
            .unwrap_err();
            assert_eq!(rm_err.code, ErrorCode::TargetChanged);
            assert_eq!(
                fs::read_to_string(&race_target).unwrap(),
                "{\"concurrent\":\"user-edit\"}\n",
                "stage_verify_and_remove rollback must restore concurrent writer's edit intact"
            );

            // H5 double-writer test #3: destination recreated before removal rollback
            // -> preserves recreated file live, keeps displaced edit at staging path,
            // and reports the exact staging recovery path in BROT509.
            let dw3_target = base.join("dw3-settings.json");
            let dw3_name = OsStr::new("dw3-settings.json");
            fs::write(&dw3_target, "{\"rm-edit\":1}\n").unwrap();
            let dw3_err = stage_verify_and_remove_with_hook(
                &parent_fd,
                &base,
                dw3_name,
                &dw3_target,
                &stale_expected,
                || {
                    fs::write(&dw3_target, "{\"rm-edit\":2-recreated}\n").unwrap();
                },
            )
            .unwrap_err();
            assert_eq!(dw3_err.code, ErrorCode::TargetChanged);
            assert_eq!(
                fs::read_to_string(&dw3_target).unwrap(),
                "{\"rm-edit\":2-recreated}\n"
            );
            let recovery_str = dw3_err
                .message
                .split("preserved at ")
                .nth(1)
                .expect("BROT509 must report staging recovery path");
            assert_eq!(
                fs::read_to_string(recovery_str).unwrap(),
                "{\"rm-edit\":1}\n",
                "displaced prior edit must be preserved at reported recovery path"
            );

            // Clean exchange succeeds when prior matches and cleans up the superseded file.
            let FileState::File { content, file_id } = port.read_file(&race_target) else {
                panic!("expected regular file");
            };
            let clean_sig = bitrot_sanitation_core::fakes::FakeSignals::new();
            port.commit_write(
                &race_target,
                &ExpectedPrior::ExactContent { content, file_id },
                "{\"brot\":\"updated\"}\n",
                true,
                &ReceiptOp::Keep,
                &clean_sig,
            )
            .unwrap();
            assert_eq!(
                fs::read_to_string(&race_target).unwrap(),
                "{\"brot\":\"updated\"}\n"
            );
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_receipts_round_trip_bootstrap_remove_and_refuse_symlinks() {
        use bitrot_sanitation_setup::receipts::ReceiptKind;

        let base =
            std::env::temp_dir().join(format!("brot-skill-receipt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let state = base.join("state");
        fs::create_dir_all(&state).unwrap();
        let port = SystemSkillInstall::from_env(
            |k| match k {
                "HOME" => Some(base.clone().into_os_string()),
                "XDG_STATE_HOME" => Some(state.clone().into_os_string()),
                _ => None,
            },
            None,
        );
        let sig = bitrot_sanitation_core::fakes::FakeSignals::new();
        let stub = base.join(".claude/skills/brot/SKILL.md");
        let v1 = "# stub v1\n";
        let r1 = InstallReceipt::for_content(ReceiptKind::SkillStub, &stub, v1);

        // 1. Write target + per-entry receipt atomically under lock.
        port.commit_write(
            &stub,
            &ExpectedPrior::Missing,
            v1,
            false,
            &ReceiptOp::Write(r1.clone()),
            &sig,
        )
        .unwrap();
        assert_eq!(port.read_receipt(&stub), Some(r1.clone()));
        let receipt_file = state
            .join("brot")
            .join(RECEIPTS_SUBDIR)
            .join(receipt_filename(&stub));
        assert!(receipt_file.is_file());

        // 2. Removing the target removes its per-entry receipt too.
        let FileState::File { content, file_id } = port.read_file(&stub) else {
            panic!("expected written stub");
        };
        port.commit_remove(
            &stub,
            &ExpectedPrior::ExactContent { content, file_id },
            &sig,
        )
        .unwrap();
        assert!(port.read_receipt(&stub).is_none());
        assert!(!receipt_file.exists());

        // 3. Bootstrap receipt succeeds only when on-disk bytes match digest.
        fs::create_dir_all(stub.parent().unwrap()).unwrap();
        fs::write(&stub, v1).unwrap();
        let mismatch = InstallReceipt::for_content(ReceiptKind::SkillStub, &stub, "# other\n");
        let err = port.bootstrap_receipt(&stub, &mismatch, &sig).unwrap_err();
        assert_eq!(err.code, ErrorCode::TargetChanged);
        assert!(port.read_receipt(&stub).is_none());

        port.bootstrap_receipt(&stub, &r1, &sig).unwrap();
        assert_eq!(port.read_receipt(&stub), Some(r1));

        // 4. Symlinked receipts directory is refused BEFORE touching the target and fails closed on read.
        #[cfg(unix)]
        {
            let sym_state = base.join("sym-state");
            let real_dir = base.join("real-receipts");
            fs::create_dir_all(sym_state.join("brot")).unwrap();
            fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, sym_state.join("brot").join(RECEIPTS_SUBDIR))
                .unwrap();
            let port_sym = SystemSkillInstall::from_env(
                |k| match k {
                    "HOME" => Some(base.clone().into_os_string()),
                    "XDG_STATE_HOME" => Some(sym_state.clone().into_os_string()),
                    _ => None,
                },
                None,
            );
            let target2 = base.join("untouched.md");
            let r2 = InstallReceipt::for_content(ReceiptKind::SkillStub, &target2, "new\n");
            let err = port_sym
                .commit_write(
                    &target2,
                    &ExpectedPrior::Missing,
                    "new\n",
                    false,
                    &ReceiptOp::Write(r2),
                    &sig,
                )
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::NotCleanable);
            assert!(
                !target2.exists(),
                "symlinked receipts dir must fail before mutating target"
            );
            assert!(port_sym.read_receipt(&stub).is_none());
        }

        let _ = fs::remove_dir_all(&base);
    }
}
