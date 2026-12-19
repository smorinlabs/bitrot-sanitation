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

use crate::error::{BrotError, ErrorCode};
use crate::model::ObjectId;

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

/// The tables whose IDs carry a floor.
pub const ID_TABLES: [&str; 6] = [
    "objects",
    "blockers",
    "sessions",
    "registrations",
    "notes",
    "action_log",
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
        for b in rows_of(tables, "backup_refs") {
            *visits += 1;
            if text(b, "state") == Some("held")
                && let Some(o) = int(b, "object_id")
            {
                ix.held_backup_refs.insert(o);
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
        // the cutoff check is repeated only as a guard.
        let qualifies = ix.last.get(&id.0).is_some_and(|ts| *ts < cutoff)
            && !ix.unverified_closes.contains(&id.0);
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

/// The `meta` key recording the summary of the v13 PR locator rekey migration,
/// written only when migration 13 actually rekeyed, merged, or skipped rows.
pub const REKEY_V13_META_KEY: &str = "rekey.v13";

/// Summary of v13 PR locator rekeying and safe duplicate merging.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RekeyV13Report {
    /// Non-colliding `pr` objects rewritten to canonical v13 keys.
    pub rekeyed: usize,
    /// Duplicate `pr` loser rows merged into the lowest-ID winner.
    pub merged: usize,
    /// Colliding `pr` groups skipped because a member was claimed, quarantined,
    /// or held backup refs (reported by `brot doctor`).
    pub skipped_collisions: usize,
    /// `pr-merged-or-closed` blocker references rewritten to canonical v13 URLs.
    pub blockers_updated: usize,
}

impl RekeyV13Report {
    /// Whether no rows were rewritten, merged, or skipped.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rekeyed == 0
            && self.merged == 0
            && self.skipped_collisions == 0
            && self.blockers_updated == 0
    }
}

/// Frozen v13 PR URL canonicalizer used by schema migration 13 and `db import`.
///
/// Kept self-contained from [`crate::types::canonical_pr_url`] so later
/// canonicalizer changes never retroactively alter historical migration 13
/// behavior.
#[must_use]
pub fn canonical_pr_url_v13(input: &str) -> Option<String> {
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
    let (host_part, port): (&str, Option<u16>) = if host_lower.starts_with('[') {
        let close = host_lower.find(']')?;
        let host_part = &host_lower[..=close];
        let after = &host_lower[close + 1..];
        if after.is_empty() {
            (host_part, None)
        } else {
            let port_str = after.strip_prefix(':')?;
            if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
            (host_part, Some(p))
        }
    } else if let Some((h, port_str)) = host_lower.rsplit_once(':') {
        if h.is_empty()
            || h.contains(':')
            || port_str.is_empty()
            || !port_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
        (h, Some(p))
    } else {
        (host_lower.as_str(), None)
    };
    if host_part.is_empty() {
        return None;
    }
    let collapsed = if host_part == "www.github.com" {
        "github.com"
    } else {
        host_part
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

/// Extract the canonical v13 PR URL for a stored `pr` object row from its
/// `locator_key` (falling back to `locator_json["url"]`).
#[must_use]
pub fn pr_url_from_row_v13(locator_key: &str, locator_json: &str) -> Option<String> {
    if let Some(raw) = locator_key.strip_prefix("pr:")
        && let Some(canon) = canonical_pr_url_v13(raw)
    {
        return Some(canon);
    }
    let parsed: Value = serde_json::from_str(locator_json).ok()?;
    let url = parsed.get("url")?.as_str()?;
    canonical_pr_url_v13(url)
}

/// Canonical v13 `objects.locator_key` and `objects.locator_json` for a PR URL.
#[must_use]
pub fn pr_locator_pair_v13(canonical_url: &str) -> (String, String) {
    let key = format!("pr:{canonical_url}");
    let json = serde_json::json!({ "url": canonical_url }).to_string();
    (key, json)
}

/// One `pr` object row participating in a v13 collision merge.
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
    /// Monotonic `lifetime` generation at least as large as every merged member.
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
/// members were `ready`, else `active`) > best terminal (`gone` or verified
/// `cleaned` preferred over `unverified`, preserving the chosen terminal
/// member's status/close/checked evidence atomically).
///
/// Validation safety (`FR-OBJ-5b`): for live/keep winners, `needs_validation`
/// is cleared only when no live/keep member requires validation or affirmative
/// validation evidence (an explicit registration or `validate` action) exists
/// on an already-validated member. An auto-closed hook-only alias can never
/// strip `needs_validation` from a live hook-only alias.
///
/// # Errors
/// `BROT101` if `revision` would overflow `i64::MAX`.
pub fn merge_pr_members_v13(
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
    let lifetime = members.iter().map(|m| m.lifetime).max().unwrap_or(0);

    fn newest<'a>(iter: &[&'a PrMergeMember]) -> Option<&'a PrMergeMember> {
        iter.iter()
            .copied()
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at).then(a.id.cmp(&b.id)))
    }

    fn live_needs_validation(
        all_members: &[PrMergeMember],
        active_members: &[&PrMergeMember],
    ) -> bool {
        if active_members.iter().all(|m| !m.needs_validation) {
            return false;
        }
        !all_members
            .iter()
            .any(|m| m.has_validation_evidence && !m.needs_validation)
    }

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
            needs_validation: live_needs_validation(members, &keeps),
            status_checked_at,
            status_reason: chosen.status_reason.clone(),
            created_at,
            updated_at,
            close_verified: None,
            close_rule: None,
            close_prior_status: None,
            close_bypass: false,
            revision,
            lifetime,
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
        let needs_validation = live_needs_validation(members, &live);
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
            needs_validation,
            status_checked_at,
            status_reason,
            created_at,
            updated_at,
            close_verified: None,
            close_rule: None,
            close_prior_status: None,
            close_bypass: false,
            revision,
            lifetime,
        });
    }

    // All members are terminal (`cleaned` / `gone`): prefer verified terminal
    // evidence (`gone`, or `cleaned` without `close_verified = 'unverified'`)
    // over `unverified`, tie-breaking by `(status_checked_at, updated_at, id)`,
    // and preserve the chosen member's status, check time, validation flag,
    // and auto-close metadata atomically as one unit.
    let is_verified = |m: &PrMergeMember| {
        m.status == "gone"
            || (m.status == "cleaned" && m.close_verified.as_deref() != Some("unverified"))
    };
    let chosen = members.iter().max_by(|a, b| {
        is_verified(a)
            .cmp(&is_verified(b))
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
        lifetime,
    })
}

fn member_from_row(row: &Row, validated_objects: &HashSet<i64>) -> Option<PrMergeMember> {
    let id = int(row, "id")?;
    let status = text(row, "status")?.to_owned();
    let default_lifetime = i64::from(matches!(
        status.as_str(),
        "cleaned" | "gone" | "quarantined"
    ));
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
        lifetime: int(row, "lifetime").unwrap_or(default_lifetime),
        has_validation_evidence: validated_objects.contains(&id),
    })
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

/// Apply the v13 PR locator canonicalization and safe duplicate merge in place
/// on an exported [`Tables`] map (used by `db import` before `import_tables`).
/// Validates structural primary-key and link-column integrity before mutating.
/// Idempotent: already-canonical tables are returned unchanged.
///
/// # Errors
/// `BROT201` for malformed or duplicate primary keys / link columns; `BROT101`
/// on `revision` overflow.
#[expect(clippy::too_many_lines, reason = "full v13 rekey and merge parity")]
pub fn rekey_v13_tables(tables: &mut Tables) -> Result<RekeyV13Report, BrotError> {
    let bad = |what: String| {
        BrotError::new(
            ErrorCode::Usage,
            format!("the import file's rows do not fit the schema: {what}"),
        )
    };

    // Pre-validate structural PKs and link columns before any mutation so
    // malformed exports fail cleanly instead of silently losing rows (F05).
    let mut seen_object_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "objects") {
        let id = int(row, "id")
            .ok_or_else(|| bad("objects.id is missing or not an integer".to_owned()))?;
        if !seen_object_ids.insert(id) {
            return Err(bad(format!("duplicate objects.id {id}")));
        }
    }
    let mut seen_blocker_ids: HashSet<i64> = HashSet::new();
    for row in rows_of(tables, "blockers") {
        let id = int(row, "id")
            .ok_or_else(|| bad("blockers.id is missing or not an integer".to_owned()))?;
        if !seen_blocker_ids.insert(id) {
            return Err(bad(format!("duplicate blockers.id {id}")));
        }
        if int(row, "object_id").is_none() {
            return Err(bad(format!(
                "blockers.object_id on blocker {id} is missing or not an integer"
            )));
        }
    }
    for row in rows_of(tables, "object_links") {
        if int(row, "src").is_none() || int(row, "dst").is_none() {
            return Err(bad(
                "object_links.src or object_links.dst is missing or not an integer".to_owned(),
            ));
        }
    }

    // Backfill legacy (pre-v13) terminal/quarantined object rows lacking
    // `lifetime`, matching migration 13 SQL (`UPDATE objects SET lifetime = 1`).
    if let Some(objects) = tables.get_mut("objects") {
        for row in objects {
            if !row.contains_key("lifetime")
                && matches!(
                    text(row, "status"),
                    Some("cleaned" | "gone" | "quarantined")
                )
            {
                row.insert("lifetime".to_owned(), Value::from(1_i64));
            }
        }
    }

    let mut report = RekeyV13Report::default();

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

    // Group `pr` objects by their canonical v13 key.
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
        let Some(canon_url) = pr_url_from_row_v13(key, json) else {
            continue;
        };
        let (canon_key, _) = pr_locator_pair_v13(&canon_url);
        groups
            .entry(canon_key)
            .or_insert_with(|| (canon_url, Vec::new()))
            .1
            .push(idx);
    }

    let has_collisions = groups.values().any(|(_, idxs)| idxs.len() > 1);
    let mut validated_objects: HashSet<i64> = HashSet::new();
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
        }
    }

    let mut simple_rewrites: Vec<(usize, String, String)> = Vec::new();
    let mut loser_to_winner: HashMap<i64, i64> = HashMap::new();
    let mut winner_merges: BTreeMap<i64, (String, String, Vec<PrMergeMember>)> = BTreeMap::new();

    if let Some(objects) = tables.get("objects") {
        for (canon_key, (canon_url, mut indices)) in groups {
            let (_, canon_json) = pr_locator_pair_v13(&canon_url);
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
                .map(|&i| member_from_row(&objects[i], &validated_objects))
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

        if let Some(links) = tables.get_mut("object_links") {
            let mut dedup: BTreeMap<(i64, i64, String), Row> = BTreeMap::new();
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
                match dedup.get(&key) {
                    Some(existing)
                        if text(existing, "created_at").unwrap_or("")
                            <= text(&row, "created_at").unwrap_or("") => {}
                    _ => {
                        dedup.insert(key, row);
                    }
                }
            }
            *links = dedup.into_values().collect();
        }

        // Compute which winners still have open blockers after repointing & self-drop.
        let winners_with_open_blockers: HashSet<i64> = rows_of(tables, "blockers")
            .iter()
            .filter(|b| text(b, "state") == Some("open"))
            .filter_map(|b| int(b, "object_id"))
            .collect();

        // Pre-compute merged states so we fail before partial updates on overflow.
        let mut computed_merges: BTreeMap<i64, (String, String, MergedPrState)> = BTreeMap::new();
        let mut unsatisfied_winners: HashSet<i64> = HashSet::new();
        for (winner_id, (canon_key, canon_json, members)) in winner_merges {
            let merged =
                merge_pr_members_v13(&members, winners_with_open_blockers.contains(&winner_id))?;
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

    // Rewrite `pr-merged-or-closed` blocker references to canonical v13 URLs.
    if let Some(blockers) = tables.get_mut("blockers") {
        for row in blockers {
            if text(row, "condition") == Some("pr-merged-or-closed")
                && let Some(ref_str) = text(row, "reference")
                && let Some(canon) = canonical_pr_url_v13(ref_str)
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
}
