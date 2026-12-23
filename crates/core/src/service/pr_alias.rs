//! Engine-owned PR canonical-alias lookup (ADR-0001 §2.3, §3.2).
//!
//! Moved out of `service/guard.rs` so core engine modules (`service.rs`,
//! `clean/pipeline.rs`, `clean_fresh.rs`, `reconcile.rs`, `doctor.rs`) have
//! zero imports from the integrations layer.

use crate::model::ObjectRow;
use crate::store::{StoreRead, StoreResult};

/// True when `meta['rekey.v14']` records at least one skipped PR collision,
/// meaning non-canonical duplicate `pr` rows may still exist in `objects`.
/// Returns `false` immediately on clean databases with zero table scans.
pub(crate) fn has_skipped_v14_pr_collisions(r: &dyn StoreRead) -> StoreResult<bool> {
    let Some(raw) = r.meta_get(crate::dbio::REKEY_V14_META_KEY)? else {
        return Ok(false);
    };
    let count = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("skipped_collisions")?.as_u64())
        .unwrap_or(0);
    Ok(count > 0)
}

fn matches_canonical_pr(o: &ObjectRow, canonical_key: &str) -> bool {
    o.type_key == "pr"
        && (o.locator_key == canonical_key
            || crate::dbio::pr_url_from_row_v14(&o.locator_key, &o.locator_json)
                .is_some_and(|u| crate::types::pr_locator_key(&u) == canonical_key))
}

/// Return all **live** (`is_live_locator()`) `pr` rows whose canonical v14 key
/// equals `canonical_key`, ordered by `id ASC`.
///
/// On clean databases (`skipped_collisions == 0`), performs a single O(1)
/// `object_by_locator` lookup hitting `objects_live_locator`. Used by
/// `register`, `guard`, `close`, `clean`, and `reconcile` ambiguity checks.
pub(crate) fn live_pr_aliases(
    r: &dyn StoreRead,
    canonical_key: &str,
) -> StoreResult<Vec<ObjectRow>> {
    if !has_skipped_v14_pr_collisions(r)? {
        return Ok(r
            .object_by_locator("pr", canonical_key)?
            .into_iter()
            .collect());
    }
    let mut matches: Vec<ObjectRow> = r
        .objects(None)?
        .into_iter()
        .filter(|o| o.is_live_locator() && matches_canonical_pr(o, canonical_key))
        .collect();
    matches.sort_by_key(|o| o.id);
    Ok(matches)
}

/// Return **all** (live and historical) `pr` rows whose canonical v14 key
/// equals `canonical_key`, ordered newest first (`id DESC`, matching
/// [`StoreRead::objects_by_locator_all`]).
///
/// Used by P34 terminal PR hook non-revival and `doctor` reporting.
pub(crate) fn all_pr_aliases(
    r: &dyn StoreRead,
    canonical_key: &str,
) -> StoreResult<Vec<ObjectRow>> {
    if !has_skipped_v14_pr_collisions(r)? {
        return r.objects_by_locator_all("pr", canonical_key);
    }
    let mut matches: Vec<ObjectRow> = r
        .objects(None)?
        .into_iter()
        .filter(|o| matches_canonical_pr(o, canonical_key))
        .collect();
    matches.sort_by_key(|a| std::cmp::Reverse(a.id));
    Ok(matches)
}
