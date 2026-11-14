//! The export file format and the pure parts of `db export|import|prune`
//! (NFR-STO-4, 7; design §12.1).
//!
//! An export is one JSON document holding every table, row by row, as
//! `column -> value` maps. Columns are kept generically rather than through
//! the typed rows, so a column no service reads yet (for example
//! `sessions.harness_pid`) still round-trips.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{BrotError, ErrorCode};

/// `format` in every export.
pub const FORMAT: &str = "brot-export";

/// `format_version` this binary writes and reads.
pub const FORMAT_VERSION: u32 = 1;

/// Every table, parents before children (the import order).
pub const TABLES: [&str; 11] = [
    "meta",
    "sessions",
    "session_links",
    "objects",
    "registrations",
    "notes",
    "object_links",
    "blockers",
    "quarantine_items",
    "hook_events",
    "action_log",
];

/// The `meta` key whose presence lets the action-log delete trigger run
/// (design §3.2). It is never exported or imported.
pub const PRUNE_IN_PROGRESS: &str = "prune_in_progress";

/// The `meta` key prefix for ID floors: `id_floor.<table>` holds the highest
/// ID a prune removed from that table, and inserts assign IDs above it, so
/// an ID is never assigned twice (design §3.2, as built P03).
pub const ID_FLOOR_PREFIX: &str = "id_floor.";

/// The tables whose IDs carry a floor.
pub const ID_TABLES: [&str; 6] = [
    "objects",
    "blockers",
    "sessions",
    "registrations",
    "notes",
    "action_log",
];

/// The table an `id_floor.<table>` meta row names, and its floor; `None`
/// for any other row or a malformed value.
#[must_use]
pub fn id_floor(row: &Row) -> Option<(&str, i64)> {
    let table = row.get("key")?.as_str()?.strip_prefix(ID_FLOOR_PREFIX)?;
    let floor = row.get("value")?.as_str()?.parse::<i64>().ok()?;
    (ID_TABLES.contains(&table) && floor >= 0).then_some((table, floor))
}

/// One row: column name to value (integer, real, text, or null).
pub type Row = serde_json::Map<String, Value>;

/// Rows by table name.
pub type Tables = BTreeMap<String, Vec<Row>>;

/// What a store reads for an export: its schema version and every table.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The store's schema version (`PRAGMA user_version` for SQLite).
    pub schema_version: i64,
    /// Every table in [`TABLES`], rows in key order.
    pub tables: Tables,
}

impl Snapshot {
    /// Whether every table except `meta` is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tables
            .iter()
            .all(|(name, rows)| name == "meta" || rows.is_empty())
    }
}

/// An export file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dump {
    /// Always [`FORMAT`].
    pub format: String,
    /// Always [`FORMAT_VERSION`] for files this binary writes.
    pub format_version: u32,
    /// The schema version the rows follow.
    pub schema_version: i64,
    /// The `brot` that wrote it.
    pub brot_version: String,
    /// When it was written (RFC 3339 UTC).
    pub exported_at: String,
    /// The exporting database's machine ID (FR-HOOK-5b).
    pub machine_id: String,
    /// Every table.
    pub tables: Tables,
}

impl Dump {
    /// The file contents: pretty JSON and a final newline.
    #[must_use]
    pub fn to_json(&self) -> Vec<u8> {
        let mut bytes = serde_json::to_vec_pretty(self).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }

    /// Parse an export and check its header.
    ///
    /// # Errors
    /// `BROT201` when it is not a `brot` export of a known format version.
    pub fn from_json(bytes: &[u8]) -> Result<Self, BrotError> {
        let dump: Dump = serde_json::from_slice(bytes).map_err(|e| {
            BrotError::new(
                ErrorCode::Usage,
                format!("the import file is not a brot export: {e}"),
            )
        })?;
        if dump.format != FORMAT {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!(
                    "the import file's format is '{}', not '{FORMAT}'",
                    dump.format
                ),
            ));
        }
        if dump.format_version != FORMAT_VERSION {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!(
                    "export format version {} is not supported (this brot reads {FORMAT_VERSION})",
                    dump.format_version
                ),
            ));
        }
        if let Some(name) = dump.tables.keys().find(|n| !TABLES.contains(&n.as_str())) {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!("the import file has an unknown table '{name}'"),
            ));
        }
        Ok(dump)
    }

    /// Row counts by table.
    #[must_use]
    pub fn row_counts(&self) -> BTreeMap<String, usize> {
        self.tables
            .iter()
            .map(|(k, v)| (k.clone(), v.len()))
            .collect()
    }
}

/// Parse `--cleaned-before`: a date (`2026-11-01`, midnight UTC) or an
/// RFC 3339 timestamp.
///
/// # Errors
/// `BROT201` for anything else.
pub fn parse_cutoff(s: &str) -> Result<jiff::Timestamp, BrotError> {
    let s = s.trim();
    if let Ok(ts) = s.parse::<jiff::Timestamp>() {
        return Ok(ts);
    }
    s.parse::<jiff::civil::Date>()
        .ok()
        .and_then(|d| d.to_zoned(jiff::tz::TimeZone::UTC).ok())
        .map(|z| z.timestamp())
        .ok_or_else(|| {
            BrotError::new(
                ErrorCode::Usage,
                format!("'{s}' is not a date (YYYY-MM-DD) or an RFC 3339 timestamp"),
            )
        })
}

/// Why a `cleaned` or `gone` object past the cutoff is kept anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeepReason {
    /// A surviving object `depends_on` it.
    DependedOn,
    /// An open `object-cleaned` blocker names it.
    BlockerReference,
    /// It has a `pending` or `held` quarantine item.
    Quarantined,
    /// Its rows changed between the export and the delete, so the export
    /// would not hold what the delete removes.
    ChangedDuringPrune,
}

/// What `db prune` would delete.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrunePlan {
    /// Objects to delete, with everything that hangs off them.
    pub prune: Vec<crate::model::ObjectId>,
    /// Objects that qualify by status and date but are kept, and why.
    pub kept: Vec<(crate::model::ObjectId, KeepReason)>,
}

fn int(row: &Row, col: &str) -> Option<i64> {
    row.get(col).and_then(Value::as_i64)
}

fn text<'r>(row: &'r Row, col: &str) -> Option<&'r str> {
    row.get(col).and_then(Value::as_str)
}

/// NFR-STO-7: an object qualifies when its status is `cleaned` or `gone`
/// and its newest action-log entry is before `cutoff` (an object with no
/// entry does not qualify). A qualifying object is kept when a surviving
/// object depends on it, an open `object-cleaned` blocker names it, or it
/// has a `pending` or `held` quarantine item.
#[must_use]
pub fn prune_plan(tables: &Tables, cutoff: &str) -> PrunePlan {
    use std::collections::BTreeSet;

    use crate::model::ObjectId;

    let rows = |name: &str| tables.get(name).map_or(&[][..], Vec::as_slice);
    let mut last: BTreeMap<i64, &str> = BTreeMap::new();
    for a in rows("action_log") {
        if let (Some(o), Some(ts)) = (int(a, "object_id"), text(a, "ts")) {
            let e = last.entry(o).or_insert(ts);
            if ts > *e {
                *e = ts;
            }
        }
    }
    let quarantined: BTreeSet<i64> = rows("quarantine_items")
        .iter()
        .filter(|q| matches!(text(q, "state"), Some("pending" | "held")))
        .filter_map(|q| int(q, "object_id"))
        .collect();
    let mut kept = Vec::new();
    let mut set = BTreeSet::new();
    for o in rows("objects") {
        let Some(id) = int(o, "id") else { continue };
        if !matches!(text(o, "status"), Some("cleaned" | "gone")) {
            continue;
        }
        if !last.get(&id).is_some_and(|ts| *ts < cutoff) {
            continue;
        }
        if quarantined.contains(&id) {
            kept.push((ObjectId(id), KeepReason::Quarantined));
        } else {
            set.insert(id);
        }
    }
    // Keep anything a surviving object still points at; repeat, because a
    // kept object survives and may point at another candidate.
    loop {
        let referenced = set.iter().copied().find_map(|id| {
            let linked = rows("object_links").iter().any(|l| {
                int(l, "dst") == Some(id) && int(l, "src").is_some_and(|s| !set.contains(&s))
            });
            if linked {
                return Some((id, KeepReason::DependedOn));
            }
            let name = ObjectId(id).to_string();
            let blocked = rows("blockers").iter().any(|b| {
                text(b, "condition") == Some("object-cleaned")
                    && text(b, "state") == Some("open")
                    && text(b, "reference") == Some(name.as_str())
                    && int(b, "object_id").is_some_and(|o| !set.contains(&o))
            });
            blocked.then_some((id, KeepReason::BlockerReference))
        });
        match referenced {
            Some((id, why)) => {
                set.remove(&id);
                kept.push((ObjectId(id), why));
            }
            None => break,
        }
    }
    kept.sort_by_key(|k| k.0);
    PrunePlan {
        prune: set.into_iter().map(ObjectId).collect(),
        kept,
    }
}

/// Every row that belongs to object `id`: its own row and the rows that
/// refer to it. `db prune` compares these between the export and the
/// delete.
#[must_use]
pub fn object_rows(tables: &Tables, id: crate::model::ObjectId) -> Vec<(&'static str, Row)> {
    let mut out = Vec::new();
    for table in TABLES {
        let cols: &[&str] = match table {
            "objects" => &["id"],
            "object_links" => &["src", "dst"],
            "registrations" | "notes" | "blockers" | "quarantine_items" | "action_log" => {
                &["object_id"]
            }
            _ => continue,
        };
        for r in tables.get(table).map_or(&[][..], Vec::as_slice) {
            if cols.iter().any(|c| int(r, c) == Some(id.0)) {
                out.push((table, r.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_accepts_dates_and_timestamps() {
        assert_eq!(
            parse_cutoff("2026-11-01").unwrap().to_string(),
            "2026-11-01T00:00:00Z"
        );
        assert_eq!(
            parse_cutoff("2026-11-01T09:30:00Z").unwrap().to_string(),
            "2026-11-01T09:30:00Z"
        );
        assert_eq!(
            parse_cutoff("yesterday").unwrap_err().code,
            ErrorCode::Usage
        );
    }

    fn dump() -> Dump {
        Dump {
            format: FORMAT.to_owned(),
            format_version: FORMAT_VERSION,
            schema_version: 2,
            brot_version: "0.3.0".to_owned(),
            exported_at: "2026-11-14T00:00:00.000Z".to_owned(),
            machine_id: "m".to_owned(),
            tables: Tables::new(),
        }
    }

    #[test]
    fn json_round_trips_and_header_is_checked() {
        let d = dump();
        assert_eq!(Dump::from_json(&d.to_json()).unwrap(), d);
        let mut bad = d.clone();
        bad.format = "other".to_owned();
        assert_eq!(
            Dump::from_json(&bad.to_json()).unwrap_err().code,
            ErrorCode::Usage
        );
        let mut bad = d.clone();
        bad.format_version = 2;
        assert_eq!(
            Dump::from_json(&bad.to_json()).unwrap_err().code,
            ErrorCode::Usage
        );
        let mut bad = d;
        bad.tables.insert("users".to_owned(), Vec::new());
        assert!(
            Dump::from_json(&bad.to_json())
                .unwrap_err()
                .message
                .contains("users")
        );
        assert_eq!(Dump::from_json(b"{}").unwrap_err().code, ErrorCode::Usage);
    }

    fn rows(v: Value) -> Vec<Row> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_object().unwrap().clone())
            .collect()
    }

    fn obj(id: i64, status: &str) -> Value {
        serde_json::json!({ "id": id, "status": status })
    }

    fn act(object: i64, ts: &str) -> Value {
        serde_json::json!({ "object_id": object, "ts": ts })
    }

    fn plan_tables(extra: &[(&str, Value)]) -> Tables {
        let mut t = Tables::new();
        t.insert(
            "objects".to_owned(),
            rows(serde_json::json!([
                obj(1, "cleaned"),
                obj(2, "gone"),
                obj(3, "active"),
                obj(4, "cleaned"),
                obj(5, "cleaned"),
                obj(6, "quarantined")
            ])),
        );
        t.insert(
            "action_log".to_owned(),
            rows(serde_json::json!([
                act(1, "2026-10-01T00:00:00.000Z"),
                act(2, "2026-10-02T00:00:00.000Z"),
                act(3, "2026-10-01T00:00:00.000Z"),
                act(4, "2026-10-01T00:00:00.000Z"),
                act(4, "2026-11-20T00:00:00.000Z"),
                act(6, "2026-10-01T00:00:00.000Z"),
                { "object_id": null, "ts": "2026-10-01T00:00:00.000Z" }
            ])),
        );
        for (name, v) in extra {
            t.insert((*name).to_owned(), rows(v.clone()));
        }
        t
    }

    fn ids(v: &[crate::model::ObjectId]) -> Vec<i64> {
        v.iter().map(|i| i.0).collect()
    }

    #[test]
    fn plan_takes_only_cleaned_and_gone_whose_last_action_is_before_the_cutoff() {
        let p = prune_plan(&plan_tables(&[]), "2026-11-01T00:00:00.000Z");
        // 3 is active, 4's last action is after the cutoff, 5 has no
        // action, 6 is quarantined.
        assert_eq!(ids(&p.prune), [1, 2]);
        assert!(p.kept.is_empty());
        let p = prune_plan(&plan_tables(&[]), "2026-10-02T00:00:00.000Z");
        assert_eq!(ids(&p.prune), [1], "the cutoff is exclusive");
    }

    #[test]
    fn plan_keeps_objects_still_referenced_or_quarantined() {
        let t = plan_tables(&[
            (
                "object_links",
                serde_json::json!([
                    { "src": 3, "dst": 1, "kind": "depends_on" },
                    { "src": 2, "dst": 1, "kind": "depends_on" }
                ]),
            ),
            (
                "blockers",
                serde_json::json!([
                    { "id": 1, "object_id": 3, "condition": "object-cleaned", "reference": "obj_2", "state": "open" }
                ]),
            ),
        ]);
        let p = prune_plan(&t, "2026-11-01T00:00:00.000Z");
        assert!(p.prune.is_empty(), "{p:?}");
        assert_eq!(
            p.kept,
            [
                (crate::model::ObjectId(1), KeepReason::DependedOn),
                (crate::model::ObjectId(2), KeepReason::BlockerReference)
            ]
        );
        // A satisfied blocker no longer holds its reference.
        let t = plan_tables(&[(
            "blockers",
            serde_json::json!([
                { "id": 1, "object_id": 3, "condition": "object-cleaned", "reference": "obj_2", "state": "satisfied" }
            ]),
        )]);
        assert_eq!(
            ids(&prune_plan(&t, "2026-11-01T00:00:00.000Z").prune),
            [1, 2]
        );
    }

    #[test]
    fn a_link_between_two_pruned_objects_does_not_keep_either() {
        let t = plan_tables(&[(
            "object_links",
            serde_json::json!([{ "src": 2, "dst": 1, "kind": "depends_on" }]),
        )]);
        assert_eq!(
            ids(&prune_plan(&t, "2026-11-01T00:00:00.000Z").prune),
            [1, 2]
        );
    }

    #[test]
    fn plan_never_prunes_an_object_with_a_pending_or_held_quarantine_item() {
        for (state, kept) in [
            ("pending", true),
            ("held", true),
            ("restored", false),
            ("purged", false),
            ("abandoned", false),
        ] {
            let t = plan_tables(&[(
                "quarantine_items",
                serde_json::json!([{ "id": 1, "object_id": 1, "state": state }]),
            )]);
            let p = prune_plan(&t, "2026-11-01T00:00:00.000Z");
            if kept {
                assert_eq!(ids(&p.prune), [2], "{state}");
                assert_eq!(
                    p.kept,
                    [(crate::model::ObjectId(1), KeepReason::Quarantined)]
                );
            } else {
                assert_eq!(ids(&p.prune), [1, 2], "{state}");
            }
        }
    }
}
