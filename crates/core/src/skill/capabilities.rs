//! Deterministic capability tokens and negotiation (ADR-0001 §3.2, #6).
//!
//! Replaces hard semver upper-cap ranges (`<0.12.0` / `<0.13.0` in
//! `compat.toml`) with explicit, append-only contract capability tokens
//! (`guide-v1`, `hook-v1`, `hook-v2`) negotiated deterministically by the CLI
//! and companion plugins.

use serde::Serialize;

/// JSON contract schema version for `brot skill compat -o json`.
pub const COMPAT_JSON_SCHEMA_V1: u8 = 1;

/// Schema version stamped into generated `compat.toml` files.
pub const COMPAT_TOML_SCHEMA_VERSION: u8 = 1;

/// Canonical progressive-disclosure agent guide contract (`brot skill view -o table`,
/// `brot skill list`, `brot session current -o json`, `brot status -o json`).
pub const CAP_GUIDE_V1: &str = "guide-v1";

/// Canonical legacy (`v1`) hook contract (`brot hook <harness> <event>`).
pub const CAP_HOOK_V1: &str = "hook-v1";

/// Versioned structured stdin JSON hook envelope `"v": 2` contract with
/// SQLite-backed `sessions.instance_id` lineage tracking (`#9`).
pub const CAP_HOOK_V2: &str = "hook-v2";

/// Required capabilities declared by generated `bitrot-sanitation-skill` bundles.
pub const REQUIRED_PLUGIN_CAPABILITIES: &[&str] = &[CAP_GUIDE_V1, CAP_HOOK_V1];

/// Optional capabilities declared by generated `bitrot-sanitation-skill` bundles.
pub const OPTIONAL_PLUGIN_CAPABILITIES: &[&str] = &[CAP_HOOK_V2];

/// Machine-readable feature capabilities advertised by `brot --version -o json`,
/// `brot session current -o json`, `brot skill view -o json`, and
/// `brot skill compat -o json` (design §12.1, §15; append-only).
pub const BUILTIN_CAPABILITIES: &[&str] = &[
    "post-compact-context",
    "cleanup-policy",
    "soft-delete-modes",
    "pre-tool-guard",
    "rule-registry",
    "custom-rules",
    "auto-close-capture",
    "reconcile",
    "ignored-nested-repositories",
    "cli-skill-guide",
    "skill-setup",
    "status-sweep",
    "check-registry",
    CAP_GUIDE_V1,
    CAP_HOOK_V1,
    CAP_HOOK_V2,
    "handoff-v1",
];

/// Deterministic capability negotiation result returned by
/// `brot skill compat` and [`negotiate_capabilities`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapabilityNegotiation {
    /// JSON contract schema version (`1`).
    pub v: u8,
    /// `true` iff every required capability is supported by this binary.
    pub compatible: bool,
    /// Installed `brot` version string.
    pub version: String,
    /// Database schema version supported by this binary.
    pub schema_version: usize,
    /// Highest supported hook stdin JSON envelope version (`2` when `hook-v2`
    /// is available, `1` when `hook-v1` is available, `0` otherwise).
    pub hook_envelope_version: u8,
    /// Deduplicated required capability tokens checked, in request order.
    pub required: Vec<String>,
    /// Deduplicated optional capability tokens checked, in request order.
    pub optional: Vec<String>,
    /// Required capabilities supported by this binary.
    pub satisfied_required: Vec<String>,
    /// Required capabilities missing from this binary.
    pub missing_required: Vec<String>,
    /// Optional capabilities supported by this binary.
    pub satisfied_optional: Vec<String>,
    /// Optional capabilities not present in this binary.
    pub missing_optional: Vec<String>,
    /// Complete capability list advertised by this binary.
    pub available: Vec<String>,
}

/// Evaluate `required` and `optional` capability tokens against `available`
/// deterministically (zero semver range parsing, zero upper-cap fragility).
#[must_use]
pub fn negotiate_capabilities(
    version: &str,
    schema_version: usize,
    available: &[&str],
    required: &[&str],
    optional: &[&str],
) -> CapabilityNegotiation {
    let dedup = |items: &[&str]| -> Vec<String> {
        let mut out = Vec::with_capacity(items.len());
        for &item in items {
            let trimmed = item.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
        out
    };

    let required = dedup(required);
    let optional = dedup(optional);
    let mut satisfied_required = Vec::new();
    let mut missing_required = Vec::new();
    for cap in &required {
        if available.contains(&cap.as_str()) {
            satisfied_required.push(cap.clone());
        } else {
            missing_required.push(cap.clone());
        }
    }

    let mut satisfied_optional = Vec::new();
    let mut missing_optional = Vec::new();
    for cap in &optional {
        if available.contains(&cap.as_str()) {
            satisfied_optional.push(cap.clone());
        } else {
            missing_optional.push(cap.clone());
        }
    }

    let hook_envelope_version = if available.contains(&CAP_HOOK_V2) {
        2
    } else if available.contains(&CAP_HOOK_V1) {
        1
    } else {
        0
    };

    CapabilityNegotiation {
        v: COMPAT_JSON_SCHEMA_V1,
        compatible: missing_required.is_empty(),
        version: version.to_owned(),
        schema_version,
        hook_envelope_version,
        required,
        optional,
        satisfied_required,
        missing_required,
        satisfied_optional,
        missing_optional,
        available: available.iter().map(|&s| s.to_owned()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn builtin_capabilities_are_unique_and_include_negotiation_tokens() {
        let mut seen = BTreeSet::new();
        for &cap in BUILTIN_CAPABILITIES {
            assert!(seen.insert(cap), "duplicate capability token '{cap}'");
        }
        assert!(seen.contains(CAP_GUIDE_V1));
        assert!(seen.contains(CAP_HOOK_V1));
        assert!(seen.contains(CAP_HOOK_V2));
        assert!(seen.contains("cli-skill-guide"));
        assert!(seen.contains("skill-setup"));
    }

    #[test]
    fn negotiate_capabilities_is_deterministic_and_version_agnostic() {
        // Any future semver (e.g. 0.13.0 or 1.4.2) with the required capability
        // tokens stays compatible with zero upper-cap breakage.
        let ok = negotiate_capabilities(
            "1.4.2",
            16,
            BUILTIN_CAPABILITIES,
            REQUIRED_PLUGIN_CAPABILITIES,
            OPTIONAL_PLUGIN_CAPABILITIES,
        );
        assert!(ok.compatible);
        assert_eq!(ok.v, 1);
        assert_eq!(ok.hook_envelope_version, 2);
        assert_eq!(ok.satisfied_required, vec!["guide-v1", "hook-v1"]);
        assert!(ok.missing_required.is_empty());
        assert_eq!(ok.satisfied_optional, vec!["hook-v2"]);
        assert!(ok.missing_optional.is_empty());

        // Missing optional capability keeps compatible = true and falls back to hook v1.
        let v1_only = negotiate_capabilities(
            "0.12.5",
            16,
            &[CAP_GUIDE_V1, CAP_HOOK_V1],
            REQUIRED_PLUGIN_CAPABILITIES,
            OPTIONAL_PLUGIN_CAPABILITIES,
        );
        assert!(v1_only.compatible);
        assert_eq!(v1_only.hook_envelope_version, 1);
        assert_eq!(v1_only.missing_optional, vec!["hook-v2"]);

        // Missing required capability fails closed cleanly.
        let missing = negotiate_capabilities(
            "0.12.0",
            16,
            BUILTIN_CAPABILITIES,
            &[CAP_GUIDE_V1, "future-cap-v9"],
            &[CAP_HOOK_V2],
        );
        assert!(!missing.compatible);
        assert_eq!(missing.satisfied_required, vec!["guide-v1"]);
        assert_eq!(missing.missing_required, vec!["future-cap-v9"]);
    }
}
