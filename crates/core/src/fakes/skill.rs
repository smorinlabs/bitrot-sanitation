//! In-memory fake for [`SkillInstallPort`] and [`HarnessConfigPort`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::error::{BrotError, ErrorCode};
use crate::harness_config::HookConfig;
use crate::model::Harness;
use crate::ports::{HarnessConfigPort, SignalPort};
use crate::skill::install::{ExpectedPrior, FileState, HarnessTargetPaths, SkillInstallPort};

/// In-memory fake harness filesystem for testing `brot skill` status, install,
/// and uninstall without touching the host OS.
#[derive(Debug, Default)]
pub struct FakeSkillInstall {
    detected: BTreeSet<&'static str>,
    files: Mutex<BTreeMap<PathBuf, FileState>>,
    hook_configs: Mutex<BTreeMap<&'static str, HookConfig>>,
    fail_writes: Mutex<BTreeSet<PathBuf>>,
}

impl FakeSkillInstall {
    /// Construct a fake with the given harnesses marked detected under `/home`.
    #[must_use]
    pub fn with_detected(harnesses: &[Harness]) -> Self {
        Self {
            detected: harnesses.iter().map(|h| h.as_str()).collect(),
            ..Self::default()
        }
    }

    /// Seed a regular UTF-8 file at `path`.
    pub fn seed_file(&self, path: impl Into<PathBuf>, content: impl Into<String>) {
        self.files.lock().expect("fake skill lock").insert(
            path.into(),
            FileState::File {
                content: content.into(),
                file_id: None,
            },
        );
    }

    /// Seed a symlink at `path`.
    pub fn seed_symlink(
        &self,
        path: impl Into<PathBuf>,
        via_parent: bool,
        content: Option<String>,
    ) {
        self.files.lock().expect("fake skill lock").insert(
            path.into(),
            FileState::Symlink {
                via_parent,
                content,
            },
        );
    }

    /// Seed an unreadable entry at `path`.
    pub fn seed_unreadable(&self, path: impl Into<PathBuf>, reason: impl Into<String>) {
        self.files
            .lock()
            .expect("fake skill lock")
            .insert(path.into(), FileState::Unreadable(reason.into()));
    }

    /// Configure `commit_write` to fail on `path`.
    pub fn fail_write(&self, path: impl Into<PathBuf>) {
        self.fail_writes
            .lock()
            .expect("fake skill fail_writes lock")
            .insert(path.into());
    }

    /// Seed the [`HookConfig`] returned by [`HarnessConfigPort::hook_config`].
    pub fn seed_hook_config(&self, harness: Harness, cfg: HookConfig) {
        self.hook_configs
            .lock()
            .expect("fake skill hooks lock")
            .insert(harness.as_str(), cfg);
    }

    /// Return the current text of a regular file, if present.
    #[must_use]
    pub fn file_text(&self, path: impl AsRef<Path>) -> Option<String> {
        match self
            .files
            .lock()
            .expect("fake skill lock")
            .get(path.as_ref())
        {
            Some(FileState::File { content, .. }) => Some(content.clone()),
            _ => None,
        }
    }
}

impl SkillInstallPort for FakeSkillInstall {
    fn harness_paths(&self, harness: Harness, project: bool) -> HarnessTargetPaths {
        let detected = self.detected.contains(harness.as_str());
        if project {
            let (skill_path, hook_path, reason) = match harness {
                Harness::ClaudeCode => (
                    Some(PathBuf::from("/repo/.claude/skills/brot/SKILL.md")),
                    Some(PathBuf::from("/repo/.claude/settings.json")),
                    None,
                ),
                Harness::Codex => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    Some(PathBuf::from("/repo/.codex/hooks.json")),
                    None,
                ),
                Harness::Muse => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    None,
                    Some("Muse hooks require a native plugin".to_owned()),
                ),
                Harness::OpenCode => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    None,
                    Some("OpenCode hooks are user-scoped".to_owned()),
                ),
                Harness::Antigravity => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    Some(PathBuf::from("/repo/.agents/hooks.json")),
                    None,
                ),
                Harness::Borg1 => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    None,
                    Some("Borg One hooks live in config.toml".to_owned()),
                ),
                Harness::Pi => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    None,
                    Some("Pi extensions are managed via pi install or .pi/extensions/".to_owned()),
                ),
                Harness::DeepSeekHarness => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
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

        let (skill_path, hook_path, reason) = match harness {
            Harness::ClaudeCode => (
                Some(PathBuf::from("/home/.claude/skills/brot/SKILL.md")),
                Some(PathBuf::from("/home/.claude/settings.json")),
                None,
            ),
            Harness::Codex => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                Some(PathBuf::from("/home/.codex/hooks.json")),
                None,
            ),
            Harness::Muse => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                None,
                Some("Muse hooks require a native plugin".to_owned()),
            ),
            Harness::OpenCode => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                Some(PathBuf::from("/home/.config/opencode/plugins/brot.js")),
                None,
            ),
            Harness::Antigravity => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                Some(PathBuf::from("/home/.gemini/config/hooks.json")),
                None,
            ),
            Harness::Borg1 => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                None,
                Some("Borg One hooks live in config.toml".to_owned()),
            ),
            Harness::Pi => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                None,
                Some(
                    "Pi extensions are managed via pi install or ~/.pi/agent/extensions/"
                        .to_owned(),
                ),
            ),
            Harness::DeepSeekHarness => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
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
            Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md"))
        } else {
            Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md"))
        }
    }

    fn alternate_skill_paths(&self, harness: Harness, project: bool) -> Vec<PathBuf> {
        if project {
            match harness {
                Harness::Borg1 => vec![PathBuf::from("/repo/.borg1/skills/brot/SKILL.md")],
                Harness::Pi => vec![PathBuf::from("/repo/.pi/skills/brot/SKILL.md")],
                _ => Vec::new(),
            }
        } else {
            match harness {
                Harness::OpenCode => vec![
                    PathBuf::from("/home/.config/opencode/skills/brot/SKILL.md"),
                    PathBuf::from("/home/.config/opencode/skill/brot/SKILL.md"),
                    PathBuf::from("/home/.opencode/skills/brot/SKILL.md"),
                    PathBuf::from("/home/.opencode/skill/brot/SKILL.md"),
                ],
                Harness::Borg1 => vec![PathBuf::from("/home/.borg1/skills/brot/SKILL.md")],
                Harness::Pi => vec![PathBuf::from("/home/.pi/agent/skills/brot/SKILL.md")],
                _ => Vec::new(),
            }
        }
    }

    fn workspace_root(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/repo"))
    }

    fn read_file(&self, path: &Path) -> FileState {
        self.files
            .lock()
            .expect("fake skill lock")
            .get(path)
            .cloned()
            .unwrap_or(FileState::Missing)
    }

    fn commit_write(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        content: &str,
        _is_settings_json: bool,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError> {
        if let Some(sig) = signals.pending() {
            return Err(BrotError::new(sig, "interrupted by signal"));
        }
        if self
            .fail_writes
            .lock()
            .expect("fake skill fail_writes lock")
            .contains(path)
        {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("injected write failure for {}", path.display()),
            ));
        }
        let mut files = self.files.lock().expect("fake skill lock");
        let current = files.get(path).cloned().unwrap_or(FileState::Missing);
        match (expected, current) {
            (ExpectedPrior::Missing, FileState::Missing) => {}
            (
                ExpectedPrior::ExactContent {
                    content: want,
                    file_id: want_id,
                },
                FileState::File {
                    content: got,
                    file_id: got_id,
                },
            ) if want == &got && (want_id.is_none() || *want_id == got_id) => {}
            (_, FileState::Symlink { .. }) => {
                return Err(BrotError::new(
                    ErrorCode::NotCleanable,
                    format!("refusing to write through symlink {}", path.display()),
                ));
            }
            _ => {
                return Err(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!("{} changed since planning; re-run command", path.display()),
                ));
            }
        }
        files.insert(
            path.to_path_buf(),
            FileState::File {
                content: content.to_owned(),
                file_id: None,
            },
        );
        Ok(())
    }

    fn commit_remove(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError> {
        if let Some(sig) = signals.pending() {
            return Err(BrotError::new(sig, "interrupted by signal"));
        }
        let mut files = self.files.lock().expect("fake skill lock");
        let current = files.get(path).cloned().unwrap_or(FileState::Missing);
        match (expected, current) {
            (
                ExpectedPrior::ExactContent {
                    content: want,
                    file_id: want_id,
                },
                FileState::File {
                    content: got,
                    file_id: got_id,
                },
            ) if want == &got && (want_id.is_none() || *want_id == got_id) => {
                files.remove(path);
                Ok(())
            }
            (_, FileState::Symlink { .. }) => Err(BrotError::new(
                ErrorCode::NotCleanable,
                format!("refusing to remove symlink {}", path.display()),
            )),
            _ => Err(BrotError::new(
                ErrorCode::TargetChanged,
                format!("{} changed since planning; re-run command", path.display()),
            )),
        }
    }
}

impl HarnessConfigPort for FakeSkillInstall {
    fn hook_config(&self, harness: Harness) -> HookConfig {
        self.hook_configs
            .lock()
            .expect("fake skill hooks lock")
            .get(harness.as_str())
            .cloned()
            .unwrap_or_else(|| HookConfig::not_declared("not declared", Vec::new()))
    }
}
