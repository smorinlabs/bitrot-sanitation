//! Production OS adapter for [`SkillInstallPort`] (`brot skill status`,
//! `install`, `uninstall`).
//!
//! Reads harness files non-blocking with a 1 MiB cap and never quotes file
//! contents in error messages (matching [`crate::harness_config`]). Writes use
//! atomic sibling temp files + rename (CLI Design Standard R5.8).

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::skill::install::{FileState, HarnessTargetPaths, SkillInstallPort};
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// Maximum bytes read from a single skill or hook configuration file.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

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
}

impl SystemSkillInstall {
    /// Resolve harness locations from `var` (the process environment or a test
    /// table) plus optional workspace root for `--project`.
    #[must_use]
    pub fn from_env(var: impl Fn(&str) -> Option<OsString>, workspace: Option<PathBuf>) -> Self {
        let get = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = get("HOME");
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        let config_home = get("XDG_CONFIG_HOME").or_else(|| under_home(".config"));
        let data_home = get("XDG_DATA_HOME").or_else(|| under_home(".local/share"));
        Self {
            claude_code: get("CLAUDE_CONFIG_DIR").or_else(|| under_home(".claude")),
            codex: get("CODEX_HOME").or_else(|| under_home(".codex")),
            muse_config: config_home.as_ref().map(|d| d.join("muse")),
            muse_data: data_home.map(|d| d.join("muse")),
            opencode: get("OPENCODE_CONFIG_DIR")
                .or_else(|| config_home.map(|d| d.join("opencode"))),
            antigravity: under_home(".gemini/config"),
            home,
            workspace,
        }
    }

    fn user_shared_skill_path(&self) -> Option<String> {
        self.home
            .as_ref()
            .map(|h| h.join(".agents/skills/brot/SKILL.md").display().to_string())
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
            let detected = self.is_user_detected(harness)
                || match harness {
                    Harness::ClaudeCode => ws.join(".claude").is_dir(),
                    Harness::Codex => ws.join(".codex").is_dir(),
                    Harness::Antigravity => ws.join(".agents").is_dir(),
                    _ => false,
                };
            let (skill_path, hook_path, reason) = match harness {
                Harness::ClaudeCode => (
                    Some(
                        ws.join(".claude/skills/brot/SKILL.md")
                            .display()
                            .to_string(),
                    ),
                    Some(ws.join(".claude/settings.json").display().to_string()),
                    None,
                ),
                Harness::Codex => (
                    Some(
                        ws.join(".agents/skills/brot/SKILL.md")
                            .display()
                            .to_string(),
                    ),
                    Some(ws.join(".codex/hooks.json").display().to_string()),
                    None,
                ),
                Harness::Muse => (
                    Some(
                        ws.join(".agents/skills/brot/SKILL.md")
                            .display()
                            .to_string(),
                    ),
                    None,
                    Some("Muse hooks require a native verified plugin".to_owned()),
                ),
                Harness::OpenCode => (
                    Some(
                        ws.join(".agents/skills/brot/SKILL.md")
                            .display()
                            .to_string(),
                    ),
                    None,
                    Some("OpenCode plugin files are user-scoped".to_owned()),
                ),
                Harness::Antigravity => (
                    Some(
                        ws.join(".agents/skills/brot/SKILL.md")
                            .display()
                            .to_string(),
                    ),
                    Some(ws.join(".agents/hooks.json").display().to_string()),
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
                    .map(|d| d.join("skills/brot/SKILL.md").display().to_string()),
                self.claude_code
                    .as_ref()
                    .map(|d| d.join("settings.json").display().to_string()),
                None,
            ),
            Harness::Codex => (
                shared_skill,
                self.codex
                    .as_ref()
                    .map(|d| d.join("hooks.json").display().to_string()),
                None,
            ),
            Harness::Muse => (
                shared_skill,
                None,
                Some("Muse hooks require a native verified plugin".to_owned()),
            ),
            Harness::OpenCode => (
                shared_skill,
                self.opencode
                    .as_ref()
                    .map(|d| d.join("plugins/brot.js").display().to_string()),
                None,
            ),
            Harness::Antigravity => (
                shared_skill,
                self.antigravity
                    .as_ref()
                    .map(|d| d.join("hooks.json").display().to_string()),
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

    fn shared_skill_path(&self, project: bool) -> Option<String> {
        if project {
            self.workspace.as_ref().map(|ws| {
                ws.join(".agents/skills/brot/SKILL.md")
                    .display()
                    .to_string()
            })
        } else {
            self.user_shared_skill_path()
        }
    }

    fn read_file(&self, path: &str) -> FileState {
        let p = Path::new(path);
        let meta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return FileState::Missing,
            Err(e) => return FileState::Unreadable(format!("cannot stat {path} ({})", e.kind())),
        };
        let is_symlink = meta.file_type().is_symlink();
        if !is_symlink && !meta.file_type().is_file() {
            return FileState::Unreadable(format!("{path} is not a regular file"));
        }

        let content = read_bounded_utf8(p);
        if is_symlink {
            FileState::Symlink {
                content: content.ok(),
            }
        } else {
            match content {
                Ok(text) => FileState::File(text),
                Err(msg) => FileState::Unreadable(msg),
            }
        }
    }

    fn write_file(&self, path: &str, content: &str) -> Result<(), BrotError> {
        let target = Path::new(path);
        let Some(parent) = target.parent() else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("cannot determine parent directory for {path}"),
            ));
        };
        fs::create_dir_all(parent).map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("creating directory {}: {}", parent.display(), e.kind()),
            )
        })?;

        let existing_perms = fs::metadata(target).ok().map(|m| m.permissions());
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("brot");
        let tmp_path = parent.join(format!(
            ".{file_name}.brot-tmp-{}-{seq}",
            std::process::id()
        ));

        let write_result = (|| -> io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            f.write_all(content.as_bytes())?;
            f.sync_all()?;
            if let Some(perms) = existing_perms {
                f.set_permissions(perms)?;
            }
            drop(f);
            fs::rename(&tmp_path, target)?;
            Ok(())
        })();

        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("writing {path}: {}", e.kind()),
            ));
        }
        Ok(())
    }

    fn remove_file(&self, path: &str) -> Result<(), BrotError> {
        let target = Path::new(path);
        match fs::remove_file(target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("removing {path}: {}", e.kind()),
                ));
            }
        }
        // If we just removed `.../skills/brot/SKILL.md`, remove the now-empty
        // `brot` directory cleanly (ignoring non-empty errors).
        if target.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
            && let Some(parent) = target.parent()
            && parent.file_name().and_then(|n| n.to_str()) == Some("brot")
        {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }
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
