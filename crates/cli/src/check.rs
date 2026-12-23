//! `brot check list` and `brot check view <code|id>` (P36).
//!
//! Inspects the fixed, non-configurable safety check registry in
//! [`bitrot_sanitation_core::checks`]. Dispatched before config or database
//! opens so check inspection never creates, migrates, or reads a database.

use std::io::{self, Write};

use bitrot_sanitation_core::checks::{self, CheckCategory, CheckSpec, RefusalMappingRule};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;
use serde_json::json;

use crate::commands::{CheckCategoryArg, CheckCmd, CheckTypeArg};
use crate::render::{Rendered, json_line, row};

/// Summary row for one fixed safety check in `brot check list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckSummaryView {
    /// Fixed Ruff-style code (for example `K101`, `K201`, `K301`, `K401`).
    pub code: &'static str,
    /// Stable descriptive safety-direction slug (for example `git.worktree-clean`).
    pub id: &'static str,
    /// Category (`git`, `github`, `fs`, `session`).
    pub category: CheckCategory,
    /// Object types evaluated by this check.
    pub applies_to: Vec<&'static str>,
    /// Existing `RefusalKey` / `ErrorCode` values mapped from `block`.
    pub block_maps_to: Vec<&'static str>,
    /// Whether `block` is a hard stop (`--override` cannot bypass).
    pub never_overridable: bool,
    /// Concise one-line description.
    pub summary: &'static str,
}

/// Payload for `brot check list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckListView {
    /// Always `false`: safety checks are fixed and never configurable.
    pub configurable: bool,
    /// Matching checks in canonical registry order.
    pub checks: Vec<CheckSummaryView>,
}

/// Four-state semantics documented in `brot check view <id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckStatesDoc {
    /// Meaning of `pass`.
    pub pass: &'static str,
    /// Meaning of `block`.
    pub block: &'static str,
    /// Meaning of `unknown` (always fail-closed).
    pub unknown: &'static str,
    /// Meaning of `skip`.
    pub skip: &'static str,
}

/// Full detail payload for `brot check view <id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckDetailView {
    /// Fixed code (`K101`–`K405`).
    pub code: &'static str,
    /// Descriptive safety-direction slug.
    pub id: &'static str,
    /// Category (`git`, `github`, `fs`, `session`).
    pub category: CheckCategory,
    /// Always `false`: safety checks are fixed and never configurable.
    pub configurable: bool,
    /// First `brot` release shipping this check.
    pub since: &'static str,
    /// Concise one-line summary.
    pub summary: &'static str,
    /// Object types evaluated by this check.
    pub applies_to: Vec<&'static str>,
    /// Four-state safety semantics.
    pub states: CheckStatesDoc,
    /// Existing `RefusalKey` / `ErrorCode` values mapped from `block`.
    pub block_maps_to: Vec<&'static str>,
    /// Per-mapping overridability rules (authoritative for mixed checks like K101/K102).
    pub block_mapping_rules: Vec<RefusalMappingRule>,
    /// Whether every `block` mapping is a hard stop (`--override` cannot bypass).
    pub never_overridable: bool,
    /// Whether mapped refusals mix overridable and never-overridable keys.
    pub mixed_overridability: bool,
}

/// Execute `brot check <list|view>` without touching config or database.
///
/// # Errors
/// `BROT301` when `brot check view <id>` names an unknown code or slug.
pub(crate) fn run(cmd: &CheckCmd) -> Result<Rendered, BrotError> {
    match cmd {
        CheckCmd::List { category, type_ } => {
            let cat = category.map(CheckCategoryArg::into_category);
            let ty = type_.map(CheckTypeArg::as_str);
            let items = checks::filter_checks(cat, ty)
                .into_iter()
                .map(summary_of)
                .collect();
            Ok(Rendered::CheckList(Box::new(CheckListView {
                configurable: false,
                checks: items,
            })))
        }
        CheckCmd::View { id } => {
            let Some(spec) = checks::find_check(id) else {
                return Err(BrotError::new(
                    ErrorCode::NotFound,
                    format!("unknown safety check '{id}'"),
                )
                .with_hint("run 'brot check list' to see all fixed safety checks"));
            };
            Ok(Rendered::CheckDetail(Box::new(detail_of(spec))))
        }
    }
}

fn summary_of(spec: &'static CheckSpec) -> CheckSummaryView {
    CheckSummaryView {
        code: spec.code,
        id: spec.id,
        category: spec.category,
        applies_to: spec.applies_to.to_vec(),
        block_maps_to: spec.refusal_mappings(),
        never_overridable: spec.never_overridable,
        summary: spec.summary,
    }
}

fn detail_of(spec: &'static CheckSpec) -> CheckDetailView {
    CheckDetailView {
        code: spec.code,
        id: spec.id,
        category: spec.category,
        configurable: false,
        since: spec.since,
        summary: spec.summary,
        applies_to: spec.applies_to.to_vec(),
        states: CheckStatesDoc {
            pass: spec.when_pass,
            block: spec.when_block,
            unknown: spec.when_unknown,
            skip: spec.when_skip,
        },
        block_maps_to: spec.refusal_mappings(),
        block_mapping_rules: spec.refusal_mapping_rules(),
        never_overridable: spec.never_overridable && !spec.has_mixed_overridability(),
        mixed_overridability: spec.has_mixed_overridability(),
    }
}

/// Table rendering for `brot check list`.
pub(crate) fn list_table(v: &CheckListView, out: &mut dyn Write) -> io::Result<()> {
    if v.checks.is_empty() {
        return row!(out, "no safety checks match the filter");
    }
    row!(
        out,
        "Safety checks ({}, read-only, non-configurable):",
        v.checks.len()
    )?;
    for c in &v.checks {
        let maps = if c.block_maps_to.is_empty() {
            "-".to_owned()
        } else {
            c.block_maps_to.join(",")
        };
        row!(
            out,
            "  {:<5} {:<30} {:<7} [{}]  {}",
            c.code,
            c.id,
            c.category.as_str(),
            maps,
            c.summary
        )?;
    }
    Ok(())
}

/// Name rendering (`-o name`) for `brot check list`.
pub(crate) fn list_names(v: &CheckListView) -> Vec<String> {
    v.checks.iter().map(|c| c.id.to_owned()).collect()
}

/// JSON rendering for `brot check list` (pinned schema `"v": 1`).
pub(crate) fn list_json(v: &CheckListView) -> serde_json::Value {
    let mut doc = json!(v);
    if let Some(map) = doc.as_object_mut() {
        map.insert("v".to_owned(), json!(crate::render::JSON_SCHEMA_V1));
    }
    doc
}

/// JSON rendering for `brot check view <id>` (pinned schema `"v": 1`).
pub(crate) fn detail_json(v: &CheckDetailView) -> serde_json::Value {
    json!({
        "v": crate::render::JSON_SCHEMA_V1,
        "check": v,
    })
}

/// JSONL rendering for `brot check list`.
pub(crate) fn list_jsonl(v: &CheckListView, out: &mut dyn Write) -> io::Result<()> {
    for c in &v.checks {
        json_line(out, c)?;
    }
    Ok(())
}

/// Table rendering for `brot check view <id>`.
pub(crate) fn detail_table(v: &CheckDetailView, out: &mut dyn Write) -> io::Result<()> {
    row!(out, "{}  {} ({})", v.code, v.id, v.category.as_str())?;
    row!(out, "  summary: {}", v.summary)?;
    row!(out, "  applies-to: {}", v.applies_to.join(", "))?;
    row!(
        out,
        "  configurable: no (fixed safety invariant; since {})",
        v.since
    )?;
    let maps = if v.block_mapping_rules.is_empty() {
        "none".to_owned()
    } else if v.mixed_overridability {
        v.block_mapping_rules
            .iter()
            .map(|r| {
                if r.never_overridable {
                    format!("{} (never overridable)", r.key)
                } else {
                    format!("{} (overridable)", r.key)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        v.block_maps_to.join(", ")
    };
    let hard = if v.mixed_overridability {
        "mixed (per refusal key; never-overridable keys cannot be bypassed)"
    } else if v.never_overridable {
        "hard-stop (never overridable)"
    } else {
        "overridable in explicit 'brot object clean --override'"
    };
    row!(out, "  block-maps-to: {maps}  [{hard}]")?;
    row!(out, "  states:")?;
    row!(out, "    pass:    {}", v.states.pass)?;
    row!(out, "    block:   {}", v.states.block)?;
    row!(out, "    unknown: {}", v.states.unknown)?;
    row!(out, "    skip:    {}", v.states.skip)
}

#[cfg(test)]
mod tests {
    use crate::tests_support::Harness;

    #[test]
    fn check_list_and_view_work_without_opening_store() {
        let h = Harness::new();
        let table = h.ok(&["brot", "check", "list"]);
        assert!(table.contains("K101"), "{table}");
        assert!(table.contains("git.worktree-clean"), "{table}");
        assert!(table.contains("K405"), "{table}");

        let ls = h.ok(&["brot", "check", "ls", "--category", "github"]);
        assert!(ls.contains("K201"), "{ls}");
        assert!(!ls.contains("K101"), "{ls}");

        let by_type = h.ok(&[
            "brot",
            "check",
            "list",
            "--type",
            "remote-branch",
            "-o",
            "name",
        ]);
        assert!(by_type.contains("github.no-stacked-prs"), "{by_type}");
        assert!(!by_type.contains("git.worktree-clean"), "{by_type}");

        let json_list: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "check", "list", "--json"])).unwrap();
        assert_eq!(json_list["configurable"], false);
        assert_eq!(json_list["checks"].as_array().unwrap().len(), 25);

        let view_by_code = h.ok(&["brot", "check", "view", "k101"]);
        assert!(
            view_by_code.contains("K101  git.worktree-clean (git)"),
            "{view_by_code}"
        );
        assert!(
            view_by_code.contains("BROT504:dirty-tree (overridable)"),
            "{view_by_code}"
        );
        assert!(
            view_by_code.contains("BROT504:hidden-changes (never overridable)"),
            "{view_by_code}"
        );
        assert!(view_by_code.contains("unknown:"), "{view_by_code}");

        let view_k101_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "check", "view", "k101", "--json"])).unwrap();
        assert_eq!(view_k101_json["check"]["mixed_overridability"], true);
        assert_eq!(
            view_k101_json["check"]["block_mapping_rules"],
            serde_json::json!([
                {"key": "BROT504:dirty-tree", "never_overridable": false},
                {"key": "BROT504:hidden-changes", "never_overridable": true},
            ])
        );

        let view_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "check", "view", "github.no-open-pr", "--json"]))
                .unwrap();
        assert_eq!(view_json["check"]["code"], "K201");
        assert_eq!(view_json["check"]["configurable"], false);
        assert_eq!(view_json["check"]["block_maps_to"][0], "BROT504:pr-open");

        assert_eq!(h.err(&["brot", "check", "view", "K999"]), "BROT301");

        assert_eq!(h.opens.get(), 0, "brot check must never open the database");
    }
}
