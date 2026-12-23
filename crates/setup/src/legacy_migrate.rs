//! Frozen one-time legacy receipt bootstrap for pre-receipt (`<= v0.12.0`)
//! CLI-installed files (ADR-0001 §3.2 / Q6.B).
//!
//! **FROZEN — DO NOT APPEND NEW RELEASES HERE.** Starting with the release
//! introducing per-entry receipts (post-`v0.12.0`), every `brot skill install`
//! writes a per-entry SHA-256 receipt under
//! `$XDG_STATE_HOME/brot/install-receipts/`, so future template upgrades are
//! recognized strictly by receipt digest rather than commit-hash lists.
//!
//! This module exists solely so users upgrading from pre-receipt `brot <= 0.12.0`
//! can upgrade or uninstall unmodified CLI-installed stubs and OpenCode `brot.js`
//! copies once without `--force`, while strictly preserving hand-edited and
//! plugin-owned (`THIN_STUB_PLUGIN_MD` / `brot-managed-by: "plugin"`) files.

use bitrot_sanitation_core::skill::catalog::THIN_STUB_PLUGIN_MD;

use crate::receipts::sha256_hex;

/// Frozen pre-receipt (`<= v0.12.0`) CLI `SKILL.md` stub digests.
/// Never grows for post-`v0.12.0` releases (which write per-entry receipts).
const FROZEN_PRE_RECEIPT_CLI_STUB_SHA256: &[&str] = &[
    // P32 pre-receipt revisions through v0.11.0
    "499ba4268dc5f1f5a816d97f26bb62ee9f21b45bfde4b0efaec8148b34b97c0a",
    "3b8642041ce7100f7fb009ef5613a4beb32549303bdcbd4c7dd83585c76b8176",
    "258a4df280ec977144a521aed10ab2d18ea363d9553c339262906b2578843e1a",
    "73444818865e389038c5ea142ee3afc67ae951d1b019fd0f5de1e8f509d0c4b7",
    "69a35581b11ec096482c1609a0840f5dfe63c59c74b174c354b153500b44a7f6",
    // Final pre-receipt release (v0.12.0, tagged before per-entry receipts)
    "c0c1b20e9d3b1718a70938e7acc289a04fa10c22a86ccd193941e0b8240f7637",
];

/// Frozen pre-receipt (`<= v0.12.0`) CLI OpenCode `brot.js` digests.
/// Never grows for post-`v0.12.0` releases (which write per-entry receipts).
const FROZEN_PRE_RECEIPT_OPENCODE_JS_SHA256: &[&str] = &[
    // P32 pre-receipt revisions through v0.11.0
    "334214edf246d130763a94472c216414db2a8416801d47dce4d3038b7ffcc566",
    "f631116365132fc1d1d7952e0c26b6d7e616484cdc1f2c2e6b6b0016ea0791cf",
    "0e58b01d7cd6ee7a5046d239d65728cc2db82daf403854a44812e8a1ef0b7dd7",
    "422aae11ff5cc16c0c105551760b4c2e56118ce018d72c7bbaea7a678e53e84c",
    "68627c51221e1994f33f5e94f2a179e2a34fa872a2145105503ae633ef3879d2",
    "b21a6e454a14dc8d214548c5c30de89c84463e81ac879eb2e7f39939a72cd935",
    "98fcf8f92c3e17a7453d81bd4faf7bfa3935e69516aeed405d4e48c0445977c2",
    // Final pre-receipt release (v0.12.0, tagged before per-entry receipts)
    "1a1048e77a11399f04d55446c93d0c7ad8476af1947e6ba7dc07363f90b551b2",
];

/// Extract the value of `key` inside closed YAML frontmatter (`---` ... `---`).
pub(crate) fn frontmatter_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut found: Option<&'a str> = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return found;
        }
        if let Some(rest) = trimmed.strip_prefix(key) {
            found = Some(rest.trim().trim_matches('"').trim_matches('\''));
        }
    }
    None // unclosed frontmatter is never trusted
}

/// Whether `text` is a plugin-owned `SKILL.md` stub that CLI setup MUST NEVER
/// overwrite, claim, or remove (`C1`, `Q6.B`).
#[must_use]
pub fn is_plugin_stub(text: &str) -> bool {
    text == THIN_STUB_PLUGIN_MD || frontmatter_field(text, "brot-managed-by:") == Some("plugin")
}

/// One-time pre-receipt check for an unmodified `<= v0.12.0` CLI-installed
/// `SKILL.md` stub. Always returns `false` for plugin-owned or hand-edited files.
#[must_use]
pub fn is_legacy_pre_receipt_cli_stub(text: &str) -> bool {
    if is_plugin_stub(text) {
        return false;
    }
    let digest = sha256_hex(text.as_bytes());
    FROZEN_PRE_RECEIPT_CLI_STUB_SHA256.contains(&digest.as_str())
}

/// One-time pre-receipt check for an unmodified `<= v0.12.0` CLI-installed
/// OpenCode `brot.js` file.
#[must_use]
pub fn is_legacy_pre_receipt_opencode_js(text: &str) -> bool {
    let digest = sha256_hex(text.as_bytes());
    FROZEN_PRE_RECEIPT_OPENCODE_JS_SHA256.contains(&digest.as_str())
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::skill::catalog::{
        OPENCODE_BROT_JS_CLI, OPENCODE_BROT_JS_PLUGIN, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD,
    };

    use super::*;

    #[test]
    fn plugin_and_hand_edited_files_are_never_claimed_as_legacy_cli() {
        assert!(is_plugin_stub(THIN_STUB_PLUGIN_MD));
        assert!(!is_legacy_pre_receipt_cli_stub(THIN_STUB_PLUGIN_MD));
        assert!(!is_legacy_pre_receipt_cli_stub(&format!(
            "{THIN_STUB_CLI_MD}\n# hand edited\n"
        )));
        assert!(!is_legacy_pre_receipt_opencode_js(OPENCODE_BROT_JS_PLUGIN));
        assert!(!is_legacy_pre_receipt_opencode_js(&format!(
            "{OPENCODE_BROT_JS_CLI}\n// hand edited\n"
        )));
    }

    #[test]
    fn frozen_pre_receipt_tables_cover_v0110_v0120_fixtures_and_reject_future_stubs() {
        const V0_11_0_STUB: &str =
            include_str!("../../../tests/fixtures/skill/skill_stub_cli_v0.11.0.md");
        const V0_12_0_STUB: &str =
            include_str!("../../../tests/fixtures/skill/skill_stub_cli_v0.12.0.md");
        const V0_12_0_OPENCODE_JS: &str =
            include_str!("../../../tests/fixtures/skill/opencode_brot_cli_v0.12.0.js");

        assert_eq!(FROZEN_PRE_RECEIPT_CLI_STUB_SHA256.len(), 6);
        assert_eq!(FROZEN_PRE_RECEIPT_OPENCODE_JS_SHA256.len(), 8);
        assert!(
            is_legacy_pre_receipt_cli_stub(V0_11_0_STUB),
            "v0.11.0 fixture must be recognized by the frozen table"
        );
        assert!(
            is_legacy_pre_receipt_cli_stub(V0_12_0_STUB),
            "v0.12.0 fixture shipped without receipts and must be recognized by the frozen table"
        );
        assert!(
            is_legacy_pre_receipt_opencode_js(V0_12_0_OPENCODE_JS),
            "v0.12.0 OpenCode CLI brot.js fixture shipped without receipts and must be recognized"
        );
        assert!(
            !is_legacy_pre_receipt_cli_stub(
                "---\nname: brot\nbrot-stub-version: \"3\"\nbrot-managed-by: \"cli\"\n---\n# future\n"
            ),
            "future post-v0.12.0 stubs must rely on per-entry receipts"
        );
    }
}
