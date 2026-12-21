//! The export file format and the pure parts of `db export|import|prune`
//! (NFR-STO-4, 7; design §12.1).
//!
//! An export is one JSON document holding every table, row by row, as
//! `column -> value` maps. Columns are kept generically rather than through
//! the typed rows, so a column no service reads yet (for example
//! `sessions.harness_pid`) still round-trips.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod v16;

pub use v16::{
    BackfillV16Report, IMPORTED_MIGRATION_16_MACHINE_ID, V16ActionInput, V16BackupRefInput,
    V16BlockerInput, V16ClaimInput, V16Input, V16MigrationPlan, V16MoveBlocker, V16MoveNote,
    V16MoveRegistration, V16NewAction, V16NewObject, V16NoteInput, V16ObjectInput,
    V16ObjectLinkInput, V16ObjectUpdate, V16QuarantineInput, V16RegistrationInput,
    V16RepointBlocker, V16RepointLink, V16SessionInput, V16UpdateBackupRef, backfill_v16_tables,
    plan_v16_backfill, reconstruct_rekey_v14_collisions, validate_v16_semantic_integrity,
};

pub(crate) use v16::backup_generation_base;

use crate::error::{BrotError, ErrorCode};
use crate::model::{Action, HarnessSlug, ObjectId, ObjectPlanes, ObjectRow, Status};
use crate::store::{StoreRead, StoreResult};

/// Current SQLite & `InMemoryStore` schema version (`Migration 16`).
pub const CURRENT_SCHEMA_VERSION: i64 = 16;

/// Oldest exported schema version supported by `db import` (`v1`–`v16`).
pub const ROWS_FIT_FROM: i64 = 1;

/// `format` in every export.
pub const FORMAT: &str = "brot-export";

/// `format_version` this binary writes and reads.
pub const FORMAT_VERSION: u32 = 1;

/// Every table, parents before children (the import order).
pub const TABLES: [&str; 13] = [
    "meta",
    "sessions",
    "session_links",
    "objects",
    "registrations",
    "notes",
    "object_links",
    "blockers",
    "quarantine_items",
    "backup_refs",
    "clean_claims",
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

/// The tables whose IDs carry a floor (`backup_refs` added in Migration 16 to
/// prevent ABA ID reuse across detach -> purge -> `db prune`, ADR-0001 §2.3).
pub const ID_TABLES: [&str; 7] = [
    "objects",
    "blockers",
    "sessions",
    "registrations",
    "notes",
    "action_log",
    "backup_refs",
];

/// The largest ID `brot` assigns: 2^53, the largest integer every JSON
/// reader holds exactly. An import accepts row IDs and ID floors only below
/// it, so at least one more ID can always be assigned.
pub const MAX_ID: i64 = 1 << 53;

/// Refuse an import row whose `delete_command` or `check_command` is not
/// null or the JSON text of an argument vector, or whose
/// `check_timeout_ms` is not null or a positive integer (P06 review F15).
/// Both stores call it, so they agree.
///
/// # Errors
/// `BROT201` naming the column.
pub fn check_command_columns(tables: &Tables) -> Result<(), BrotError> {
    let bad = |what: String| {
        BrotError::new(
            ErrorCode::Usage,
            format!("the import file's rows do not fit the schema: {what}"),
        )
    };
    for row in tables.get("objects").into_iter().flatten() {
        for col in ["delete_command", "check_command"] {
            match row.get(col) {
                None | Some(Value::Null) => {}
                Some(Value::String(t)) if crate::cloud::stored_argv(t).is_some() => {}
                Some(v) => {
                    return Err(bad(format!(
                        "objects.{col}: {v} is not an argument vector (JSON text of a \
                         non-empty array of strings) or null"
                    )));
                }
            }
        }
        match row.get("check_timeout_ms") {
            None | Some(Value::Null) => {}
            Some(v) if v.as_i64().is_some_and(|ms| ms > 0) => {}
            Some(v) => {
                return Err(bad(format!(
                    "objects.check_timeout_ms: {v} is not a positive integer or null"
                )));
            }
        }
    }
    Ok(())
}

/// Refuse an import whose row IDs or ID floors are above [`MAX_ID`], or
/// whose `id_floor.*` rows are malformed: past that bound every later
/// insert into the table would fail.
///
/// # Errors
/// `BROT201` naming the table and column, or the floor key.
pub fn check_ids(tables: &Tables) -> Result<(), BrotError> {
    let bad = |what: String| {
        BrotError::new(
            ErrorCode::Usage,
            format!("the import file's {what} is not an ID from 1 to 2^53 - 1"),
        )
        .with_hint("the export was edited or is damaged; use an unmodified export")
    };
    for (table, rows) in tables {
        for r in rows {
            if table == "meta" {
                let Some(key) = text(r, "key").filter(|k| k.starts_with(ID_FLOOR_PREFIX)) else {
                    continue;
                };
                match id_floor(r) {
                    Some((_, floor)) if floor < MAX_ID => {}
                    _ => return Err(bad(key.to_owned())),
                }
            } else if let Some(v) = r.get("id").filter(|v| !v.is_null())
                && !v.as_i64().is_some_and(|i| (1..MAX_ID).contains(&i))
            {
                return Err(bad(format!("{table}.id {v}")));
            }
        }
    }
    Ok(())
}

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
    /// The oldest schema version whose exported rows this store imports
    /// unchanged (no migration since then changed a column).
    pub rows_fit_from: i64,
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
    /// It has a `held` Git backup ref.
    BackupRef,
    /// It has a `clean_claims` row, or leads a claim group (design §3.2).
    Claimed,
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

/// Everything the keep rules read about objects, built in one pass over a
/// snapshot so every rule is a map lookup.
struct Index<'t> {
    /// Object IDs in key order, with their status.
    objects: Vec<(i64, Option<&'t str>)>,
    /// Newest action-log timestamp per object.
    last: HashMap<i64, &'t str>,
    /// Objects with a `pending` or `held` quarantine item.
    quarantined: HashSet<i64>,
    /// Objects with a `held` Git backup ref.
    held_backup_refs: HashSet<i64>,
    /// Objects with `close_verified = 'unverified'` (never pruned before verification).
    unverified_closes: HashSet<i64>,
    /// Objects with a `clean_claims` row, as the claimed object or leader.
    claimed: HashSet<i64>,
    /// `dst -> srcs` of `depends_on` links.
    depended_on_by: HashMap<i64, Vec<i64>>,
    /// `src -> dsts` of `depends_on` links.
    depends_on: HashMap<i64, Vec<i64>>,
    /// Target -> owners of open `object-cleaned` blockers naming it.
    named_by: HashMap<i64, Vec<i64>>,
    /// Owner -> targets its open `object-cleaned` blockers name.
    names: HashMap<i64, Vec<i64>>,
}

/// Extract `(backup_ref, sha)` from the `detail` JSON of a completed local-branch
/// `Action::Clean`. Returns `None` if the clean had no backup ref (for example
/// `--mode hard`). Shared across `quarantine.rs`, `service.rs`, and `db prune`.
#[must_use]
pub(crate) fn extract_branch_backup_ref(detail: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(detail).ok()?;
    if let Some(first) = v
        .get("backup_refs")
        .and_then(|b| b.as_array())
        .and_then(|a| a.first())
    {
        let name = first
            .get("name")
            .or_else(|| first.get("ref"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty());
        let sha = first
            .get("sha")
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty());
        if let (Some(name), Some(sha)) = (name, sha) {
            return Some((name.to_owned(), sha.to_owned()));
        }
    }
    if let Some(effects) = v.get("effects").and_then(|e| e.as_array()) {
        for e in effects {
            if e.get("effect").and_then(|s| s.as_str()) == Some("GitBranchDeleteLocal")
                && let Some(d) = e.get("detail")
            {
                let name = d
                    .get("backup_ref")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                let sha = d
                    .get("sha")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                if let (Some(name), Some(sha)) = (name, sha) {
                    return Some((name.to_owned(), sha.to_owned()));
                }
            }
        }
    }
    None
}

/// Whether an `Action::Clean` detail JSON represents a released claim attempt.
#[must_use]
pub(crate) fn is_released_clean(detail: &str) -> bool {
    serde_json::from_str::<Value>(detail)
        .ok()
        .is_some_and(|v| v.get("outcome").and_then(|o| o.as_str()) == Some("released"))
}

/// Whether an `action_log` detail JSON records Step 3b detachment of
/// `(repo_common_dir, ref_name)` (`detail.backup_ref_detached == true`).
#[must_use]
pub(crate) fn is_backup_ref_detached_for(
    detail: &str,
    repo_common_dir: &str,
    ref_name: &str,
) -> bool {
    serde_json::from_str::<Value>(detail).ok().is_some_and(|v| {
        v.get("backup_ref_detached").and_then(Value::as_bool) == Some(true)
            && v.get("repo_common_dir").and_then(Value::as_str) == Some(repo_common_dir)
            && v.get("ref_name").and_then(Value::as_str) == Some(ref_name)
    })
}

/// Two-part pre-v8 local-branch backup-ref eligibility guard shared across
/// `record_registration` Case B, `restore_local_branch` Phase R1, and `db prune`
/// (ADR-0001 §2.3.2, §2.3.3, §2.3.4).
///
/// Returns `Ok(Some((repo_common_dir, ref_name, sha)))` ONLY when:
/// 1. `obj` is a local `branch` (has `repo`, no `remote`) with ZERO tracked
///    `backup_refs` rows of its own in any state,
/// 2. Its newest completed (non-released) `Action::Clean` carries a backup ref,
/// 3. Guard (a): NO `backup_refs` row on **any** object in **any** state
///    already tracks the same `(repo_common_dir, ref_name)`, AND
/// 4. Guard (b): NO `action_log` entry on `obj.id` with `id > clean_action.id`
///    carries `detail.backup_ref_detached == true` for that `(repo_common_dir, ref_name)`.
///
/// # Errors
/// Storage read failure.
pub(crate) fn eligible_pre_v8_branch_backup(
    r: &dyn StoreRead,
    obj: &ObjectRow,
) -> StoreResult<Option<(String, String, String)>> {
    if obj.type_key != "branch" {
        return Ok(None);
    }
    let Ok(loc) = serde_json::from_str::<Value>(&obj.locator_json) else {
        return Ok(None);
    };
    if loc.get("remote").and_then(Value::as_str).is_some() {
        return Ok(None);
    }
    let Some(repo) = loc
        .get("repo")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    if !r.backup_refs_for_object(obj.id, &[])?.is_empty() {
        return Ok(None);
    }
    let actions = r.actions(Some(obj.id))?;
    let Some(newest_clean) = actions
        .iter()
        .rev()
        .find(|a| a.action == Action::Clean && !is_released_clean(&a.detail))
    else {
        return Ok(None);
    };
    let Some((ref_name, sha)) = extract_branch_backup_ref(&newest_clean.detail) else {
        return Ok(None);
    };
    let clean_id = newest_clean.id.map_or(i64::MIN, |i| i.0);
    // Guard (a): no `backup_refs` row on any object in any state tracks `(repo, ref_name)`.
    if r.backup_refs(&[])?
        .iter()
        .any(|b| b.repo_common_dir == repo && b.ref_name == ref_name)
    {
        return Ok(None);
    }
    // Guard (b): no later action on `obj.id` records detachment of `(repo, ref_name)`.
    if actions.iter().any(|a| {
        a.id.map_or(i64::MIN, |i| i.0) > clean_id
            && is_backup_ref_detached_for(&a.detail, repo, &ref_name)
    }) {
        return Ok(None);
    }
    Ok(Some((repo.to_owned(), ref_name, sha)))
}

fn rows_of<'t>(tables: &'t Tables, name: &str) -> &'t [Row] {
    tables.get(name).map_or(&[][..], Vec::as_slice)
}

impl<'t> Index<'t> {
    fn build(tables: &'t Tables, visits: &mut usize) -> Self {
        let mut ix = Index {
            objects: Vec::new(),
            last: HashMap::new(),
            quarantined: HashSet::new(),
            held_backup_refs: HashSet::new(),
            unverified_closes: HashSet::new(),
            claimed: HashSet::new(),
            depended_on_by: HashMap::new(),
            depends_on: HashMap::new(),
            named_by: HashMap::new(),
            names: HashMap::new(),
        };
        for o in rows_of(tables, "objects") {
            *visits += 1;
            if let Some(id) = int(o, "id") {
                ix.objects.push((id, text(o, "status")));
                if text(o, "close_verified") == Some("unverified") {
                    ix.unverified_closes.insert(id);
                }
            }
        }
        for a in rows_of(tables, "action_log") {
            *visits += 1;
            if let (Some(o), Some(ts)) = (int(a, "object_id"), text(a, "ts")) {
                let e = ix.last.entry(o).or_insert(ts);
                if ts > *e {
                    *e = ts;
                }
            }
        }
        for q in rows_of(tables, "quarantine_items") {
            *visits += 1;
            if matches!(text(q, "state"), Some("pending" | "held"))
                && let Some(o) = int(q, "object_id")
            {
                ix.quarantined.insert(o);
            }
        }
        let mut tracked_bref_objs: HashSet<i64> = HashSet::new();
        let mut tracked_bref_keys: HashSet<(String, String)> = HashSet::new();
        for b in rows_of(tables, "backup_refs") {
            *visits += 1;
            if let Some(o) = int(b, "object_id") {
                tracked_bref_objs.insert(o);
                if text(b, "state") == Some("held") {
                    ix.held_backup_refs.insert(o);
                }
            }
            if let (Some(repo), Some(rname)) = (text(b, "repo_common_dir"), text(b, "ref_name")) {
                tracked_bref_keys.insert((repo.to_owned(), rname.to_owned()));
            }
        }
        // ADR-0001 §2.3.4: protect unpurged pre-v8 local-branch backup refs
        // using the exact same two-part eligibility guard alongside tracked
        // `held` `backup_refs`, so `db prune` never orphans a genuine pre-v8 backup.
        let mut candidate_pre_v8: HashMap<i64, String> = HashMap::new();
        for o in rows_of(tables, "objects") {
            let (Some(id), Some("branch"), Some("cleaned")) =
                (int(o, "id"), text(o, "type"), text(o, "status"))
            else {
                continue;
            };
            if tracked_bref_objs.contains(&id) {
                continue;
            }
            let Some(loc_raw) = text(o, "locator_json") else {
                continue;
            };
            let Ok(loc) = serde_json::from_str::<Value>(loc_raw) else {
                continue;
            };
            if loc.get("remote").and_then(Value::as_str).is_some() {
                continue;
            }
            if let Some(repo) = loc
                .get("repo")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                candidate_pre_v8.insert(id, repo.to_owned());
            }
        }
        if !candidate_pre_v8.is_empty() {
            let mut acts_by_obj: HashMap<i64, Vec<(i64, &str, &str)>> = HashMap::new();
            for a in rows_of(tables, "action_log") {
                if let (Some(oid), Some(aid), Some(kind), Some(detail)) = (
                    int(a, "object_id"),
                    int(a, "id"),
                    text(a, "action"),
                    text(a, "detail"),
                ) && candidate_pre_v8.contains_key(&oid)
                {
                    acts_by_obj
                        .entry(oid)
                        .or_default()
                        .push((aid, kind, detail));
                }
            }
            for (oid, repo) in candidate_pre_v8 {
                let Some(mut acts) = acts_by_obj.remove(&oid) else {
                    continue;
                };
                acts.sort_by_key(|(aid, _, _)| *aid);
                let Some((clean_id, _, clean_detail)) = acts
                    .iter()
                    .rev()
                    .find(|(_, kind, detail)| *kind == "clean" && !is_released_clean(detail))
                else {
                    continue;
                };
                let Some((ref_name, _sha)) = extract_branch_backup_ref(clean_detail) else {
                    continue;
                };
                let tracked_anywhere =
                    tracked_bref_keys.contains(&(repo.clone(), ref_name.clone()));
                let detached_later = acts.iter().any(|(aid, _, detail)| {
                    *aid > *clean_id && is_backup_ref_detached_for(detail, &repo, &ref_name)
                });
                if !tracked_anywhere && !detached_later {
                    ix.held_backup_refs.insert(oid);
                }
            }
        }
        for c in rows_of(tables, "clean_claims") {
            *visits += 1;
            for col in ["object_id", "leader_id"] {
                if let Some(o) = int(c, col) {
                    ix.claimed.insert(o);
                }
            }
        }
        for l in rows_of(tables, "object_links") {
            *visits += 1;
            if let (Some(src), Some(dst)) = (int(l, "src"), int(l, "dst")) {
                ix.depended_on_by.entry(dst).or_default().push(src);
                ix.depends_on.entry(src).or_default().push(dst);
            }
        }
        for b in rows_of(tables, "blockers") {
            *visits += 1;
            let target = text(b, "reference").and_then(|r| r.parse::<ObjectId>().ok());
            if text(b, "condition") == Some("object-cleaned")
                && text(b, "state") == Some("open")
                && let (Some(target), Some(owner)) = (target, int(b, "object_id"))
            {
                ix.named_by.entry(target.0).or_default().push(owner);
                ix.names.entry(owner).or_default().push(target.0);
            }
        }
        ix
    }

    /// Why `id` must stay while only `set` goes, if it must.
    fn held(&self, id: i64, set: &BTreeSet<i64>, visits: &mut usize) -> Option<KeepReason> {
        let survives = |other: &i64| !set.contains(other);
        let empty = Vec::new();
        let by = self.depended_on_by.get(&id).unwrap_or(&empty);
        *visits += by.len();
        if by.iter().any(survives) {
            return Some(KeepReason::DependedOn);
        }
        let by = self.named_by.get(&id).unwrap_or(&empty);
        *visits += by.len();
        by.iter()
            .any(survives)
            .then_some(KeepReason::BlockerReference)
    }

    /// Remove from `set` every object a surviving object still points at,
    /// to a fixed point: an object removed survives, so what it points at
    /// is checked again. Each object is checked once, plus once per
    /// reference from an object that leaves the set.
    fn close(
        &self,
        set: &mut BTreeSet<i64>,
        kept: &mut Vec<(ObjectId, KeepReason)>,
        visits: &mut usize,
    ) {
        let mut todo: Vec<i64> = set.iter().copied().collect();
        while let Some(id) = todo.pop() {
            *visits += 1;
            if !set.contains(&id) {
                continue;
            }
            let Some(why) = self.held(id, set, visits) else {
                continue;
            };
            set.remove(&id);
            kept.push((ObjectId(id), why));
            for refs in [self.depends_on.get(&id), self.names.get(&id)]
                .into_iter()
                .flatten()
            {
                *visits += refs.len();
                todo.extend(refs.iter().copied().filter(|r| set.contains(r)));
            }
        }
    }
}

/// NFR-STO-7: an object qualifies when its status is `cleaned` or `gone`
/// and its newest action-log entry is before `cutoff` (an object with no
/// entry does not qualify). A qualifying object is kept when a surviving
/// object depends on it, an open `object-cleaned` blocker names it, or it
/// has a `pending` or `held` quarantine item or a `clean_claims` row
/// (design §3.2).
#[must_use]
pub fn prune_plan(tables: &Tables, cutoff: &str) -> PrunePlan {
    prune_plan_counted(tables, cutoff, &mut 0)
}

/// [`prune_plan`], counting the rows and references examined in `visits`.
#[must_use]
pub fn prune_plan_counted(tables: &Tables, cutoff: &str, visits: &mut usize) -> PrunePlan {
    let ix = Index::build(tables, visits);
    let mut kept = Vec::new();
    let mut set = BTreeSet::new();
    for &(id, status) in &ix.objects {
        if !matches!(status, Some("cleaned" | "gone")) {
            continue;
        }
        if ix.unverified_closes.contains(&id) {
            continue;
        }
        if ix.last.get(&id).is_none_or(|ts| *ts >= cutoff) {
            continue;
        }
        if ix.claimed.contains(&id) {
            kept.push((ObjectId(id), KeepReason::Claimed));
        } else if ix.quarantined.contains(&id) {
            kept.push((ObjectId(id), KeepReason::Quarantined));
        } else if ix.held_backup_refs.contains(&id) {
            kept.push((ObjectId(id), KeepReason::BackupRef));
        } else {
            set.insert(id);
        }
    }
    ix.close(&mut set, &mut kept, visits);
    kept.sort_by_key(|k| k.0);
    PrunePlan {
        prune: set.into_iter().map(ObjectId).collect(),
        kept,
    }
}

/// The tables that hold an object's rows, and the columns that name it.
const OBJECT_COLUMNS: [(&str, &[&str]); 9] = [
    ("objects", &["id"]),
    ("registrations", &["object_id"]),
    ("notes", &["object_id"]),
    ("object_links", &["src", "dst"]),
    ("blockers", &["object_id"]),
    ("quarantine_items", &["object_id"]),
    ("backup_refs", &["object_id"]),
    ("clean_claims", &["object_id", "leader_id"]),
    ("action_log", &["object_id"]),
];

/// Every object's rows (its own row and every row that refers to it), in
/// one pass over `tables`.
fn rows_by_object<'t>(
    tables: &'t Tables,
    visits: &mut usize,
) -> HashMap<i64, Vec<(&'static str, &'t Row)>> {
    let mut out: HashMap<i64, Vec<(&'static str, &'t Row)>> = HashMap::new();
    for (table, cols) in OBJECT_COLUMNS {
        for r in rows_of(tables, table) {
            *visits += 1;
            let mut seen: [Option<i64>; 2] = [None, None];
            for (slot, c) in cols.iter().enumerate() {
                if let Some(id) = int(r, c)
                    && !seen.contains(&Some(id))
                {
                    seen[slot] = Some(id);
                    out.entry(id).or_default().push((table, r));
                }
            }
        }
    }
    out
}

/// `db prune`'s delete-time plan: from the objects `planned` before the
/// export, delete only those whose rows are unchanged in `current` (so the
/// export holds everything deleted), then close that set against the keep
/// rules in `current`, where surviving means "not in the final delete set".
/// Every planned object ends in exactly one of `prune` and `kept`.
/// `visits` counts the rows and references examined.
#[must_use]
pub fn delete_plan(
    exported: &Tables,
    current: &Tables,
    planned: &[ObjectId],
    cutoff: &str,
    visits: &mut usize,
) -> PrunePlan {
    let before = rows_by_object(exported, visits);
    let after = rows_by_object(current, visits);
    let ix = Index::build(current, visits);
    let mut kept = Vec::new();
    let mut set = BTreeSet::new();
    for id in planned {
        *visits += 1;
        let same = before.get(&id.0) == after.get(&id.0);
        // Unchanged rows mean unchanged status, actions, and quarantine;
        // the cutoff and backup-ref checks are repeated as a guard (a concurrent
        // change on another object could affect pre-v8 backup-ref tracking).
        let qualifies = ix.last.get(&id.0).is_some_and(|ts| *ts < cutoff)
            && !ix.unverified_closes.contains(&id.0)
            && !ix.held_backup_refs.contains(&id.0);
        if same && qualifies && after.contains_key(&id.0) {
            set.insert(id.0);
        } else {
            kept.push((*id, KeepReason::ChangedDuringPrune));
        }
    }
    ix.close(&mut set, &mut kept, visits);
    kept.sort_by_key(|k| k.0);
    PrunePlan {
        prune: set.into_iter().map(ObjectId).collect(),
        kept,
    }
}

/// The `meta` key recording the summary of the v14 PR locator rekey migration,
/// written only when migration 14 actually rekeyed, merged, or skipped rows.
pub const REKEY_V14_META_KEY: &str = "rekey.v14";

/// Summary of v14 PR locator rekeying and safe duplicate merging.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RekeyV14Report {
    /// Non-colliding `pr` objects rewritten to canonical v14 keys.
    pub rekeyed: usize,
    /// Duplicate `pr` loser rows merged into the lowest-ID winner.
    pub merged: usize,
    /// Colliding `pr` groups skipped because a member was claimed, quarantined,
    /// or held backup refs (reported by `brot doctor`).
    pub skipped_collisions: usize,
    /// `pr-merged-or-closed` blocker references rewritten to canonical v14 URLs.
    pub blockers_updated: usize,
}

impl RekeyV14Report {
    /// Whether no rows were rewritten, merged, or skipped.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rekeyed == 0
            && self.merged == 0
            && self.skipped_collisions == 0
            && self.blockers_updated == 0
    }
}

/// Frozen v14 PR URL canonicalizer used by schema migration 14 and `db import`.
///
/// Kept self-contained from [`crate::types::canonical_pr_url`] so later
/// canonicalizer changes never retroactively alter historical migration 14
/// behavior.
#[must_use]
pub fn canonical_pr_url_v14(input: &str) -> Option<String> {
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    let (rest, is_http) = if lower.starts_with("https://") {
        (&s[8..], false)
    } else if lower.starts_with("http://") {
        (&s[7..], true)
    } else {
        return None;
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (raw_host, path) = rest.split_once('/')?;
    if raw_host.is_empty() || raw_host.contains('@') || raw_host.chars().any(char::is_whitespace) {
        return None;
    }
    let host_lower = raw_host.to_ascii_lowercase();
    let (host_part, port): (String, Option<u16>) = if host_lower.starts_with('[') {
        let close = host_lower.find(']')?;
        let ip: std::net::Ipv6Addr = host_lower[1..close].parse().ok()?;
        let after = &host_lower[close + 1..];
        if after.is_empty() {
            (format!("[{ip}]"), None)
        } else {
            let port_str = after.strip_prefix(':')?;
            if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
            (format!("[{ip}]"), Some(p))
        }
    } else if let Some((h, port_str)) = host_lower.rsplit_once(':') {
        if h.is_empty()
            || h.contains(':')
            || h.contains('[')
            || h.contains(']')
            || port_str.is_empty()
            || !port_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
        (h.to_owned(), Some(p))
    } else {
        if host_lower.contains('[') || host_lower.contains(']') {
            return None;
        }
        (host_lower, None)
    };
    if host_part.is_empty() {
        return None;
    }
    let collapsed = if host_part == "www.github.com" {
        "github.com"
    } else {
        host_part.as_str()
    };
    // Canonical output scheme is always `https://`: strip `:443`
    // unconditionally (ensuring idempotency for `http://host:443/...`), and
    // strip `:80` when the input scheme was `http://`.
    let kept_port = port.filter(|&p| p != 443 && !(is_http && p == 80));
    let host = match kept_port {
        Some(p) => format!("{collapsed}:{p}"),
        None => collapsed.to_owned(),
    };
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match segs.as_slice() {
        [owner, repo, "pull", n, ..]
            if !owner.chars().any(char::is_whitespace)
                && !repo.chars().any(char::is_whitespace)
                && !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit()) =>
        {
            let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
            Some(format!(
                "https://{host}/{}/{}/pull/{n}",
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase()
            ))
        }
        _ => None,
    }
}

/// Extract the canonical v14 PR URL for a stored `pr` object row from its
/// `locator_key` (falling back to `locator_json["url"]`).
#[must_use]
pub fn pr_url_from_row_v14(locator_key: &str, locator_json: &str) -> Option<String> {
    if let Some(raw) = locator_key.strip_prefix("pr:")
        && let Some(canon) = canonical_pr_url_v14(raw)
    {
        return Some(canon);
    }
    let parsed: Value = serde_json::from_str(locator_json).ok()?;
    let url = parsed.get("url")?.as_str()?;
    canonical_pr_url_v14(url)
}

/// Canonical v14 `objects.locator_key` and `objects.locator_json` for a PR URL.
#[must_use]
pub fn pr_locator_pair_v14(canonical_url: &str) -> (String, String) {
    let key = format!("pr:{canonical_url}");
    let json = serde_json::json!({ "url": canonical_url }).to_string();
    (key, json)
}

/// One `pr` object row participating in a v14 collision merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrMergeMember {
    /// Object ID.
    pub id: i64,
    /// Lifecycle status text.
    pub status: String,
    /// `orphaned` flag.
    pub orphaned: bool,
    /// `needs_validation` flag.
    pub needs_validation: bool,
    /// `status_checked_at`.
    pub status_checked_at: String,
    /// `status_reason`.
    pub status_reason: String,
    /// `created_at`.
    pub created_at: String,
    /// `updated_at`.
    pub updated_at: String,
    /// `close_verified`.
    pub close_verified: Option<String>,
    /// `close_rule`.
    pub close_rule: Option<String>,
    /// `close_prior_status`.
    pub close_prior_status: Option<String>,
    /// `close_bypass`.
    pub close_bypass: bool,
    /// `revision`.
    pub revision: i64,
    /// `lifetime`.
    pub lifetime: i64,
    /// Whether this member has affirmative validation evidence: an explicit
    /// registration (`human`/`agent`/`agent-requested`) or a `validate` action.
    pub has_validation_evidence: bool,
    /// Highest `action_log.id` for `action = 'clean-hook'` on this member
    /// before remapping histories (keeps unverified terminal merges coherent
    /// with `reconcile::latest_clean_hook`, MA01).
    pub latest_clean_hook_id: Option<i64>,
}

/// Winning `objects` fields computed from merging a colliding PR group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPrState {
    /// Merged lifecycle status.
    pub status: String,
    /// Merged `orphaned` flag.
    pub orphaned: bool,
    /// Merged `needs_validation` flag.
    pub needs_validation: bool,
    /// Merged `status_checked_at`.
    pub status_checked_at: String,
    /// Merged `status_reason`.
    pub status_reason: String,
    /// Earliest `created_at` across all merged members.
    pub created_at: String,
    /// Latest `updated_at` across all merged members.
    pub updated_at: String,
    /// Preserved `close_verified` (only when merged status is terminal).
    pub close_verified: Option<String>,
    /// Preserved `close_rule` (only when merged status is terminal).
    pub close_rule: Option<String>,
    /// Preserved `close_prior_status` (only when merged status is terminal).
    pub close_prior_status: Option<String>,
    /// Preserved `close_bypass` (only when merged status is terminal).
    pub close_bypass: bool,
    /// Monotonic `revision` strictly greater than every merged member.
    pub revision: i64,
    /// Monotonic `lifetime` generation (for live/keep winners, max across
    /// live/keep members only so a terminal loser does not break coalescing on
    /// the surviving live member; for terminal winners, max across all members).
    pub lifetime: i64,
}

/// Whether a merged PR winner cleanly satisfies an `object-cleaned` blocker
/// (matches [`crate::service::evaluate::object_cleaned`]: `cleaned` and not
/// `unverified`).
#[must_use]
pub fn winner_satisfies_object_cleaned(merged: &MergedPrState) -> bool {
    merged.status == "cleaned" && merged.close_verified.as_deref() != Some("unverified")
}

/// Compute the winning `objects` state for a safe PR collision merge:
/// `keep` > live (`blocked` when open blockers remain, else `ready` if all live
/// members were `ready`, else `active`) > best terminal (verified/manual
/// `cleaned` > `gone` > unverified `cleaned`, preserving the chosen terminal
/// member's status/close/checked evidence atomically; unverified ties pick the
/// member owning the highest `CleanHook` action ID so `reconcile` consumes the
/// same close record, MA01).
///
/// Validation safety (`FR-OBJ-5b`, B02): for live/keep winners, `needs_validation`
/// is cleared ONLY when a live/keep member (`active`/`blocked`/`ready`/`keep`)
/// is already validated (`!needs_validation`) AND has affirmative validation
/// evidence (an explicit registration or `validate` action). A terminal alias's
/// historical evidence can never strip `needs_validation` from a live hook-only
/// alias.
///
/// # Errors
/// `BROT101` if `revision` would overflow `i64::MAX`.
pub fn merge_pr_members_v14(
    members: &[PrMergeMember],
    has_open_blockers: bool,
) -> Result<MergedPrState, BrotError> {
    debug_assert!(!members.is_empty());
    let created_at = members
        .iter()
        .map(|m| m.created_at.as_str())
        .min()
        .unwrap_or("")
        .to_owned();
    let updated_at = members
        .iter()
        .map(|m| m.updated_at.as_str())
        .max()
        .unwrap_or("")
        .to_owned();
    let orphaned = members.iter().all(|m| m.orphaned);
    let revision = members
        .iter()
        .map(|m| m.revision)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| BrotError::new(ErrorCode::Io, "revision overflow"))?;
    let all_max_lifetime = members.iter().map(|m| m.lifetime).max().unwrap_or(0);

    fn newest<'a>(iter: &[&'a PrMergeMember]) -> Option<&'a PrMergeMember> {
        iter.iter()
            .copied()
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at).then(a.id.cmp(&b.id)))
    }

    // Strict B02 predicate: require affirmative validation evidence on an
    // already-validated live or kept member.
    let live_needs_validation = !members.iter().any(|m| {
        matches!(m.status.as_str(), "active" | "blocked" | "ready" | "keep")
            && !m.needs_validation
            && m.has_validation_evidence
    });

    let live_or_keep_lifetime = members
        .iter()
        .filter(|m| matches!(m.status.as_str(), "active" | "blocked" | "ready" | "keep"))
        .map(|m| m.lifetime)
        .max()
        .unwrap_or(all_max_lifetime);

    let keeps: Vec<&PrMergeMember> = members.iter().filter(|m| m.status == "keep").collect();
    if let Some(chosen) = newest(&keeps) {
        let status_checked_at = keeps
            .iter()
            .map(|m| m.status_checked_at.as_str())
            .max()
            .unwrap_or("")
            .to_owned();
        return Ok(MergedPrState {
            status: "keep".to_owned(),
            orphaned,
            needs_validation: live_needs_validation,
            status_checked_at,
            status_reason: chosen.status_reason.clone(),
            created_at,
            updated_at,
            close_verified: None,
            close_rule: None,
            close_prior_status: None,
            close_bypass: false,
            revision,
            lifetime: live_or_keep_lifetime,
        });
    }

    let live: Vec<&PrMergeMember> = members
        .iter()
        .filter(|m| matches!(m.status.as_str(), "active" | "blocked" | "ready"))
        .collect();
    if !live.is_empty() {
        let status_checked_at = live
            .iter()
            .map(|m| m.status_checked_at.as_str())
            .max()
            .unwrap_or("")
            .to_owned();
        let (status, status_reason) = if has_open_blockers {
            let blocked: Vec<&PrMergeMember> = live
                .iter()
                .copied()
                .filter(|m| m.status == "blocked")
                .collect();
            let reason = newest(&blocked)
                .map_or_else(|| "open blocker".to_owned(), |m| m.status_reason.clone());
            ("blocked".to_owned(), reason)
        } else {
            let all_ready = live.iter().all(|m| m.status == "ready");
            let chosen = newest(&live);
            let reason = chosen.map_or_else(String::new, |m| m.status_reason.clone());
            (
                if all_ready { "ready" } else { "active" }.to_owned(),
                reason,
            )
        };
        return Ok(MergedPrState {
            status,
            orphaned,
            needs_validation: live_needs_validation,
            status_checked_at,
            status_reason,
            created_at,
            updated_at,
            close_verified: None,
            close_rule: None,
            close_prior_status: None,
            close_bypass: false,
            revision,
            lifetime: live_or_keep_lifetime,
        });
    }

    // All members are terminal (`cleaned` / `gone`):
    // Rank 2: verified/manual `cleaned` (`close_verified != 'unverified'`).
    // Rank 1: `gone` (still verified terminal, ranked below verified `cleaned`
    //   so dependents with `object-cleaned` blockers are not reopened needlessly, n4).
    // Rank 0: unverified `cleaned` (`close_verified == 'unverified'`).
    // For rank 0 ties, compare `latest_clean_hook_id` FIRST so the chosen
    // member's `close_rule` / `close_prior_status` / `status_checked_at` always
    // belong to the same `CleanHook` action that `reconcile::latest_clean_hook`
    // will select after remapping action histories (MA01).
    let terminal_rank = |m: &PrMergeMember| -> u8 {
        if m.status == "cleaned" && m.close_verified.as_deref() != Some("unverified") {
            2
        } else if m.status == "gone" {
            1
        } else {
            0
        }
    };
    let chosen = members.iter().max_by(|a, b| {
        let ra = terminal_rank(a);
        let rb = terminal_rank(b);
        ra.cmp(&rb)
            .then_with(|| {
                if ra == 0 {
                    a.latest_clean_hook_id.cmp(&b.latest_clean_hook_id)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.status_checked_at.cmp(&b.status_checked_at))
            .then_with(|| a.updated_at.cmp(&b.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(MergedPrState {
        status: chosen.map_or_else(|| "cleaned".to_owned(), |m| m.status.clone()),
        orphaned,
        needs_validation: chosen.is_some_and(|m| m.needs_validation),
        status_checked_at: chosen.map_or_else(String::new, |m| m.status_checked_at.clone()),
        status_reason: chosen.map_or_else(String::new, |m| m.status_reason.clone()),
        created_at,
        updated_at,
        close_verified: chosen.and_then(|m| m.close_verified.clone()),
        close_rule: chosen.and_then(|m| m.close_rule.clone()),
        close_prior_status: chosen.and_then(|m| m.close_prior_status.clone()),
        close_bypass: chosen.is_some_and(|m| m.close_bypass),
        revision,
        lifetime: all_max_lifetime,
    })
}

fn member_from_row(
    row: &Row,
    validated_objects: &HashSet<i64>,
    latest_clean_hooks: &HashMap<i64, i64>,
) -> Option<PrMergeMember> {
    let id = int(row, "id")?;
    let status = text(row, "status")?.to_owned();
    Some(PrMergeMember {
        id,
        status,
        orphaned: int(row, "orphaned").unwrap_or(0) != 0,
        needs_validation: int(row, "needs_validation").unwrap_or(0) != 0,
        status_checked_at: text(row, "status_checked_at")?.to_owned(),
        status_reason: text(row, "status_reason")?.to_owned(),
        created_at: text(row, "created_at")?.to_owned(),
        updated_at: text(row, "updated_at")?.to_owned(),
        close_verified: text(row, "close_verified").map(str::to_owned),
        close_rule: text(row, "close_rule").map(str::to_owned),
        close_prior_status: text(row, "close_prior_status").map(str::to_owned),
        close_bypass: int(row, "close_bypass").unwrap_or(0) != 0,
        revision: int(row, "revision").unwrap_or(0),
        lifetime: int(row, "lifetime").unwrap_or(1),
        has_validation_evidence: validated_objects.contains(&id),
        latest_clean_hook_id: latest_clean_hooks.get(&id).copied(),
    })
}

/// Shared strict version-aware pre-validation of an import's rows across both
/// SQLite and `InMemoryStore` (ADR-0001 §2.4 item 5).
///
/// - Across all versions (`v1`–`v16`): validates `sessions.harness`,
///   `hook_events.harness`, and `action_log.harness` via [`HarnessSlug`],
///   rejects unknown tables/columns, wrong JSON types, invalid enum strings,
///   negative counters, duplicate primary keys, self-links, explicit `null` on
///   `NOT NULL` columns, and `hook_events.delivery_key` with `outcome != 'ok'`.
/// - For `schema_version < 16`: enforces table-wide `UNIQUE(type, locator_key)`
///   and accepts historical `'ready'` in `objects.status`.
/// - For `schema_version >= 16`: accepts the 7 three-plane columns (enforcing
///   the M6 three-valued-logic CHECK), `sessions.instance_id`, and
///   `backup_refs.restore_started_at`; forbids persisted `'ready'` in
///   `objects.status`; and allows multi-lifetime duplicate `(type, locator_key)`
///   while requiring at most one live row (`status NOT IN ('cleaned', 'gone',
///   'quarantined')`) per `(type, locator_key)` independent of JSON row order.
///
/// # Errors
/// `BROT201` describing the first failing table/column/constraint.
#[expect(clippy::too_many_lines, reason = "validates all 13 schema tables")]
pub fn validate_import_tables(tables: &Tables, schema_version: i64) -> Result<(), BrotError> {
    let bad = |what: String| {
        BrotError::new(
            ErrorCode::Usage,
            format!("the import file's rows do not fit the schema: {what}"),
        )
    };
    let check_cols = |table: &str, row: &Row, known: &[&str]| -> Result<(), BrotError> {
        if let Some(col) = row.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(bad(format!("table {table} has no column named {col}")));
        }
        Ok(())
    };
    fn req_str<'r>(table: &str, row: &'r Row, col: &str) -> Result<&'r str, BrotError> {
        row.get(col).and_then(Value::as_str).ok_or_else(|| {
            BrotError::new(
                ErrorCode::Usage,
                format!("the import file's rows do not fit the schema: {table}.{col}: expected non-null text"),
            )
        })
    }
    fn opt_str<'r>(table: &str, row: &'r Row, col: &str) -> Result<Option<&'r str>, BrotError> {
        match row.get(col) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(BrotError::new(
                ErrorCode::Usage,
                format!(
                    "the import file's rows do not fit the schema: {table}.{col}: expected text or null"
                ),
            )),
        }
    }
    let str_or = |table: &str, row: &Row, col: &str, def: &str| -> Result<String, BrotError> {
        match row.get(col) {
            None => Ok(def.to_owned()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(bad(format!("{table}.{col}: expected non-null text"))),
        }
    };
    let req_int = |table: &str, row: &Row, col: &str| -> Result<i64, BrotError> {
        row.get(col)
            .and_then(Value::as_i64)
            .ok_or_else(|| bad(format!("{table}.{col}: expected integer")))
    };
    let opt_int = |table: &str, row: &Row, col: &str| -> Result<Option<i64>, BrotError> {
        match row.get(col) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_i64()
                .map(Some)
                .ok_or_else(|| bad(format!("{table}.{col}: expected integer or null"))),
        }
    };
    let int_or = |table: &str, row: &Row, col: &str, def: i64| -> Result<i64, BrotError> {
        match row.get(col) {
            None => Ok(def),
            Some(v) => v
                .as_i64()
                .ok_or_else(|| bad(format!("{table}.{col}: expected integer"))),
        }
    };
    let bool_or_zero = |table: &str, row: &Row, col: &str| -> Result<(), BrotError> {
        let v = int_or(table, row, col, 0)?;
        if matches!(v, 0 | 1) {
            Ok(())
        } else {
            Err(bad(format!("{table}.{col}: expected 0 or 1")))
        }
    };
    let check_enum =
        |table: &str, col: &str, val: &str, allowed: &[&str]| -> Result<(), BrotError> {
            if allowed.contains(&val) {
                Ok(())
            } else {
                Err(bad(format!("{table}.{col}: invalid value '{val}'")))
            }
        };

    const LEGACY_STATUSES: &[&str] = &[
        "active",
        "blocked",
        "ready",
        "cleaning",
        "quarantined",
        "cleaned",
        "gone",
        "keep",
    ];
    const V16_STATUSES: &[&str] = &[
        "active",
        "blocked",
        "cleaning",
        "quarantined",
        "cleaned",
        "gone",
        "keep",
    ];
    let is_v16 = schema_version >= 16;
    let allowed_object_statuses = if is_v16 {
        V16_STATUSES
    } else {
        LEGACY_STATUSES
    };
    const START_SOURCES: &[&str] = &[
        "startup", "resume", "clear", "compact", "fork", "subagent", "unknown",
    ];
    const LIVENESSES: &[&str] = &["active", "ended", "presumed-dead"];
    const SOURCES: &[&str] = &["human", "agent-requested", "agent", "hook", "unattributed"];
    const ACTIONS: &[&str] = &[
        "register",
        "update",
        "link",
        "note",
        "blocker-add",
        "blocker-resolve",
        "blocker-evaluate",
        "validate",
        "clean",
        "clean-manual",
        "clean-hook",
        "restore",
        "purge",
        "adopt",
        "override",
        "check-run",
        "doctor",
        "doctor-fix",
        "reconcile",
        "reconcile-verify",
        "reconcile-reopen",
        "import",
        "prune",
    ];

    if let Some(name) = tables.keys().find(|n| !TABLES.contains(&n.as_str())) {
        return Err(bad(format!("no such table: {name}")));
    }
    check_command_columns(tables)?;

    // sessions
    let mut session_ids: HashSet<i64> = HashSet::new();
    let mut session_keys: HashSet<(&str, &str)> = HashSet::new();
    let session_cols: &[&str] = if is_v16 {
        &[
            "id",
            "harness",
            "harness_session_id",
            "instance_id",
            "start_cwd",
            "start_source",
            "transcript_path",
            "harness_pid",
            "harness_pid_started",
            "liveness",
            "liveness_checked_at",
            "end_reason",
            "started_at",
            "ended_at",
            "last_event_at",
            "last_fyi_at",
        ]
    } else {
        &[
            "id",
            "harness",
            "harness_session_id",
            "start_cwd",
            "start_source",
            "transcript_path",
            "harness_pid",
            "harness_pid_started",
            "liveness",
            "liveness_checked_at",
            "end_reason",
            "started_at",
            "ended_at",
            "last_event_at",
            "last_fyi_at",
        ]
    };
    for row in rows_of(tables, "sessions") {
        check_cols("sessions", row, session_cols)?;
        let id = req_int("sessions", row, "id")?;
        if !session_ids.insert(id) {
            return Err(bad(format!("duplicate sessions.id {id}")));
        }
        let harness = req_str("sessions", row, "harness")?;
        harness
            .parse::<HarnessSlug>()
            .map_err(|e| bad(format!("sessions.harness: {e}")))?;
        let hsid = req_str("sessions", row, "harness_session_id")?;
        if !session_keys.insert((harness, hsid)) {
            return Err(bad(format!(
                "duplicate sessions (harness, harness_session_id): ({harness}, {hsid})"
            )));
        }
        if is_v16 {
            opt_str("sessions", row, "instance_id")?;
        }
        opt_str("sessions", row, "start_cwd")?;
        if let Some(ss) = opt_str("sessions", row, "start_source")? {
            check_enum("sessions", "start_source", ss, START_SOURCES)?;
        }
        opt_str("sessions", row, "transcript_path")?;
        opt_int("sessions", row, "harness_pid")?;
        opt_str("sessions", row, "harness_pid_started")?;
        let liveness = str_or("sessions", row, "liveness", "active")?;
        check_enum("sessions", "liveness", &liveness, LIVENESSES)?;
        opt_str("sessions", row, "liveness_checked_at")?;
        opt_str("sessions", row, "end_reason")?;
        req_str("sessions", row, "started_at")?;
        opt_str("sessions", row, "ended_at")?;
        opt_str("sessions", row, "last_event_at")?;
        opt_str("sessions", row, "last_fyi_at")?;
    }

    // session_links
    let mut session_link_pks: HashSet<(i64, i64, &str)> = HashSet::new();
    for row in rows_of(tables, "session_links") {
        check_cols(
            "session_links",
            row,
            &["src", "dst", "kind", "link_source", "rule", "created_at"],
        )?;
        let src = req_int("session_links", row, "src")?;
        let dst = req_int("session_links", row, "dst")?;
        if src == dst {
            return Err(bad(format!("session_links self-link src == dst ({src})")));
        }
        let kind = req_str("session_links", row, "kind")?;
        check_enum(
            "session_links",
            "kind",
            kind,
            &["continues", "forked_from", "spawned"],
        )?;
        let ls = req_str("session_links", row, "link_source")?;
        check_enum(
            "session_links",
            "link_source",
            ls,
            &["hook", "inferred", "human"],
        )?;
        req_str("session_links", row, "rule")?;
        req_str("session_links", row, "created_at")?;
        if !session_link_pks.insert((src, dst, kind)) {
            return Err(bad(format!(
                "duplicate session_links primary key ({src}, {dst}, {kind})"
            )));
        }
    }

    // objects
    let mut object_ids: HashSet<i64> = HashSet::new();
    let mut object_locators: HashSet<(&str, &str)> = HashSet::new();
    let object_cols: &[&str] = if is_v16 {
        &[
            "id",
            "type",
            "subtype",
            "locator_key",
            "locator_json",
            "status",
            "orphaned",
            "needs_validation",
            "status_checked_at",
            "status_reason",
            "delete_command",
            "check_command",
            "check_timeout_ms",
            "created_at",
            "updated_at",
            "close_verified",
            "close_rule",
            "close_prior_status",
            "close_bypass",
            "revision",
            "lifetime",
            "validation_reason",
            "creation_sha",
            "repo_common_dir",
            "creation_proving",
            "intent",
            "observed_state",
            "observed_confidence",
            "observed_fingerprint",
            "observed_reason",
            "observed_at",
            "ledger_state",
        ]
    } else {
        &[
            "id",
            "type",
            "subtype",
            "locator_key",
            "locator_json",
            "status",
            "orphaned",
            "needs_validation",
            "status_checked_at",
            "status_reason",
            "delete_command",
            "check_command",
            "check_timeout_ms",
            "created_at",
            "updated_at",
            "close_verified",
            "close_rule",
            "close_prior_status",
            "close_bypass",
            "revision",
            "lifetime",
            "validation_reason",
            "creation_sha",
            "repo_common_dir",
            "creation_proving",
        ]
    };
    for row in rows_of(tables, "objects") {
        check_cols("objects", row, object_cols)?;
        let id = req_int("objects", row, "id")?;
        if !object_ids.insert(id) {
            return Err(bad(format!("duplicate objects.id {id}")));
        }
        let ty = req_str("objects", row, "type")?;
        opt_str("objects", row, "subtype")?;
        let key = req_str("objects", row, "locator_key")?;
        req_str("objects", row, "locator_json")?;
        let status = req_str("objects", row, "status")?;
        check_enum("objects", "status", status, allowed_object_statuses)?;
        let parsed_status: Status = status
            .parse()
            .map_err(|e: String| bad(format!("objects.status: {e}")))?;
        if !is_v16 {
            if !object_locators.insert((ty, key)) {
                return Err(bad(format!(
                    "duplicate objects (type, locator_key): ({ty}, {key})"
                )));
            }
        } else if parsed_status.is_live_locator() && !object_locators.insert((ty, key)) {
            return Err(bad(format!(
                "duplicate live objects (type, locator_key): ({ty}, {key})"
            )));
        }
        bool_or_zero("objects", row, "orphaned")?;
        bool_or_zero("objects", row, "needs_validation")?;
        req_str("objects", row, "status_checked_at")?;
        req_str("objects", row, "status_reason")?;
        req_str("objects", row, "created_at")?;
        req_str("objects", row, "updated_at")?;
        if let Some(cv) = opt_str("objects", row, "close_verified")? {
            check_enum("objects", "close_verified", cv, &["verified", "unverified"])?;
        }
        opt_str("objects", row, "close_rule")?;
        if let Some(cps) = opt_str("objects", row, "close_prior_status")? {
            check_enum("objects", "close_prior_status", cps, LEGACY_STATUSES)?;
        }
        bool_or_zero("objects", row, "close_bypass")?;
        if int_or("objects", row, "revision", 0)? < 0 {
            return Err(bad("objects.revision must be >= 0".to_owned()));
        }
        if int_or("objects", row, "lifetime", 0)? < 0 {
            return Err(bad("objects.lifetime must be >= 0".to_owned()));
        }
        if let Some(vr) = opt_str("objects", row, "validation_reason")? {
            check_enum(
                "objects",
                "validation_reason",
                vr,
                &[
                    "hook-capture",
                    "unattributed",
                    "imported",
                    "recovered",
                    "revived",
                ],
            )?;
        }
        opt_str("objects", row, "creation_sha")?;
        opt_str("objects", row, "repo_common_dir")?;
        bool_or_zero("objects", row, "creation_proving")?;
        if is_v16 {
            let intent = str_or("objects", row, "intent", "ephemeral")?;
            check_enum("objects", "intent", &intent, &["ephemeral", "pinned"])?;
            let obs_state = str_or("objects", row, "observed_state", "unknown")?;
            check_enum(
                "objects",
                "observed_state",
                &obs_state,
                &["exists", "absent", "unknown"],
            )?;
            let obs_conf = opt_str("objects", row, "observed_confidence")?;
            if let Some(c) = obs_conf {
                check_enum(
                    "objects",
                    "observed_confidence",
                    c,
                    &["verified", "unverified"],
                )?;
            }
            let obs_fp = opt_str("objects", row, "observed_fingerprint")?;
            let obs_reason = opt_str("objects", row, "observed_reason")?;
            let obs_at = opt_str("objects", row, "observed_at")?;
            let ledger = str_or("objects", row, "ledger_state", "none")?;
            check_enum(
                "objects",
                "ledger_state",
                &ledger,
                &[
                    "none",
                    "claiming",
                    "restoring",
                    "quarantined",
                    "disposed",
                    "abandoned",
                ],
            )?;
            let planes = ObjectPlanes {
                intent: intent
                    .parse()
                    .map_err(|e: String| bad(format!("objects.intent: {e}")))?,
                observed_state: obs_state
                    .parse()
                    .map_err(|e: String| bad(format!("objects.observed_state: {e}")))?,
                observed_confidence: obs_conf
                    .map(|c| {
                        c.parse()
                            .map_err(|e: String| bad(format!("objects.observed_confidence: {e}")))
                    })
                    .transpose()?,
                observed_fingerprint: obs_fp.map(str::to_owned),
                observed_reason: obs_reason.map(str::to_owned),
                observed_at: obs_at.map(str::to_owned),
                ledger_state: ledger
                    .parse()
                    .map_err(|e: String| bad(format!("objects.ledger_state: {e}")))?,
            };
            planes
                .validate()
                .map_err(|e| bad(format!("objects {id}: {e}")))?;
        }
    }

    // registrations
    let mut reg_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "registrations") {
        check_cols(
            "registrations",
            row,
            &[
                "id",
                "object_id",
                "session_id",
                "source",
                "origin",
                "created_at",
                "seen_count",
                "last_seen_at",
                "lifetime",
            ],
        )?;
        let id = req_int("registrations", row, "id")?;
        if !reg_ids.insert(id) {
            return Err(bad(format!("duplicate registrations.id {id}")));
        }
        req_int("registrations", row, "object_id")?;
        opt_int("registrations", row, "session_id")?;
        let source = req_str("registrations", row, "source")?;
        check_enum("registrations", "source", source, SOURCES)?;
        req_str("registrations", row, "origin")?;
        req_str("registrations", row, "created_at")?;
        if int_or("registrations", row, "seen_count", 1)? < 1 {
            return Err(bad("registrations.seen_count must be >= 1".to_owned()));
        }
        opt_str("registrations", row, "last_seen_at")?;
        if int_or("registrations", row, "lifetime", 0)? < 0 {
            return Err(bad("registrations.lifetime must be >= 0".to_owned()));
        }
    }

    // notes
    let mut note_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "notes") {
        check_cols(
            "notes",
            row,
            &["id", "object_id", "session_id", "body", "created_at"],
        )?;
        if let Some(id) = opt_int("notes", row, "id")?
            && !note_ids.insert(id)
        {
            return Err(bad(format!("duplicate notes.id {id}")));
        }
        req_int("notes", row, "object_id")?;
        opt_int("notes", row, "session_id")?;
        req_str("notes", row, "body")?;
        req_str("notes", row, "created_at")?;
    }

    // object_links
    let mut link_pks: HashSet<(i64, i64, &str)> = HashSet::new();
    for row in rows_of(tables, "object_links") {
        check_cols("object_links", row, &["src", "dst", "kind", "created_at"])?;
        let src = req_int("object_links", row, "src")?;
        let dst = req_int("object_links", row, "dst")?;
        if src == dst {
            return Err(bad(format!("object_links self-link src == dst ({src})")));
        }
        let kind = req_str("object_links", row, "kind")?;
        check_enum("object_links", "kind", kind, &["depends_on"])?;
        req_str("object_links", row, "created_at")?;
        if !link_pks.insert((src, dst, kind)) {
            return Err(bad(format!(
                "duplicate object_links primary key ({src}, {dst}, {kind})"
            )));
        }
    }

    // blockers
    let mut blocker_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "blockers") {
        check_cols(
            "blockers",
            row,
            &[
                "id",
                "object_id",
                "kind",
                "condition",
                "reference",
                "text",
                "state",
                "last_result",
                "last_evaluated_at",
                "created_by_session",
                "resolved_by_session",
                "resolved_note",
                "created_at",
                "resolved_at",
            ],
        )?;
        let id = req_int("blockers", row, "id")?;
        if !blocker_ids.insert(id) {
            return Err(bad(format!("duplicate blockers.id {id}")));
        }
        let obj_id = req_int("blockers", row, "object_id")?;
        if !object_ids.contains(&obj_id) {
            return Err(bad(format!("blockers {id}: unknown object_id {obj_id}")));
        }
        let kind = req_str("blockers", row, "kind")?;
        check_enum("blockers", "kind", kind, &["checked", "agent"])?;
        let cond = opt_str("blockers", row, "condition")?;
        let reference = opt_str("blockers", row, "reference")?;
        if kind == "checked" && (cond.is_none() || reference.is_none()) {
            return Err(bad(format!(
                "blockers {id}: checked blocker requires condition and reference"
            )));
        }
        opt_str("blockers", row, "text")?;
        let state = str_or("blockers", row, "state", "open")?;
        check_enum(
            "blockers",
            "state",
            &state,
            &["open", "satisfied", "resolved"],
        )?;
        if let Some(lr) = opt_str("blockers", row, "last_result")? {
            check_enum("blockers", "last_result", lr, &["true", "false", "unknown"])?;
        }
        opt_str("blockers", row, "last_evaluated_at")?;
        if let Some(sid) = opt_int("blockers", row, "created_by_session")?
            && !session_ids.contains(&sid)
        {
            return Err(bad(format!(
                "blockers {id}: unknown created_by_session {sid}"
            )));
        }
        if let Some(sid) = opt_int("blockers", row, "resolved_by_session")?
            && !session_ids.contains(&sid)
        {
            return Err(bad(format!(
                "blockers {id}: unknown resolved_by_session {sid}"
            )));
        }
        opt_str("blockers", row, "resolved_note")?;
        req_str("blockers", row, "created_at")?;
        opt_str("blockers", row, "resolved_at")?;
    }

    // quarantine_items
    let mut q_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "quarantine_items") {
        check_cols(
            "quarantine_items",
            row,
            &[
                "id",
                "object_id",
                "original_path",
                "quarantine_path",
                "method",
                "state",
                "created_at",
                "moved_at",
                "closed_at",
                "attempt_token",
                "area_id",
                "capture_started_at",
                "verified_at",
                "destroy_started_at",
                "restore_started_at",
                "size_bytes",
            ],
        )?;
        let id = req_int("quarantine_items", row, "id")?;
        if !q_ids.insert(id) {
            return Err(bad(format!("duplicate quarantine_items.id {id}")));
        }
        req_int("quarantine_items", row, "object_id")?;
        req_str("quarantine_items", row, "original_path")?;
        req_str("quarantine_items", row, "quarantine_path")?;
        let method = req_str("quarantine_items", row, "method")?;
        check_enum(
            "quarantine_items",
            "method",
            method,
            &["rename", "copy-verify-delete"],
        )?;
        let state = req_str("quarantine_items", row, "state")?;
        check_enum(
            "quarantine_items",
            "state",
            state,
            &["pending", "held", "abandoned", "restored", "purged"],
        )?;
        req_str("quarantine_items", row, "created_at")?;
        opt_str("quarantine_items", row, "moved_at")?;
        opt_str("quarantine_items", row, "closed_at")?;
        opt_str("quarantine_items", row, "attempt_token")?;
        opt_str("quarantine_items", row, "area_id")?;
        opt_str("quarantine_items", row, "capture_started_at")?;
        opt_str("quarantine_items", row, "verified_at")?;
        opt_str("quarantine_items", row, "destroy_started_at")?;
        opt_str("quarantine_items", row, "restore_started_at")?;
        opt_int("quarantine_items", row, "size_bytes")?;
    }

    // backup_refs
    let mut b_ids: HashSet<i64> = HashSet::new();
    let backup_ref_cols: &[&str] = if is_v16 {
        &[
            "id",
            "object_id",
            "quarantine_item_id",
            "repo_common_dir",
            "ref_name",
            "sha",
            "created_at",
            "state",
            "closed_at",
            "restore_started_at",
        ]
    } else {
        &[
            "id",
            "object_id",
            "quarantine_item_id",
            "repo_common_dir",
            "ref_name",
            "sha",
            "created_at",
            "state",
            "closed_at",
        ]
    };
    for row in rows_of(tables, "backup_refs") {
        check_cols("backup_refs", row, backup_ref_cols)?;
        let id = req_int("backup_refs", row, "id")?;
        if !b_ids.insert(id) {
            return Err(bad(format!("duplicate backup_refs.id {id}")));
        }
        req_int("backup_refs", row, "object_id")?;
        opt_int("backup_refs", row, "quarantine_item_id")?;
        req_str("backup_refs", row, "repo_common_dir")?;
        req_str("backup_refs", row, "ref_name")?;
        req_str("backup_refs", row, "sha")?;
        req_str("backup_refs", row, "created_at")?;
        let state = str_or("backup_refs", row, "state", "held")?;
        check_enum(
            "backup_refs",
            "state",
            &state,
            &["held", "restored", "purged"],
        )?;
        opt_str("backup_refs", row, "closed_at")?;
        if is_v16 {
            opt_str("backup_refs", row, "restore_started_at")?;
        }
    }

    // clean_claims
    let mut claim_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "clean_claims") {
        check_cols(
            "clean_claims",
            row,
            &[
                "object_id",
                "leader_id",
                "prior_status",
                "prior_reason",
                "session_id",
                "mode",
                "backup_ref",
                "effect_started_at",
                "created_at",
            ],
        )?;
        let oid = req_int("clean_claims", row, "object_id")?;
        if !claim_ids.insert(oid) {
            return Err(bad(format!("duplicate clean_claims.object_id {oid}")));
        }
        req_int("clean_claims", row, "leader_id")?;
        let ps = req_str("clean_claims", row, "prior_status")?;
        check_enum(
            "clean_claims",
            "prior_status",
            ps,
            &["active", "ready", "gone"],
        )?;
        req_str("clean_claims", row, "prior_reason")?;
        opt_int("clean_claims", row, "session_id")?;
        if let Some(mode) = opt_str("clean_claims", row, "mode")? {
            check_enum(
                "clean_claims",
                "mode",
                mode,
                &[
                    "quarantine",
                    "trash",
                    "hard",
                    "archive",
                    "backup-ref",
                    "close",
                ],
            )?;
        }
        opt_str("clean_claims", row, "backup_ref")?;
        opt_str("clean_claims", row, "effect_started_at")?;
        req_str("clean_claims", row, "created_at")?;
    }

    // hook_events
    let mut he_ids: HashSet<i64> = HashSet::new();
    let mut delivery_keys: HashSet<&str> = HashSet::new();
    for row in rows_of(tables, "hook_events") {
        check_cols(
            "hook_events",
            row,
            &[
                "id",
                "session_id",
                "harness",
                "event",
                "outcome",
                "plugin_version",
                "received_at",
                "delivery_key",
            ],
        )?;
        let id = req_int("hook_events", row, "id")?;
        if !he_ids.insert(id) {
            return Err(bad(format!("duplicate hook_events.id {id}")));
        }
        opt_int("hook_events", row, "session_id")?;
        let he_harness = req_str("hook_events", row, "harness")?;
        he_harness
            .parse::<HarnessSlug>()
            .map_err(|e| bad(format!("hook_events.harness: {e}")))?;
        req_str("hook_events", row, "event")?;
        let outcome = req_str("hook_events", row, "outcome")?;
        check_enum(
            "hook_events",
            "outcome",
            outcome,
            &["ok", "ignored", "error"],
        )?;
        opt_str("hook_events", row, "plugin_version")?;
        req_str("hook_events", row, "received_at")?;
        if let Some(dk) = opt_str("hook_events", row, "delivery_key")? {
            if outcome != "ok" {
                return Err(bad(
                    "hook_events.delivery_key requires outcome = 'ok'".to_owned()
                ));
            }
            if !delivery_keys.insert(dk) {
                return Err(bad("duplicate hook_events.delivery_key".to_owned()));
            }
        }
    }

    // action_log
    let mut act_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "action_log") {
        check_cols(
            "action_log",
            row,
            &[
                "id",
                "ts",
                "action",
                "object_id",
                "session_id",
                "harness",
                "trust",
                "hostname",
                "machine_id",
                "os_user",
                "brot_version",
                "detail",
            ],
        )?;
        let id = req_int("action_log", row, "id")?;
        if !act_ids.insert(id) {
            return Err(bad(format!("duplicate action_log.id {id}")));
        }
        req_str("action_log", row, "ts")?;
        let action = req_str("action_log", row, "action")?;
        check_enum("action_log", "action", action, ACTIONS)?;
        opt_int("action_log", row, "object_id")?;
        opt_int("action_log", row, "session_id")?;
        if let Some(h) = opt_str("action_log", row, "harness")? {
            h.parse::<HarnessSlug>()
                .map_err(|e| bad(format!("action_log.harness: {e}")))?;
        }
        req_str("action_log", row, "trust")?;
        req_str("action_log", row, "hostname")?;
        req_str("action_log", row, "machine_id")?;
        req_str("action_log", row, "os_user")?;
        req_str("action_log", row, "brot_version")?;
        str_or("action_log", row, "detail", "{}")?;
    }

    Ok(())
}

fn raise_table_floor(tables: &mut Tables, table: &str, floor: i64) {
    let meta = tables.entry("meta".to_owned()).or_default();
    let key_name = format!("{ID_FLOOR_PREFIX}{table}");
    if let Some(existing) = meta
        .iter_mut()
        .find(|r| text(r, "key") == Some(key_name.as_str()))
    {
        let cur = text(existing, "value")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        existing.insert(
            "value".to_owned(),
            Value::String(cur.max(floor).to_string()),
        );
    } else {
        let mut floor_row = Row::new();
        floor_row.insert("key".to_owned(), Value::String(key_name));
        floor_row.insert("value".to_owned(), Value::String(floor.to_string()));
        meta.push(floor_row);
    }
}

/// Apply the v14 PR locator canonicalization and safe duplicate merge in place
/// on an exported [`Tables`] map (used by `db import` before `import_tables`).
/// Validates full schema row integrity before mutating. Idempotent:
/// already-canonical tables with explicit `lifetime` are returned unchanged.
///
/// # Errors
/// `BROT201` for malformed rows, wrong JSON types, duplicate primary keys,
/// self-links, or invalid `hook_events.delivery_key`; `BROT101` on `revision`
/// overflow.
#[expect(clippy::too_many_lines, reason = "full v14 rekey and merge parity")]
pub fn rekey_v14_tables(tables: &mut Tables) -> Result<RekeyV14Report, BrotError> {
    validate_import_tables(tables, 13)?;

    // Backfill legacy (pre-v14) object rows lacking `lifetime` to 1, matching
    // migration 14 SQL (`UPDATE objects SET lifetime = 1;`) so pre-upgrade
    // revived objects never coalesce into pre-clean historical registrations (MA05).
    if let Some(objects) = tables.get_mut("objects") {
        for row in objects {
            if !row.contains_key("lifetime") {
                row.insert("lifetime".to_owned(), Value::from(1_i64));
            }
        }
    }

    let mut report = RekeyV14Report::default();

    // Collect object IDs unsafe to merge automatically.
    let mut protected: HashSet<i64> = HashSet::new();
    for c in rows_of(tables, "clean_claims") {
        if let Some(id) = int(c, "object_id") {
            protected.insert(id);
        }
        if let Some(id) = int(c, "leader_id") {
            protected.insert(id);
        }
    }
    for q in rows_of(tables, "quarantine_items") {
        if let Some(id) = int(q, "object_id") {
            protected.insert(id);
        }
    }
    for b in rows_of(tables, "backup_refs") {
        if let Some(id) = int(b, "object_id") {
            protected.insert(id);
        }
    }
    for o in rows_of(tables, "objects") {
        if matches!(text(o, "status"), Some("cleaning" | "quarantined"))
            && let Some(id) = int(o, "id")
        {
            protected.insert(id);
        }
    }

    // Group `pr` objects by their canonical v14 key.
    let mut groups: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
    for (idx, row) in rows_of(tables, "objects").iter().enumerate() {
        if text(row, "type") != Some("pr") {
            continue;
        }
        let (Some(_id), Some(key), Some(json)) = (
            int(row, "id"),
            text(row, "locator_key"),
            text(row, "locator_json"),
        ) else {
            continue;
        };
        let Some(canon_url) = pr_url_from_row_v14(key, json) else {
            continue;
        };
        let (canon_key, _) = pr_locator_pair_v14(&canon_url);
        groups
            .entry(canon_key)
            .or_insert_with(|| (canon_url, Vec::new()))
            .1
            .push(idx);
    }

    let has_collisions = groups.values().any(|(_, idxs)| idxs.len() > 1);
    let mut validated_objects: HashSet<i64> = HashSet::new();
    let mut latest_clean_hooks: HashMap<i64, i64> = HashMap::new();
    if has_collisions {
        for r in rows_of(tables, "registrations") {
            if matches!(
                text(r, "source"),
                Some("human" | "agent" | "agent-requested")
            ) && let Some(oid) = int(r, "object_id")
            {
                validated_objects.insert(oid);
            }
        }
        for a in rows_of(tables, "action_log") {
            if text(a, "action") == Some("validate")
                && let Some(oid) = int(a, "object_id")
            {
                validated_objects.insert(oid);
            }
            if text(a, "action") == Some("clean-hook")
                && let (Some(oid), Some(aid)) = (int(a, "object_id"), int(a, "id"))
            {
                latest_clean_hooks
                    .entry(oid)
                    .and_modify(|cur| *cur = (*cur).max(aid))
                    .or_insert(aid);
            }
        }
    }

    let mut simple_rewrites: Vec<(usize, String, String)> = Vec::new();
    let mut loser_to_winner: HashMap<i64, i64> = HashMap::new();
    let mut winner_merges: BTreeMap<i64, (String, String, Vec<PrMergeMember>)> = BTreeMap::new();

    if let Some(objects) = tables.get("objects") {
        for (canon_key, (canon_url, mut indices)) in groups {
            let (_, canon_json) = pr_locator_pair_v14(&canon_url);
            if indices.len() == 1 {
                let idx = indices[0];
                let row = &objects[idx];
                if text(row, "locator_key") != Some(canon_key.as_str())
                    || text(row, "locator_json") != Some(canon_json.as_str())
                {
                    simple_rewrites.push((idx, canon_key, canon_json));
                    report.rekeyed += 1;
                }
                continue;
            }
            indices.sort_by_key(|&i| int(&objects[i], "id").unwrap_or(i64::MAX));
            let ids: Vec<i64> = indices
                .iter()
                .filter_map(|&i| int(&objects[i], "id"))
                .collect();
            if ids.len() != indices.len() || ids.iter().any(|id| protected.contains(id)) {
                report.skipped_collisions += 1;
                continue;
            }
            let members: Option<Vec<PrMergeMember>> = indices
                .iter()
                .map(|&i| member_from_row(&objects[i], &validated_objects, &latest_clean_hooks))
                .collect();
            let Some(members) = members else {
                report.skipped_collisions += 1;
                continue;
            };
            let winner_id = ids[0];
            for &loser_id in &ids[1..] {
                loser_to_winner.insert(loser_id, winner_id);
                report.merged += 1;
            }
            winner_merges.insert(winner_id, (canon_key, canon_json, members));
        }
    }

    if let Some(objects) = tables.get_mut("objects") {
        for (idx, canon_key, canon_json) in simple_rewrites {
            objects[idx].insert("locator_key".to_owned(), Value::String(canon_key));
            objects[idx].insert("locator_json".to_owned(), Value::String(canon_json));
        }
    }

    if !loser_to_winner.is_empty() {
        let remap = |id: i64| *loser_to_winner.get(&id).unwrap_or(&id);
        let max_loser = loser_to_winner.keys().copied().max().unwrap_or(0);
        let mut max_deleted_blocker_id: Option<i64> = None;

        for table in ["registrations", "notes", "action_log"] {
            if let Some(rows) = tables.get_mut(table) {
                for row in rows {
                    if let Some(oid) = int(row, "object_id") {
                        let mapped = remap(oid);
                        if mapped != oid {
                            row.insert("object_id".to_owned(), Value::from(mapped));
                        }
                    }
                }
            }
        }

        if let Some(blockers) = tables.get_mut("blockers") {
            for row in blockers.iter_mut() {
                if let Some(oid) = int(row, "object_id") {
                    let mapped = remap(oid);
                    if mapped != oid {
                        row.insert("object_id".to_owned(), Value::from(mapped));
                    }
                }
                if text(row, "condition") == Some("object-cleaned")
                    && let Some(ref_str) = text(row, "reference")
                    && let Ok(ref_id) = ref_str.parse::<ObjectId>()
                    && let Some(&winner) = loser_to_winner.get(&ref_id.0)
                {
                    row.insert(
                        "reference".to_owned(),
                        Value::String(ObjectId(winner).to_string()),
                    );
                }
            }
            blockers.retain(|row| {
                if text(row, "condition") != Some("object-cleaned") {
                    return true;
                }
                let Some(oid) = int(row, "object_id") else {
                    return true;
                };
                let is_self = text(row, "reference")
                    .and_then(|r| r.parse::<ObjectId>().ok())
                    .is_some_and(|target| target.0 == oid);
                if is_self {
                    if let Some(bid) = int(row, "id") {
                        max_deleted_blocker_id =
                            Some(max_deleted_blocker_id.map_or(bid, |cur| cur.max(bid)));
                    }
                    return false;
                }
                true
            });
        }

        // Order-preserving remapping & deduplication matching `rekey_v14_sqlite`
        // (MI02): keeps earliest occurrence slot and minimum `created_at`.
        if let Some(links) = tables.get_mut("object_links") {
            let mut out: Vec<Row> = Vec::with_capacity(links.len());
            let mut pos_by_key: HashMap<(i64, i64, String), usize> = HashMap::new();
            for mut row in std::mem::take(links) {
                let (Some(src), Some(dst)) = (int(&row, "src"), int(&row, "dst")) else {
                    continue;
                };
                let new_src = remap(src);
                let new_dst = remap(dst);
                if new_src == new_dst {
                    continue;
                }
                row.insert("src".to_owned(), Value::from(new_src));
                row.insert("dst".to_owned(), Value::from(new_dst));
                let kind = text(&row, "kind").unwrap_or("depends_on").to_owned();
                let key = (new_src, new_dst, kind);
                if let Some(&idx) = pos_by_key.get(&key) {
                    let cur_ts = text(&out[idx], "created_at").unwrap_or("");
                    let new_ts = text(&row, "created_at").unwrap_or("");
                    if new_ts < cur_ts {
                        out[idx].insert("created_at".to_owned(), Value::String(new_ts.to_owned()));
                    }
                } else {
                    pos_by_key.insert(key, out.len());
                    out.push(row);
                }
            }
            *links = out;
        }

        // Compute which winners still have open blockers after repointing &
        // self-drop; treat omitted `blockers.state` as `"open"` (schema DEFAULT, MI01).
        let winners_with_open_blockers: HashSet<i64> = rows_of(tables, "blockers")
            .iter()
            .filter(|b| text(b, "state").unwrap_or("open") == "open")
            .filter_map(|b| int(b, "object_id"))
            .collect();

        // Pre-compute merged states so we fail before partial updates on overflow.
        let mut computed_merges: BTreeMap<i64, (String, String, MergedPrState)> = BTreeMap::new();
        let mut unsatisfied_winners: HashSet<i64> = HashSet::new();
        for (winner_id, (canon_key, canon_json, members)) in winner_merges {
            let merged =
                merge_pr_members_v14(&members, winners_with_open_blockers.contains(&winner_id))?;
            if !winner_satisfies_object_cleaned(&merged) {
                unsatisfied_winners.insert(winner_id);
            }
            computed_merges.insert(winner_id, (canon_key, canon_json, merged));
        }

        if let Some(objects) = tables.get_mut("objects") {
            objects
                .retain(|row| int(row, "id").is_none_or(|id| !loser_to_winner.contains_key(&id)));
            for row in objects.iter_mut() {
                let Some(id) = int(row, "id") else {
                    continue;
                };
                let Some((canon_key, canon_json, merged)) = computed_merges.get(&id) else {
                    continue;
                };
                row.insert("locator_key".to_owned(), Value::String(canon_key.clone()));
                row.insert("locator_json".to_owned(), Value::String(canon_json.clone()));
                row.insert("status".to_owned(), Value::String(merged.status.clone()));
                row.insert(
                    "orphaned".to_owned(),
                    Value::from(i64::from(merged.orphaned)),
                );
                row.insert(
                    "needs_validation".to_owned(),
                    Value::from(i64::from(merged.needs_validation)),
                );
                if !merged.needs_validation && row.contains_key("validation_reason") {
                    row.insert("validation_reason".to_owned(), Value::Null);
                }
                row.insert(
                    "status_checked_at".to_owned(),
                    Value::String(merged.status_checked_at.clone()),
                );
                row.insert(
                    "status_reason".to_owned(),
                    Value::String(merged.status_reason.clone()),
                );
                row.insert(
                    "created_at".to_owned(),
                    Value::String(merged.created_at.clone()),
                );
                row.insert(
                    "updated_at".to_owned(),
                    Value::String(merged.updated_at.clone()),
                );
                row.insert(
                    "close_verified".to_owned(),
                    merged
                        .close_verified
                        .clone()
                        .map_or(Value::Null, Value::String),
                );
                row.insert(
                    "close_rule".to_owned(),
                    merged.close_rule.clone().map_or(Value::Null, Value::String),
                );
                row.insert(
                    "close_prior_status".to_owned(),
                    merged
                        .close_prior_status
                        .clone()
                        .map_or(Value::Null, Value::String),
                );
                row.insert(
                    "close_bypass".to_owned(),
                    Value::from(i64::from(merged.close_bypass)),
                );
                row.insert("revision".to_owned(), Value::from(merged.revision));
                row.insert("lifetime".to_owned(), Value::from(merged.lifetime));
            }
        }

        // Reopen any previously `satisfied` `object-cleaned` blocker targeting
        // a merged winner whose final state no longer cleanly satisfies it, and
        // flip `active`/`ready` dependents back to `blocked` (F03).
        // Conservative vs runtime `evaluate`: if a merged winner is `cleaned`
        // with `close_verified = 'unverified'`, reopening ensures dependents are
        // not cleaned until background verification confirms the close (n5).
        if !unsatisfied_winners.is_empty() {
            let mut reopened_owners: HashSet<i64> = HashSet::new();
            if let Some(blockers) = tables.get_mut("blockers") {
                for row in blockers.iter_mut() {
                    if text(row, "condition") == Some("object-cleaned")
                        && text(row, "state") == Some("satisfied")
                        && text(row, "reference")
                            .and_then(|r| r.parse::<ObjectId>().ok())
                            .is_some_and(|target| unsatisfied_winners.contains(&target.0))
                    {
                        row.insert("state".to_owned(), Value::String("open".to_owned()));
                        row.insert("last_result".to_owned(), Value::Null);
                        row.insert("last_evaluated_at".to_owned(), Value::Null);
                        if let Some(oid) = int(row, "object_id") {
                            reopened_owners.insert(oid);
                        }
                    }
                }
            }
            if !reopened_owners.is_empty()
                && let Some(objects) = tables.get_mut("objects")
            {
                for row in objects.iter_mut() {
                    if let Some(id) = int(row, "id")
                        && reopened_owners.contains(&id)
                        && matches!(text(row, "status"), Some("active" | "ready"))
                    {
                        let next_rev = int(row, "revision")
                            .unwrap_or(0)
                            .checked_add(1)
                            .ok_or_else(|| BrotError::new(ErrorCode::Io, "revision overflow"))?;
                        row.insert("status".to_owned(), Value::String("blocked".to_owned()));
                        row.insert(
                            "status_reason".to_owned(),
                            Value::String("open blocker".to_owned()),
                        );
                        row.insert("revision".to_owned(), Value::from(next_rev));
                    }
                }
            }
        }

        // Retire deleted loser object IDs and deleted self-blocker IDs (F02).
        raise_table_floor(tables, "objects", max_loser);
        if let Some(max_blk) = max_deleted_blocker_id {
            raise_table_floor(tables, "blockers", max_blk);
        }
    }

    // Rewrite `pr-merged-or-closed` blocker references to canonical v14 URLs.
    if let Some(blockers) = tables.get_mut("blockers") {
        for row in blockers {
            if text(row, "condition") == Some("pr-merged-or-closed")
                && let Some(ref_str) = text(row, "reference")
                && let Some(canon) = canonical_pr_url_v14(ref_str)
                && canon != ref_str
            {
                row.insert("reference".to_owned(), Value::String(canon));
                report.blockers_updated += 1;
            }
        }
    }

    Ok(report)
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

    #[test]
    fn plan_never_prunes_an_object_with_a_held_backup_ref() {
        for (state, kept) in [("held", true), ("restored", false), ("purged", false)] {
            let t = plan_tables(&[(
                "backup_refs",
                serde_json::json!([{ "id": 1, "object_id": 1, "state": state }]),
            )]);
            let p = prune_plan(&t, "2026-11-01T00:00:00.000Z");
            if kept {
                assert_eq!(ids(&p.prune), [2], "{state}");
                assert_eq!(p.kept, [(crate::model::ObjectId(1), KeepReason::BackupRef)]);
            } else {
                assert_eq!(ids(&p.prune), [1, 2], "{state}");
            }
        }
    }

    #[test]
    fn plan_never_prunes_an_object_with_a_claim_row_or_leading_a_claim_group() {
        for (col, kept) in [("object_id", 1), ("leader_id", 2)] {
            let row = if col == "object_id" {
                serde_json::json!([{ "object_id": 1, "leader_id": 3 }])
            } else {
                serde_json::json!([{ "object_id": 3, "leader_id": 2 }])
            };
            let t = plan_tables(&[("clean_claims", row)]);
            let p = prune_plan(&t, "2026-11-01T00:00:00.000Z");
            assert_eq!(
                p.kept,
                [(crate::model::ObjectId(kept), KeepReason::Claimed)],
                "{col}"
            );
            assert!(!ids(&p.prune).contains(&kept), "{col}");
        }
    }

    fn chain(n: i64) -> Tables {
        // n cleaned objects, each with a note and an action; object k
        // depends on k - 1, and every 10th has an open object-cleaned
        // blocker naming the next one.
        let mut objects = Vec::new();
        let mut actions = Vec::new();
        let mut notes = Vec::new();
        let mut links = Vec::new();
        let mut blockers = Vec::new();
        for k in 1..=n {
            objects.push(obj(k, "cleaned"));
            actions.push(act(k, "2026-10-01T00:00:00.000Z"));
            notes.push(serde_json::json!({ "id": k, "object_id": k, "body": "n" }));
            if k > 1 {
                links.push(serde_json::json!({ "src": k, "dst": k - 1, "kind": "depends_on" }));
            }
            if k % 10 == 0 && k < n {
                blockers.push(serde_json::json!({
                    "id": k, "object_id": k, "condition": "object-cleaned",
                    "reference": format!("obj_{}", k + 1), "state": "open"
                }));
            }
        }
        let mut t = Tables::new();
        for (name, v) in [
            ("objects", objects),
            ("action_log", actions),
            ("notes", notes),
            ("object_links", links),
            ("blockers", blockers),
        ] {
            t.insert(name.to_owned(), rows(Value::Array(v)));
        }
        t
    }

    #[test]
    fn plan_and_delete_plan_do_linear_work() {
        let cost = |n: i64| {
            let t = chain(n);
            let mut visits = 0;
            let plan = prune_plan_counted(&t, "2026-11-01T00:00:00.000Z", &mut visits);
            assert_eq!(plan.prune.len() as i64, n, "the whole chain goes together");
            let planned = plan.prune.clone();
            let again = delete_plan(&t, &t, &planned, "2026-11-01T00:00:00.000Z", &mut visits);
            assert_eq!(again.prune, planned);
            visits
        };
        let (small, large) = (cost(400), cost(1600));
        // Four times the rows may cost at most about four times the work.
        assert!(
            large <= small * 5,
            "work grows faster than linearly: {small} visits for 400 objects, {large} for 1600"
        );
    }

    #[test]
    fn an_object_spared_at_delete_time_keeps_what_it_depends_on() {
        // A and B are cleaned; B depends on A; B gains a note after the export.
        let exported = plan_tables(&[(
            "object_links",
            serde_json::json!([{ "src": 2, "dst": 1, "kind": "depends_on" }]),
        )]);
        let mut current = exported.clone();
        current.insert(
            "notes".to_owned(),
            rows(serde_json::json!([{ "id": 1, "object_id": 2, "body": "late" }])),
        );
        let planned = prune_plan(&exported, "2026-11-01T00:00:00.000Z").prune;
        assert_eq!(ids(&planned), [1, 2]);
        let mut visits = 0;
        let p = delete_plan(
            &exported,
            &current,
            &planned,
            "2026-11-01T00:00:00.000Z",
            &mut visits,
        );
        assert!(p.prune.is_empty(), "A must survive while B does: {p:?}");
        assert_eq!(
            p.kept,
            [
                (crate::model::ObjectId(1), KeepReason::DependedOn),
                (crate::model::ObjectId(2), KeepReason::ChangedDuringPrune)
            ]
        );
    }

    #[test]
    fn an_object_that_stops_qualifying_is_reported_as_kept() {
        let exported = plan_tables(&[]);
        let mut current = exported.clone();
        // Object 2 is registered again: active, with a new action.
        current.get_mut("objects").unwrap()[1].insert("status".to_owned(), "active".into());
        let planned = prune_plan(&exported, "2026-11-01T00:00:00.000Z").prune;
        let mut visits = 0;
        let p = delete_plan(
            &exported,
            &current,
            &planned,
            "2026-11-01T00:00:00.000Z",
            &mut visits,
        );
        assert_eq!(ids(&p.prune), [1]);
        assert_eq!(
            p.kept,
            [(crate::model::ObjectId(2), KeepReason::ChangedDuringPrune)]
        );
    }

    fn member(id: i64, status: &str) -> PrMergeMember {
        PrMergeMember {
            id,
            status: status.to_owned(),
            orphaned: false,
            needs_validation: true,
            status_checked_at: "2026-11-01T00:00:00.000Z".to_owned(),
            status_reason: format!("reason-{id}"),
            created_at: "2026-11-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-11-01T00:00:00.000Z".to_owned(),
            close_verified: None,
            close_rule: None,
            close_prior_status: None,
            close_bypass: false,
            revision: 0,
            lifetime: 1,
            has_validation_evidence: false,
            latest_clean_hook_id: None,
        }
    }

    #[test]
    fn merge_pr_members_v14_strict_b02_validation_and_live_lifetime() {
        // B02: Terminal alias with affirmative human validation evidence MUST NOT
        // clear `needs_validation` on a live hook-only alias, in either ID order.
        let live_hook = member(1, "active");
        let mut term_human = member(2, "cleaned");
        term_human.needs_validation = false;
        term_human.has_validation_evidence = true;
        term_human.lifetime = 5;

        for pair in [
            vec![live_hook.clone(), term_human.clone()],
            vec![term_human.clone(), live_hook.clone()],
        ] {
            let merged = merge_pr_members_v14(&pair, false).unwrap();
            assert_eq!(merged.status, "active");
            assert!(
                merged.needs_validation,
                "terminal validation evidence must not clear live needs_validation"
            );
            // n3: live winner takes max lifetime of live/keep members only (1, not 5).
            assert_eq!(merged.lifetime, 1);
            assert_eq!(merged.revision, 1);
        }

        // B02: Live member with `needs_validation = false` but NO affirmative
        // validation evidence also stays `needs_validation = true`.
        let mut live_no_evidence = member(3, "active");
        live_no_evidence.needs_validation = false;
        live_no_evidence.has_validation_evidence = false;
        let merged_no_ev =
            merge_pr_members_v14(&[live_no_evidence, live_hook.clone()], false).unwrap();
        assert!(merged_no_ev.needs_validation);

        // Live/keep member WITH affirmative validation evidence and
        // `needs_validation = false` DOES clear `needs_validation`.
        let mut keep_validated = member(4, "keep");
        keep_validated.needs_validation = false;
        keep_validated.has_validation_evidence = true;
        keep_validated.lifetime = 2;
        let merged_keep =
            merge_pr_members_v14(&[live_hook, keep_validated, term_human], true).unwrap();
        assert_eq!(merged_keep.status, "keep");
        assert!(!merged_keep.needs_validation);
        assert_eq!(merged_keep.lifetime, 2, "max over live/keep members only");
    }

    #[test]
    fn merge_pr_members_v14_terminal_ranking_and_unverified_clean_hook_coherence() {
        // n4: verified `cleaned` > `gone` > unverified `cleaned`.
        let mut unverified = member(1, "cleaned");
        unverified.close_verified = Some("unverified".to_owned());
        unverified.close_rule = Some("X201".to_owned());
        unverified.status_checked_at = "2026-11-05T00:00:00.000Z".to_owned();
        unverified.latest_clean_hook_id = Some(99);

        let mut gone = member(2, "gone");
        gone.status_checked_at = "2026-11-04T00:00:00.000Z".to_owned();

        let mut verified = member(3, "cleaned");
        verified.close_verified = Some("verified".to_owned());
        verified.close_rule = Some("X202".to_owned());
        verified.status_checked_at = "2026-11-01T00:00:00.000Z".to_owned();

        let m_all =
            merge_pr_members_v14(&[unverified.clone(), gone.clone(), verified], false).unwrap();
        assert_eq!(m_all.status, "cleaned");
        assert_eq!(m_all.close_verified.as_deref(), Some("verified"));
        assert!(winner_satisfies_object_cleaned(&m_all));

        let m_gone_vs_unv = merge_pr_members_v14(&[unverified.clone(), gone], false).unwrap();
        assert_eq!(m_gone_vs_unv.status, "gone");
        assert!(!winner_satisfies_object_cleaned(&m_gone_vs_unv));

        // MA01: Between two unverified closes, the member with the HIGHEST
        // `latest_clean_hook_id` wins EVEN IF the other member has a newer
        // `status_checked_at`/`updated_at`, so `reconcile::latest_clean_hook`
        // consumes the exact same close record's metadata.
        let mut unv_a = member(10, "cleaned");
        unv_a.close_verified = Some("unverified".to_owned());
        unv_a.close_rule = Some("X201".to_owned());
        unv_a.close_prior_status = Some("active".to_owned());
        unv_a.status_checked_at = "2026-11-09T00:00:00.000Z".to_owned();
        unv_a.updated_at = "2026-11-09T00:00:00.000Z".to_owned();
        unv_a.latest_clean_hook_id = Some(5);

        let mut unv_b = member(11, "cleaned");
        unv_b.close_verified = Some("unverified".to_owned());
        unv_b.close_rule = Some("X202".to_owned());
        unv_b.close_prior_status = Some("blocked".to_owned());
        unv_b.status_checked_at = "2026-11-02T00:00:00.000Z".to_owned();
        unv_b.updated_at = "2026-11-02T00:00:00.000Z".to_owned();
        unv_b.latest_clean_hook_id = Some(8);

        let m_unv = merge_pr_members_v14(&[unv_a, unv_b], false).unwrap();
        assert_eq!(m_unv.close_rule.as_deref(), Some("X202"));
        assert_eq!(m_unv.close_prior_status.as_deref(), Some("blocked"));
        assert_eq!(m_unv.status_checked_at, "2026-11-02T00:00:00.000Z");
    }

    #[test]
    fn rekey_v14_rejects_dangling_blocker_session_refs_before_self_ref_drop() {
        for field in ["created_by_session", "resolved_by_session"] {
            let mut tables: Tables = BTreeMap::new();
            let obj1: Row = serde_json::from_value(serde_json::json!({
                "id": 1, "type": "pr", "subtype": null,
                "locator_key": "pr:https://github.com/Acme/Repo/pull/7",
                "locator_json": "{\"url\":\"https://github.com/Acme/Repo/pull/7\"}",
                "status": "active", "orphaned": 0, "needs_validation": 0,
                "status_checked_at": "2026-11-01T00:00:00.000Z",
                "status_reason": "registered",
                "created_at": "2026-11-01T00:00:00.000Z",
                "updated_at": "2026-11-01T00:00:00.000Z"
            }))
            .unwrap();
            let obj2: Row = serde_json::from_value(serde_json::json!({
                "id": 2, "type": "pr", "subtype": null,
                "locator_key": "pr:https://github.com/acme/repo/pull/7",
                "locator_json": "{\"url\":\"https://github.com/acme/repo/pull/7\"}",
                "status": "active", "orphaned": 0, "needs_validation": 0,
                "status_checked_at": "2026-11-02T00:00:00.000Z",
                "status_reason": "registered",
                "created_at": "2026-11-02T00:00:00.000Z",
                "updated_at": "2026-11-02T00:00:00.000Z"
            }))
            .unwrap();
            let mut blocker: Row = serde_json::from_value(serde_json::json!({
                "id": 10, "object_id": 2, "kind": "checked",
                "condition": "object-cleaned", "reference": "obj_1",
                "state": "open", "created_at": "2026-11-02T00:00:00.000Z"
            }))
            .unwrap();
            blocker.insert(field.to_owned(), Value::from(999));
            tables.insert("objects".to_owned(), vec![obj1, obj2]);
            tables.insert("blockers".to_owned(), vec![blocker]);

            let err = rekey_v14_tables(&mut tables)
                .expect_err("must reject missing blocker session FK before self-ref drop");
            assert_eq!(err.code, ErrorCode::Usage);
            assert!(err.message.contains(field), "{}", err.message);
        }
    }
}
