//! In-memory fake for [`SkillInstallPort`] and [`HarnessConfigPort`]
//! (ADR-0001 §3.2).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bitrot_sanitation_core::harness_config::{HarnessConfigPort, HookConfig};
use bitrot_sanitation_core::harness_spec::find_spec;
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::SignalPort;
use bitrot_sanitation_core::{BrotError, ErrorCode};

use crate::install::{ExpectedPrior, FileState, HarnessTargetPaths, SkillInstallPort};
use crate::receipts::{InstallReceipt, ReceiptOp};

/// Alias matching ADR-0001 §3.2 naming (`FakeSkillInstallPort`).
pub type FakeSkillInstallPort = FakeSkillInstall;

/// In-memory fake harness filesystem and receipt store for testing `brot skill`
/// status, install, `--print`, and uninstall without touching the host OS.
#[derive(Debug, Default)]
pub struct FakeSkillInstall {
    detected: BTreeSet<&'static str>,
    files: Mutex<BTreeMap<PathBuf, FileState>>,
    receipts: Mutex<BTreeMap<PathBuf, InstallReceipt>>,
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

    /// Seed a per-entry installation receipt for `path`.
    pub fn seed_receipt(&self, path: impl Into<PathBuf>, receipt: InstallReceipt) {
        self.receipts
            .lock()
            .expect("fake skill receipts lock")
            .insert(path.into(), receipt);
    }

    /// Return the current stored installation receipt for `path`, if any.
    #[must_use]
    pub fn receipt(&self, path: impl AsRef<Path>) -> Option<InstallReceipt> {
        self.receipts
            .lock()
            .expect("fake skill receipts lock")
            .get(path.as_ref())
            .cloned()
    }

    /// Return the number of stored installation receipts.
    #[must_use]
    pub fn receipt_count(&self) -> usize {
        self.receipts
            .lock()
            .expect("fake skill receipts lock")
            .len()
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
        let unavailable = |project_scope: bool| {
            find_spec(harness)
                .and_then(|s| {
                    if project_scope {
                        s.hook_unavailable_project
                    } else {
                        s.hook_unavailable_user
                    }
                })
                .map(str::to_owned)
        };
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
                Harness::Antigravity => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    Some(PathBuf::from("/repo/.agents/hooks.json")),
                    None,
                ),
                Harness::Muse
                | Harness::OpenCode
                | Harness::Borg1
                | Harness::Pi
                | Harness::DeepSeekHarness => (
                    Some(PathBuf::from("/repo/.agents/skills/brot/SKILL.md")),
                    None,
                    unavailable(true),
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
            Harness::Muse | Harness::Borg1 | Harness::Pi | Harness::DeepSeekHarness => (
                Some(PathBuf::from("/home/.agents/skills/brot/SKILL.md")),
                None,
                unavailable(false),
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
                Harness::DeepSeekHarness => vec![PathBuf::from("/repo/.dsh/skills/brot/SKILL.md")],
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
                Harness::DeepSeekHarness => vec![PathBuf::from("/home/.dsh/skills/brot/SKILL.md")],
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

    fn read_receipt(&self, path: &Path) -> Option<InstallReceipt> {
        self.receipts
            .lock()
            .expect("fake skill receipts lock")
            .get(path)
            .cloned()
    }

    fn commit_write(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        content: &str,
        _is_settings_json: bool,
        receipt_op: &ReceiptOp,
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
        drop(files);
        let mut receipts = self.receipts.lock().expect("fake skill receipts lock");
        match receipt_op {
            ReceiptOp::Write(r) => {
                receipts.insert(path.to_path_buf(), r.clone());
            }
            ReceiptOp::Remove => {
                receipts.remove(path);
            }
            ReceiptOp::Keep => {}
        }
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
                drop(files);
                self.receipts
                    .lock()
                    .expect("fake skill receipts lock")
                    .remove(path);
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

    fn bootstrap_receipt(
        &self,
        path: &Path,
        receipt: &InstallReceipt,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError> {
        if let Some(sig) = signals.pending() {
            return Err(BrotError::new(sig, "interrupted by signal"));
        }
        let files = self.files.lock().expect("fake skill lock");
        match files.get(path) {
            Some(FileState::File { content, .. }) if receipt.matches(receipt.kind, content) => {
                self.receipts
                    .lock()
                    .expect("fake skill receipts lock")
                    .insert(path.to_path_buf(), receipt.clone());
                Ok(())
            }
            Some(FileState::Symlink { .. }) => Err(BrotError::new(
                ErrorCode::NotCleanable,
                format!(
                    "refusing to bootstrap receipt for symlink {}",
                    path.display()
                ),
            )),
            Some(FileState::Unreadable(msg)) => Err(BrotError::new(ErrorCode::Io, msg.clone())),
            _ => Err(BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "{} changed before bootstrapping install receipt",
                    path.display()
                ),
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
