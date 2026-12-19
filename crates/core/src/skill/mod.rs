//! Built-in progressive-disclosure agent guide (`brot skill view`, `list`) and
//! plugin-aware harness integration (`brot skill status`, `install`,
//! `uninstall`).
//!
//! All content and reconciliation logic in this module is pure and performs no
//! OS I/O directly; production filesystem access lives in the facade adapter
//! behind [`install::SkillInstallPort`].

pub mod catalog;
pub mod install;
pub mod json_hooks;

pub use catalog::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, LiveEnvironmentSummary,
    OPENCODE_BROT_JS_CLI, OPENCODE_BROT_JS_PLUGIN, OVERVIEW_MD, STUB_VERSION, THIN_STUB_CLI_MD,
    THIN_STUB_PLUGIN_MD, TOPICS, TopicSpec, TopicSummary, find_topic, render_all_static,
    render_overview_with_live_header, sanitize_inline_markdown, suggest_topic,
};
