//! Built-in progressive-disclosure agent guide (`brot skill view`, `list`) and
//! static canonical templates shared with `bitrot-sanitation-setup`.
//!
//! All content here is pure static data compiled into the binary; setup
//! reconciliation, receipts, and `--print` live in `crates/setup`
//! (`bitrot-sanitation-setup`, ADR-0001 §3.2).

pub mod catalog;

pub use catalog::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, OPENCODE_BROT_JS_CLI,
    OPENCODE_BROT_JS_PLUGIN, OVERVIEW_MD, STUB_VERSION, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD,
    TOPICS, TopicSpec, TopicSummary, find_topic, render_all_static, suggest_topic,
};
