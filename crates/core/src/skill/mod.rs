//! Built-in progressive-disclosure agent guide (`brot skill view`, `list`) and
//! static canonical templates shared with `bitrot-sanitation-setup`.
//!
//! All content here is pure static data compiled into the binary; setup
//! reconciliation, receipts, and `--print` live in `crates/setup`
//! (`bitrot-sanitation-setup`, ADR-0001 §3.2).

pub mod capabilities;
pub mod catalog;
pub mod generator;

pub use capabilities::{
    BUILTIN_CAPABILITIES, CAP_GUIDE_V1, CAP_HOOK_V1, CAP_HOOK_V2, COMPAT_JSON_SCHEMA_V1,
    COMPAT_TOML_SCHEMA_VERSION, CapabilityNegotiation, OPTIONAL_PLUGIN_CAPABILITIES,
    REQUIRED_PLUGIN_CAPABILITIES, negotiate_capabilities,
};
pub use catalog::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, OPENCODE_BROT_JS_CLI,
    OPENCODE_BROT_JS_PLUGIN, OVERVIEW_MD, STUB_VERSION, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD,
    TOPICS, TopicSpec, TopicSummary, find_topic, render_all_static, suggest_topic,
};
pub use generator::{
    AssetFileState, AssetGroup, AssetOutputPort, AssetSyncStatus, AssetTarget,
    GENERATE_JSON_SCHEMA_V1, GenerateReport, GeneratedAsset, GeneratedAssetEntry, StubOwner,
    generate_assets, render_antigravity_hooks_json, render_borg1_hooks_toml,
    render_claude_hooks_json, render_codex_hooks_json, render_compat_toml, render_muse_hooks_json,
    render_skill_stub, run_generate_check, run_generate_print, run_generate_write,
    validate_rel_path,
};
