//! Harness setup and installation reconciliation (`brot skill status`,
//! `install`, `install --print`, and `uninstall`; ADR-0001 §3.2 / Q6.B).
//!
//! All setup logic lives here rather than in `bitrot-sanitation-core`:
//! - [`receipts`]: per-entry `$XDG_STATE_HOME/brot/install-receipts/` receipt
//!   format and `sha2` SHA-256 digest verification.
//! - [`legacy_migrate`]: frozen, non-growing pre-receipt (`<= v0.12.0`) legacy
//!   bootstrap matcher preserving user-edited and plugin-owned files.
//! - [`json_hooks`]: lossless JSON validation and exact-ownership hook patching
//!   for Claude Code, Codex, and Antigravity.
//! - [`install`]: [`SkillInstallPort`], immutable planning, receipt-backed
//!   ownership classification, and lock/signal-aware execution.
//! - [`mod@print`]: strictly read-only `brot skill install --print` artifact output.
//! - [`fake`]: in-memory [`FakeSkillInstall`] / [`FakeSkillInstallPort`] test
//!   double.

pub mod fake;
pub mod install;
pub mod json_hooks;
pub mod legacy_migrate;
pub mod print;
pub mod receipts;

pub use fake::{FakeSkillInstall, FakeSkillInstallPort};
pub use install::SkillInstallPort;
