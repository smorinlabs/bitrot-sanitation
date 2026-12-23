//! Per-entry `$XDG_STATE_HOME/brot/install-receipts/` installation receipts
//! backed by `sha2::Sha256` (ADR-0001 §3.2 / Q6.B).
//!
//! Every file created or updated by `brot skill install` gets one small JSON
//! receipt file named `<sha256(target_path_bytes)>.json` recording the exact
//! SHA-256 digest of the bytes `brot` wrote. On subsequent upgrades or
//! uninstalls, matching the on-disk SHA-256 against the receipt proves the
//! file is unmodified and owned by `brot` without maintaining growing release
//! commit-hash lists; any hand edit changes the digest and preserves the file
//! as `foreign`.

use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Current on-disk receipt schema version.
pub const RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Subdirectory under `$XDG_STATE_HOME/brot/` holding per-entry receipt JSON files.
pub const RECEIPTS_SUBDIR: &str = "install-receipts";

/// Compute the lowercase hex SHA-256 digest of `bytes` using `sha2::Sha256`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Deterministic per-entry receipt filename (`<sha256(os_path_bytes)>.json`)
/// preserving raw OS path bytes without lossy UTF-8 conversion.
#[must_use]
pub fn receipt_filename(target_path: &Path) -> String {
    format!(
        "{}.json",
        sha256_hex(target_path.as_os_str().as_encoded_bytes())
    )
}

/// Kind of managed artifact recorded by an [`InstallReceipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReceiptKind {
    /// Direct CLI-installed `SKILL.md` thin stub.
    SkillStub,
    /// Direct CLI-installed OpenCode `plugins/brot.js`.
    OpenCodePlugin,
    /// Direct CLI-merged JSON hook settings (`settings.json` / `hooks.json`).
    JsonHooks,
}

/// One per-entry installation receipt stored under `$XDG_STATE_HOME/brot/install-receipts/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallReceipt {
    /// Receipt schema version (`1`).
    pub v: u32,
    /// Managed artifact kind.
    pub kind: ReceiptKind,
    /// Display path of the managed destination (diagnostic only; identity is the filename hash).
    pub path: String,
    /// Lowercase 64-char hex SHA-256 of the exact UTF-8 bytes written by `brot`.
    pub sha256: String,
}

impl InstallReceipt {
    /// Construct a v1 receipt for UTF-8 `content` written to `path`.
    #[must_use]
    pub fn for_content(kind: ReceiptKind, path: &Path, content: &str) -> Self {
        Self {
            v: RECEIPT_SCHEMA_VERSION,
            kind,
            path: path.display().to_string(),
            sha256: sha256_hex(content.as_bytes()),
        }
    }

    /// Whether this receipt proves ownership of `content` for `expected_kind`.
    #[must_use]
    pub fn matches(&self, expected_kind: ReceiptKind, content: &str) -> bool {
        self.v == RECEIPT_SCHEMA_VERSION
            && self.kind == expected_kind
            && is_valid_sha256_hex(&self.sha256)
            && self.sha256 == sha256_hex(content.as_bytes())
    }

    /// Parse a receipt JSON document, failing closed (`None`) on malformed
    /// JSON, unsupported versions, or invalid digest strings.
    #[must_use]
    pub fn parse_json(text: &str) -> Option<Self> {
        let parsed: Self = serde_json::from_str(text).ok()?;
        if parsed.v != RECEIPT_SCHEMA_VERSION || !is_valid_sha256_hex(&parsed.sha256) {
            return None;
        }
        Some(parsed)
    }

    /// Serialize this receipt as pretty-printed JSON with a trailing newline.
    ///
    /// # Errors
    /// Propagates any JSON serialization failure.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        let mut s = serde_json::to_string_pretty(self)?;
        s.push('\n');
        Ok(s)
    }
}

/// Receipt update requested alongside an atomic target write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptOp {
    /// Write or replace the target's per-entry receipt after target commit.
    Write(InstallReceipt),
    /// Remove the target's per-entry receipt after target commit (for example
    /// uninstall stripping brot hooks from a shared `settings.json`).
    Remove,
    /// Leave any receipt unchanged.
    Keep,
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_matches_fips_180_4_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn receipt_round_trip_and_tamper_rejection() {
        let path = Path::new("/home/.claude/skills/brot/SKILL.md");
        let content = "# brot stub v99\n";
        let receipt = InstallReceipt::for_content(ReceiptKind::SkillStub, path, content);
        assert!(receipt.matches(ReceiptKind::SkillStub, content));
        assert!(!receipt.matches(ReceiptKind::OpenCodePlugin, content));
        assert!(!receipt.matches(ReceiptKind::SkillStub, "# edited\n"));

        let json = receipt.to_json_pretty().expect("serialize receipt");
        let decoded = InstallReceipt::parse_json(&json).expect("parse receipt");
        assert_eq!(decoded, receipt);

        // Fail closed on bad schema version, bad digest, or corrupt JSON.
        assert!(InstallReceipt::parse_json("{bad").is_none());
        assert!(
            InstallReceipt::parse_json(
                r#"{"v":99,"kind":"skill-stub","path":"/x","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}"#
            )
            .is_none()
        );
        assert!(
            InstallReceipt::parse_json(
                r#"{"v":1,"kind":"skill-stub","path":"/x","sha256":"not-hex"}"#
            )
            .is_none()
        );
    }

    #[test]
    fn receipt_filename_is_deterministic_and_distinct() {
        let a = receipt_filename(Path::new("/home/.claude/skills/brot/SKILL.md"));
        let b = receipt_filename(Path::new("/home/.agents/skills/brot/SKILL.md"));
        assert_eq!(a.len(), 64 + 5);
        assert!(a.ends_with(".json"));
        assert_ne!(a, b);
        assert_eq!(
            a,
            receipt_filename(Path::new("/home/.claude/skills/brot/SKILL.md"))
        );
    }
}
