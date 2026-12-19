//! In-memory fake for [`SkillInstallPort`] and [`HarnessConfigPort`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::error::{BrotError, ErrorCode};
use crate::harness_config::HookConfig;
use crate::model::Harness;
use crate::ports::HarnessConfigPort;
use crate::skill::install::{FileState, HarnessTargetPaths, SkillInstallPort};

/// In-memory fake harness filesystem for testing `brot skill` status, install,
/// and uninstall without touching the host OS.
#[derive(Debug, Default)]
pub struct FakeSkillInstall {
    detected: BTreeSet<&'static str>,
    files: Mutex<BTreeMap<String, FileState>>,
    hook_configs: Mutex<BTreeMap<&'static str, HookConfig>>,
    fail_writes: Mutex<BTreeSet<String>>,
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
    pub fn seed_file(&self, path: impl Into<String>, content: impl Into<String>) {
        self.files
            .lock()
            .expect("fake skill lock")
            .insert(path.into(), FileState::File(content.into()));
    }

    /// Seed a symlink at `path`.
    pub fn seed_symlink(&self, path: impl Into<String>, content: Option<String>) {
        self.files
            .lock()
            .expect("fake skill lock")
            .insert(path.into(), FileState::Symlink { content });
    }

    /// Seed an unreadable entry at `path`.
    pub fn seed_unreadable(&self, path: impl Into<String>, reason: impl Into<String>) {
        self.files
            .lock()
            .expect("fake skill lock")
            .insert(path.into(), FileState::Unreadable(reason.into()));
    }

    /// Configure `write_file` to fail on `path`.
    pub fn fail_write(&self, path: impl Into<String>) {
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
    pub fn file_text(&self, path: &str) -> Option<String> {
        match self.files.lock().expect("fake skill lock").get(path) {
            Some(FileState::File(text)) => Some(text.clone()),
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
                    Some("/repo/.claude/skills/brot/SKILL.md".to_owned()),
                    Some("/repo/.claude/settings.json".to_owned()),
                    None,
                ),
                Harness::Codex => (
                    Some("/repo/.agents/skills/brot/SKILL.md".to_owned()),
                    Some("/repo/.codex/hooks.json".to_owned()),
                    None,
                ),
                Harness::Muse => (
                    Some("/repo/.agents/skills/brot/SKILL.md".to_owned()),
                    None,
                    Some("Muse hooks require a native plugin".to_owned()),
                ),
                Harness::OpenCode => (
                    Some("/repo/.agents/skills/brot/SKILL.md".to_owned()),
                    None,
                    Some("OpenCode hooks are user-scoped".to_owned()),
                ),
                Harness::Antigravity => (
                    Some("/repo/.agents/skills/brot/SKILL.md".to_owned()),
                    Some("/repo/.agents/hooks.json".to_owned()),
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

        let (skill_path, hook_path, reason) = match harness {
            Harness::ClaudeCode => (
                Some("/home/.claude/skills/brot/SKILL.md".to_owned()),
                Some("/home/.claude/settings.json".to_owned()),
                None,
            ),
            Harness::Codex => (
                Some("/home/.agents/skills/brot/SKILL.md".to_owned()),
                Some("/home/.codex/hooks.json".to_owned()),
                None,
            ),
            Harness::Muse => (
                Some("/home/.agents/skills/brot/SKILL.md".to_owned()),
                None,
                Some("Muse hooks require a native plugin".to_owned()),
            ),
            Harness::OpenCode => (
                Some("/home/.agents/skills/brot/SKILL.md".to_owned()),
                Some("/home/.config/opencode/plugins/brot.js".to_owned()),
                None,
            ),
            Harness::Antigravity => (
                Some("/home/.agents/skills/brot/SKILL.md".to_owned()),
                Some("/home/.gemini/config/hooks.json".to_owned()),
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
            Some("/repo/.agents/skills/brot/SKILL.md".to_owned())
        } else {
            Some("/home/.agents/skills/brot/SKILL.md".to_owned())
        }
    }

    fn read_file(&self, path: &str) -> FileState {
        self.files
            .lock()
            .expect("fake skill lock")
            .get(path)
            .cloned()
            .unwrap_or(FileState::Missing)
    }

    fn write_file(&self, path: &str, content: &str) -> Result<(), BrotError> {
        if self
            .fail_writes
            .lock()
            .expect("fake skill fail_writes lock")
            .contains(path)
        {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("injected write failure for {path}"),
            ));
        }
        self.files
            .lock()
            .expect("fake skill lock")
            .insert(path.to_owned(), FileState::File(content.to_owned()));
        Ok(())
    }

    fn remove_file(&self, path: &str) -> Result<(), BrotError> {
        self.files.lock().expect("fake skill lock").remove(path);
        Ok(())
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
