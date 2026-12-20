//! SQLite halves of the export, import, and prune primitives, and the
//! production [`DumpFiles`] (NFR-STO-4, 7).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use std::io::{Read, Write};

use bitrot_sanitation_core::dbio::{
    CURRENT_SCHEMA_VERSION, ID_FLOOR_PREFIX, ID_TABLES, MAX_ID, PRUNE_IN_PROGRESS, PrMergeMember,
    REKEY_V14_META_KEY, RekeyV14Report, Row, Snapshot, TABLES, Tables, V16ActionInput,
    V16BackupRefInput, V16BlockerInput, V16ClaimInput, V16Input, V16NoteInput, V16ObjectInput,
    V16ObjectLinkInput, V16QuarantineInput, V16RegistrationInput, V16SessionInput,
    canonical_pr_url_v14, id_floor, merge_pr_members_v14, plan_v16_backfill, pr_locator_pair_v14,
    pr_url_from_row_v14, winner_satisfies_object_cleaned,
};
use bitrot_sanitation_core::model::{ObjectId, Source, ValidationReason, format_ts};
use bitrot_sanitation_core::ports::DumpFiles;
use bitrot_sanitation_core::store::StoreResult;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use rusqlite::Connection;
use rusqlite::types::{Value as SqlValue, ValueRef};
use serde_json::Value;

fn db_error(e: &rusqlite::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("database: {e}"))
}

fn io_error(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Io, message)
}

/// The tables in the file, so a table a later migration adds cannot be
/// left out of an export silently.
fn schema_tables(conn: &Connection) -> StoreResult<Vec<String>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .map_err(|e| db_error(&e))?;
    stmt.query_map([], |r| r.get(0))
        .and_then(Iterator::collect)
        .map_err(|e| db_error(&e))
}

fn columns(conn: &Connection, table: &str) -> StoreResult<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")
        .map_err(|e| db_error(&e))?;
    stmt.query_map([table], |r| r.get(0))
        .and_then(Iterator::collect)
        .map_err(|e| db_error(&e))
}

fn to_json(v: ValueRef<'_>) -> StoreResult<Value> {
    Ok(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
        ValueRef::Text(t) => Value::String(
            std::str::from_utf8(t)
                .map_err(|e| io_error(format!("database text is not UTF-8: {e}")))?
                .to_owned(),
        ),
        ValueRef::Blob(_) => return Err(io_error("database holds a blob; export cannot write it")),
    })
}

/// An import row that does not fit the schema: `BROT201`, like a bad
/// header.
fn bad_row(message: impl std::fmt::Display) -> BrotError {
    BrotError::new(
        ErrorCode::Usage,
        format!("the import file's rows do not fit the schema: {message}"),
    )
}

/// A failed insert: a constraint or type violation is the file's fault
/// (`BROT201`); anything else is a database failure (`BROT101`).
fn insert_error(e: &rusqlite::Error) -> BrotError {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation | rusqlite::ErrorCode::TypeMismatch) => {
            bad_row(e)
        }
        _ => db_error(e),
    }
}

/// Every column is `INTEGER` or `TEXT`, so a number must be an integer.
fn to_sql(table: &str, col: &str, v: &Value) -> StoreResult<SqlValue> {
    Ok(match v {
        Value::Null => SqlValue::Null,
        Value::String(s) => SqlValue::Text(s.clone()),
        Value::Number(n) => match n.as_i64() {
            Some(i) => SqlValue::Integer(i),
            None => return Err(bad_row(format!("{table}.{col}: {n} is not an integer"))),
        },
        _ => {
            return Err(bad_row(format!(
                "{table}.{col}: expected text, an integer, or null"
            )));
        }
    })
}

/// The next ID in `table` (one of [`ID_TABLES`]): above both the highest
/// row and the table's floor, and at most [`MAX_ID`].
pub(crate) fn next_id(conn: &Connection, table: &str) -> StoreResult<i64> {
    let top: i64 = conn
        .prepare_cached(&format!(
            "SELECT max(coalesce((SELECT max(id) FROM \"{table}\"), 0), \
             coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = '{ID_FLOOR_PREFIX}{table}'), 0))"
        ))
        .and_then(|mut s| s.query_row([], |r| r.get(0)))
        .map_err(|e| db_error(&e))?;
    if top >= MAX_ID {
        return Err(io_error(format!(
            "{table} IDs are exhausted: the next one would exceed 2^53"
        ))
        .with_hint(
            "no ID above 2^53 is ever assigned, and an export carries the floor; \
             an ID this high means the database was edited or damaged",
        ));
    }
    Ok(top + 1)
}

/// Raise `table`'s floor to at least `floor`.
fn raise_floor(conn: &Connection, table: &str, floor: i64) -> StoreResult<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE \
         SET value = CAST(max(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER)) AS TEXT)",
        rusqlite::params![format!("{ID_FLOOR_PREFIX}{table}"), floor.to_string()],
    )
    .map(drop)
    .map_err(|e| db_error(&e))
}

pub(crate) fn snapshot(conn: &Connection) -> StoreResult<Snapshot> {
    if let Some(extra) = schema_tables(conn)?
        .into_iter()
        .find(|t| !TABLES.contains(&t.as_str()))
    {
        return Err(BrotError::new(
            ErrorCode::Unexpected,
            format!("table {extra} is not covered by db export"),
        ));
    }
    let schema_version = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| db_error(&e))?;
    let mut tables = Tables::new();
    for table in TABLES {
        // Names come from the fixed list above, never from input.
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
            .map_err(|e| db_error(&e))?;
        let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let mut rows = stmt.query([]).map_err(|e| db_error(&e))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(|e| db_error(&e))? {
            let mut row = Row::new();
            for (i, name) in names.iter().enumerate() {
                row.insert(
                    name.clone(),
                    to_json(r.get_ref(i).map_err(|e| db_error(&e))?)?,
                );
            }
            if table == "meta" && row.get("key").and_then(Value::as_str) == Some(PRUNE_IN_PROGRESS)
            {
                continue;
            }
            out.push(row);
        }
        tables.insert(table.to_owned(), out);
    }
    Ok(Snapshot {
        schema_version,
        rows_fit_from: crate::sqlite::ROWS_FIT_FROM,
        tables,
    })
}

pub(crate) fn import_tables(conn: &Connection, tables: &Tables) -> StoreResult<()> {
    bitrot_sanitation_core::dbio::validate_import_tables(tables, CURRENT_SCHEMA_VERSION)?;
    if let Some(name) = tables.keys().find(|n| !TABLES.contains(&n.as_str())) {
        return Err(bad_row(format!("no such table: {name}")));
    }
    for table in TABLES {
        let Some(rows) = tables.get(table).filter(|r| !r.is_empty()) else {
            continue;
        };
        if table == "meta" {
            for row in rows {
                let (t, floor) = id_floor(row)
                    .ok_or_else(|| bad_row("only id_floor.* meta rows are imported"))?;
                raise_floor(conn, t, floor)?;
            }
            continue;
        }
        let known = columns(conn, table)?;
        for row in rows {
            if let Some(bad) = row.keys().find(|k| !known.contains(k)) {
                return Err(bad_row(format!("table {table} has no column named {bad}")));
            }
            let cols: Vec<&String> = row.keys().collect();
            let list = cols
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let marks = (1..=cols.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let values = cols
                .iter()
                .map(|c| to_sql(table, c, &row[c.as_str()]))
                .collect::<StoreResult<Vec<_>>>()?;
            conn.prepare_cached(&format!(
                "INSERT INTO \"{table}\" ({list}) VALUES ({marks})"
            ))
            .and_then(|mut s| s.execute(rusqlite::params_from_iter(values)))
            .map_err(|e| insert_error(&e))?;
        }
    }
    Ok(())
}

/// One statement per table for the whole delete set, children first so
/// foreign keys hold at every step. `?1` is the IDs as a JSON array; SQLite
/// builds the `IN` list once, so each statement is one pass over its table.
const PRUNE_SQL: [&str; 9] = [
    "DELETE FROM action_log WHERE object_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM registrations WHERE object_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM notes WHERE object_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM object_links WHERE src IN (SELECT value FROM json_each(?1)) \
     OR dst IN (SELECT value FROM json_each(?1))",
    "DELETE FROM blockers WHERE object_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM backup_refs WHERE object_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM quarantine_items WHERE object_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM clean_claims WHERE object_id IN (SELECT value FROM json_each(?1)) \
     OR leader_id IN (SELECT value FROM json_each(?1))",
    "DELETE FROM objects WHERE id IN (SELECT value FROM json_each(?1))",
];

pub(crate) fn prune_objects(conn: &Connection, ids: &[ObjectId]) -> StoreResult<()> {
    let set_key = |on: bool| {
        let sql = if on {
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, 'db prune')"
        } else {
            "DELETE FROM meta WHERE key = ?1"
        };
        conn.execute(sql, [PRUNE_IN_PROGRESS])
            .map(drop)
            .map_err(|e| db_error(&e))
    };
    set_key(true)?;
    // Retire every ID in use before any row goes, so none is assigned again.
    for table in ID_TABLES {
        let top: i64 = conn
            .query_row(
                &format!("SELECT coalesce(max(id), 0) FROM \"{table}\""),
                [],
                |r| r.get(0),
            )
            .map_err(|e| db_error(&e))?;
        raise_floor(conn, table, top)?;
    }
    let list = Value::from(ids.iter().map(|i| i.0).collect::<Vec<_>>()).to_string();
    let deleted = PRUNE_SQL.iter().try_for_each(|sql| {
        conn.prepare_cached(sql)
            .and_then(|mut s| s.execute([&list]))
            .map(drop)
            .map_err(|e| db_error(&e))
    });
    // Clear the key before returning, also after a failed delete. The key
    // is never committed on its own either way: this runs inside the
    // caller's write transaction, which rolls back, key included, if
    // anything here or after it fails.
    let cleared = set_key(false);
    deleted.and(cleared)
}

/// Schema migration 14 hook: rekey legacy `pr` locators to the frozen v14
/// canonical format, merge safe duplicate PRs into the lowest ID while
/// preserving provenance and retiring deleted IDs, reopen stale `satisfied`
/// `object-cleaned` blockers if a merged winner is no longer cleanly cleaned,
/// and canonicalize `pr-merged-or-closed` blocker references.
#[expect(clippy::too_many_lines, reason = "full v14 rekey and merge parity")]
pub(crate) fn rekey_v14_sqlite(tx: &rusqlite::Transaction<'_>) -> rusqlite_migration::HookResult {
    let mut report = RekeyV14Report::default();

    struct PrRow {
        locator_key: String,
        locator_json: String,
        member: PrMergeMember,
    }

    let mut pr_rows: Vec<PrRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, locator_key, locator_json, status, orphaned, needs_validation, \
             status_checked_at, status_reason, created_at, updated_at, \
             close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime \
             FROM objects WHERE type = 'pr' ORDER BY id",
        )?;
        let iter = stmt.query_map([], |r| {
            Ok(PrRow {
                locator_key: r.get(1)?,
                locator_json: r.get(2)?,
                member: PrMergeMember {
                    id: r.get(0)?,
                    status: r.get(3)?,
                    orphaned: r.get::<_, i64>(4)? != 0,
                    needs_validation: r.get::<_, i64>(5)? != 0,
                    status_checked_at: r.get(6)?,
                    status_reason: r.get(7)?,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
                    close_verified: r.get(10)?,
                    close_rule: r.get(11)?,
                    close_prior_status: r.get(12)?,
                    close_bypass: r.get::<_, i64>(13)? != 0,
                    revision: r.get(14)?,
                    lifetime: r.get(15)?,
                    has_validation_evidence: false,
                    latest_clean_hook_id: None,
                },
            })
        })?;
        iter.collect::<Result<Vec<_>, _>>()?
    };

    let mut groups: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
    for (idx, row) in pr_rows.iter().enumerate() {
        if let Some(canon_url) = pr_url_from_row_v14(&row.locator_key, &row.locator_json) {
            let (canon_key, _) = pr_locator_pair_v14(&canon_url);
            groups
                .entry(canon_key)
                .or_insert_with(|| (canon_url, Vec::new()))
                .1
                .push(idx);
        }
    }

    let has_collisions = groups.values().any(|(_, idxs)| idxs.len() > 1);
    let mut protected: HashSet<i64> = HashSet::new();
    if has_collisions {
        let mut stmt = tx.prepare(
            "SELECT object_id FROM clean_claims \
             UNION SELECT leader_id FROM clean_claims \
             UNION SELECT object_id FROM quarantine_items \
             UNION SELECT object_id FROM backup_refs",
        )?;
        for id in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            protected.insert(id?);
        }
        let mut validated: HashSet<i64> = HashSet::new();
        let mut vstmt = tx.prepare(
            "SELECT object_id FROM registrations \
             WHERE source IN ('human', 'agent', 'agent-requested') \
             UNION SELECT object_id FROM action_log \
             WHERE action = 'validate' AND object_id IS NOT NULL",
        )?;
        for id in vstmt.query_map([], |r| r.get::<_, i64>(0))? {
            validated.insert(id?);
        }
        let mut latest_clean_hooks: HashMap<i64, i64> = HashMap::new();
        let mut chstmt = tx.prepare(
            "SELECT object_id, MAX(id) FROM action_log \
             WHERE action = 'clean-hook' AND object_id IS NOT NULL \
             GROUP BY object_id",
        )?;
        for pair in chstmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
            let (oid, aid) = pair?;
            latest_clean_hooks.insert(oid, aid);
        }
        for row in &mut pr_rows {
            if matches!(row.member.status.as_str(), "cleaning" | "quarantined") {
                protected.insert(row.member.id);
            }
            if validated.contains(&row.member.id) {
                row.member.has_validation_evidence = true;
            }
            row.member.latest_clean_hook_id = latest_clean_hooks.get(&row.member.id).copied();
        }
    }

    let mut simple_rewrites: Vec<(i64, String, String)> = Vec::new();
    let mut loser_to_winner: BTreeMap<i64, i64> = BTreeMap::new();
    let mut winner_merges: BTreeMap<i64, (String, String, Vec<PrMergeMember>)> = BTreeMap::new();

    for (canon_key, (canon_url, indices)) in groups {
        let (_, canon_json) = pr_locator_pair_v14(&canon_url);
        if indices.len() == 1 {
            let row = &pr_rows[indices[0]];
            if row.locator_key != canon_key || row.locator_json != canon_json {
                simple_rewrites.push((row.member.id, canon_key, canon_json));
                report.rekeyed += 1;
            }
            continue;
        }
        let ids: Vec<i64> = indices.iter().map(|&i| pr_rows[i].member.id).collect();
        if ids.iter().any(|id| protected.contains(id)) {
            report.skipped_collisions += 1;
            continue;
        }
        let winner_id = ids[0];
        for &loser_id in &ids[1..] {
            loser_to_winner.insert(loser_id, winner_id);
            report.merged += 1;
        }
        let members: Vec<PrMergeMember> =
            indices.iter().map(|&i| pr_rows[i].member.clone()).collect();
        winner_merges.insert(winner_id, (canon_key, canon_json, members));
    }

    for (id, canon_key, canon_json) in simple_rewrites {
        tx.execute(
            "UPDATE objects SET locator_key = ?2, locator_json = ?3 WHERE id = ?1",
            rusqlite::params![id, canon_key, canon_json],
        )?;
    }

    if !loser_to_winner.is_empty() {
        let max_loser = loser_to_winner.keys().copied().max().unwrap_or(0);
        let remap = |id: i64| *loser_to_winner.get(&id).unwrap_or(&id);

        // Temporarily lift `action_log_no_update` inside the migration
        // transaction so merged loser history stays attached to the winner.
        tx.execute_batch("DROP TRIGGER action_log_no_update;")?;
        for (&loser, &winner) in &loser_to_winner {
            tx.execute(
                "UPDATE registrations SET object_id = ?1 WHERE object_id = ?2",
                rusqlite::params![winner, loser],
            )?;
            tx.execute(
                "UPDATE notes SET object_id = ?1 WHERE object_id = ?2",
                rusqlite::params![winner, loser],
            )?;
            tx.execute(
                "UPDATE blockers SET object_id = ?1 WHERE object_id = ?2",
                rusqlite::params![winner, loser],
            )?;
            tx.execute(
                "UPDATE action_log SET object_id = ?1 WHERE object_id = ?2",
                rusqlite::params![winner, loser],
            )?;
        }
        tx.execute_batch(
            "CREATE TRIGGER action_log_no_update BEFORE UPDATE ON action_log\n  \
             BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;",
        )?;

        // Parse every `object-cleaned` blocker reference with `ObjectId::from_str`
        // (handles both `obj_<n>` and bare `<n>`), repoint loser targets to
        // their winner, drop self-blocking rows, and track the highest deleted
        // blocker ID to raise `id_floor.blockers` (F02, F03).
        let obj_blockers: Vec<(i64, i64, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, object_id, reference, state FROM blockers \
                 WHERE condition = 'object-cleaned' AND reference IS NOT NULL",
            )?;
            let iter = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            iter.collect::<Result<Vec<_>, _>>()?
        };
        let mut max_deleted_blocker_id: Option<i64> = None;
        let mut surviving_obj_blockers: Vec<(i64, i64, i64, String)> = Vec::new();
        for (bid, owner_id, reference, state) in obj_blockers {
            let Ok(ref_id) = reference.parse::<ObjectId>() else {
                continue;
            };
            let target_id = remap(ref_id.0);
            if owner_id == target_id {
                tx.execute("DELETE FROM blockers WHERE id = ?1", [bid])?;
                max_deleted_blocker_id =
                    Some(max_deleted_blocker_id.map_or(bid, |cur| cur.max(bid)));
                continue;
            }
            if target_id != ref_id.0 {
                let winner_ref = ObjectId(target_id).to_string();
                tx.execute(
                    "UPDATE blockers SET reference = ?2 WHERE id = ?1",
                    rusqlite::params![bid, winner_ref],
                )?;
            }
            surviving_obj_blockers.push((bid, owner_id, target_id, state));
        }

        // Order-preserving rebuild of `object_links` matching `rekey_v14_tables`
        // (MI02): keeps earliest occurrence slot, minimum `created_at`, and
        // original relative `rowid` order for both remapped and untouched links.
        let links: Vec<(i64, i64, String, String)> = {
            let mut stmt =
                tx.prepare("SELECT src, dst, kind, created_at FROM object_links ORDER BY rowid")?;
            let iter = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            iter.collect::<Result<Vec<_>, _>>()?
        };
        if !links.is_empty() {
            let mut rebuilt: Vec<(i64, i64, String, String)> = Vec::with_capacity(links.len());
            let mut pos_by_key: HashMap<(i64, i64, String), usize> = HashMap::new();
            for (src, dst, kind, created_at) in links {
                let new_src = remap(src);
                let new_dst = remap(dst);
                if new_src == new_dst {
                    continue;
                }
                let key = (new_src, new_dst, kind.clone());
                if let Some(&idx) = pos_by_key.get(&key) {
                    if created_at.as_str() < rebuilt[idx].3.as_str() {
                        rebuilt[idx].3 = created_at;
                    }
                } else {
                    pos_by_key.insert(key, rebuilt.len());
                    rebuilt.push((new_src, new_dst, kind, created_at));
                }
            }
            tx.execute("DELETE FROM object_links", [])?;
            for (src, dst, kind, created_at) in rebuilt {
                tx.execute(
                    "INSERT INTO object_links (src, dst, kind, created_at) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![src, dst, kind, created_at],
                )?;
            }
        }

        // Delete losers BEFORE rewriting winners' locator_key (a loser may
        // already own the exact canonical key).
        for &loser in loser_to_winner.keys() {
            tx.execute("DELETE FROM objects WHERE id = ?1", [loser])?;
        }

        // Retire deleted loser object IDs and deleted self-blocker IDs so they
        // are never assigned again (F02).
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE \
             SET value = CAST(max(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER)) AS TEXT)",
            rusqlite::params![format!("{ID_FLOOR_PREFIX}objects"), max_loser.to_string()],
        )?;
        if let Some(max_blk) = max_deleted_blocker_id {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE \
                 SET value = CAST(max(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER)) AS TEXT)",
                rusqlite::params![format!("{ID_FLOOR_PREFIX}blockers"), max_blk.to_string()],
            )?;
        }

        let mut unsatisfied_winners: HashSet<i64> = HashSet::new();
        for (winner, (canon_key, canon_json, members)) in winner_merges {
            let has_open_blockers: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM blockers WHERE object_id = ?1 AND state = 'open')",
                [winner],
                |r| r.get::<_, i64>(0),
            )? != 0;
            let merged = merge_pr_members_v14(&members, has_open_blockers)
                .map_err(|e| rusqlite_migration::HookError::Hook(e.message))?;
            if !winner_satisfies_object_cleaned(&merged) {
                unsatisfied_winners.insert(winner);
            }
            tx.execute(
                "UPDATE objects \
                 SET locator_key = ?2, locator_json = ?3, status = ?4, orphaned = ?5, \
                     needs_validation = ?6, status_checked_at = ?7, status_reason = ?8, \
                     created_at = ?9, updated_at = ?10, close_verified = ?11, \
                     close_rule = ?12, close_prior_status = ?13, close_bypass = ?14, \
                     revision = ?15, lifetime = ?16 \
                 WHERE id = ?1",
                rusqlite::params![
                    winner,
                    canon_key,
                    canon_json,
                    merged.status,
                    i64::from(merged.orphaned),
                    i64::from(merged.needs_validation),
                    merged.status_checked_at,
                    merged.status_reason,
                    merged.created_at,
                    merged.updated_at,
                    merged.close_verified,
                    merged.close_rule,
                    merged.close_prior_status,
                    i64::from(merged.close_bypass),
                    merged.revision,
                    merged.lifetime,
                ],
            )?;
        }

        // Reopen any previously `satisfied` `object-cleaned` blocker targeting
        // a merged winner whose final state no longer cleanly satisfies it, and
        // flip `active`/`ready` dependent objects back to `blocked` (F03).
        // Conservative vs runtime `evaluate`: if a merged winner is `cleaned`
        // with `close_verified = 'unverified'`, reopening ensures dependents are
        // not cleaned until background verification confirms the close (n5).
        if !unsatisfied_winners.is_empty() {
            let mut reopened_owners: HashSet<i64> = HashSet::new();
            for (bid, owner_id, target_id, state) in surviving_obj_blockers {
                if state == "satisfied" && unsatisfied_winners.contains(&target_id) {
                    tx.execute(
                        "UPDATE blockers \
                         SET state = 'open', last_result = NULL, last_evaluated_at = NULL \
                         WHERE id = ?1",
                        [bid],
                    )?;
                    reopened_owners.insert(owner_id);
                }
            }
            for owner_id in reopened_owners {
                tx.execute(
                    "UPDATE objects \
                     SET status = 'blocked', status_reason = 'open blocker', \
                         revision = revision + 1 \
                     WHERE id = ?1 AND status IN ('active', 'ready')",
                    [owner_id],
                )?;
            }
        }
    }

    // Rewrite `pr-merged-or-closed` blocker references to canonical v14 URLs.
    let blocker_updates: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, reference FROM blockers \
             WHERE condition = 'pr-merged-or-closed' AND reference IS NOT NULL",
        )?;
        let iter = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut updates = Vec::new();
        for pair in iter {
            let (id, reference) = pair?;
            if let Some(canon) = canonical_pr_url_v14(&reference)
                && canon != reference
            {
                updates.push((id, canon));
            }
        }
        updates
    };
    for (id, canon) in blocker_updates {
        tx.execute(
            "UPDATE blockers SET reference = ?2 WHERE id = ?1",
            rusqlite::params![id, canon],
        )?;
        report.blockers_updated += 1;
    }

    if !report.is_empty()
        && let Ok(summary) = serde_json::to_string(&report)
    {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            rusqlite::params![REKEY_V14_META_KEY, summary],
        )?;
    }

    Ok(())
}

/// Schema migration 16 hook (ADR-0001 §2.4): executes the shared
/// [`plan_v16_backfill`] planner (Steps 1–4) and applies all plane updates,
/// Step 3a post-hold quarantine splits, Step 3b held backup-ref generation
/// detachments, synthetic append-only `action_log` rows, and Step 4 derived
/// status projections inside the migration transaction.
#[expect(
    clippy::too_many_lines,
    reason = "loads tables into shared V16Input and executes V16MigrationPlan"
)]
pub(crate) fn migrate_v16_sqlite(tx: &rusqlite::Transaction<'_>) -> rusqlite_migration::HookResult {
    let machine_id: Option<String> =
        match tx.query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
            r.get(0)
        }) {
            Ok(v) => Some(v),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(e.into()),
        };
    let floor = |table: &str| -> rusqlite::Result<i64> {
        let key = format!("{ID_FLOOR_PREFIX}{table}");
        let val: Option<String> = tx
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .ok();
        Ok(val.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0))
    };
    let id_floor_objects = floor("objects")?;
    let id_floor_action_log = floor("action_log")?;

    let objects: Vec<V16ObjectInput> = {
        let mut stmt = tx.prepare(
            "SELECT id, type, subtype, locator_key, locator_json, status, needs_validation, \
             validation_reason, status_checked_at, status_reason, created_at, updated_at, \
             close_verified, close_prior_status, repo_common_dir \
             FROM objects ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            let vr: Option<String> = r.get(7)?;
            Ok(V16ObjectInput {
                id: r.get(0)?,
                type_key: r.get(1)?,
                subtype: r.get(2)?,
                locator_key: r.get(3)?,
                locator_json: r.get(4)?,
                status: r.get(5)?,
                needs_validation: r.get::<_, i64>(6)? != 0,
                validation_reason: vr.and_then(|s| s.parse::<ValidationReason>().ok()),
                status_checked_at: r.get(8)?,
                status_reason: r.get(9)?,
                created_at: r.get(10)?,
                updated_at: r.get(11)?,
                close_verified: r.get(12)?,
                close_prior_status: r.get(13)?,
                repo_common_dir: r.get(14)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let sessions: Vec<V16SessionInput> = {
        let mut stmt = tx.prepare("SELECT id, harness FROM sessions ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(V16SessionInput {
                id: r.get(0)?,
                harness: r.get(1)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let registrations: Vec<V16RegistrationInput> = {
        let mut stmt = tx.prepare(
            "SELECT id, object_id, session_id, source, created_at, last_seen_at, lifetime \
             FROM registrations ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            let src: String = r.get(3)?;
            Ok(V16RegistrationInput {
                id: r.get(0)?,
                object_id: r.get(1)?,
                session_id: r.get(2)?,
                source: src.parse::<Source>().unwrap_or(Source::Unattributed),
                created_at: r.get(4)?,
                last_seen_at: r.get(5)?,
                lifetime: r.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let notes: Vec<V16NoteInput> = {
        let mut stmt = tx.prepare("SELECT id, object_id, created_at FROM notes ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(V16NoteInput {
                key: r.get(0)?,
                object_id: r.get(1)?,
                created_at: r.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let blockers: Vec<V16BlockerInput> = {
        let mut stmt = tx.prepare(
            "SELECT id, object_id, condition, reference, state FROM blockers ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(V16BlockerInput {
                id: r.get(0)?,
                object_id: r.get(1)?,
                condition: r.get(2)?,
                reference: r.get(3)?,
                state: r.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let object_links: Vec<V16ObjectLinkInput> = {
        let mut stmt =
            tx.prepare("SELECT src, dst, kind, created_at FROM object_links ORDER BY rowid")?;
        let rows = stmt.query_map([], |r| {
            Ok(V16ObjectLinkInput {
                src: r.get(0)?,
                dst: r.get(1)?,
                kind: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let claims: Vec<V16ClaimInput> = {
        let mut stmt = tx.prepare(
            "SELECT object_id, prior_status, prior_reason FROM clean_claims ORDER BY object_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(V16ClaimInput {
                object_id: r.get(0)?,
                prior_status: r.get(1)?,
                prior_reason: r.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let quarantine_items: Vec<V16QuarantineInput> = {
        let mut stmt = tx.prepare(
            "SELECT id, object_id, state, restore_started_at FROM quarantine_items ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(V16QuarantineInput {
                id: r.get(0)?,
                object_id: r.get(1)?,
                state: r.get(2)?,
                restore_started_at: r.get(3)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let backup_refs: Vec<V16BackupRefInput> = {
        let mut stmt = tx.prepare(
            "SELECT id, object_id, quarantine_item_id, repo_common_dir, ref_name, created_at, \
             state, restore_started_at FROM backup_refs ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(V16BackupRefInput {
                id: r.get(0)?,
                object_id: r.get(1)?,
                quarantine_item_id: r.get(2)?,
                repo_common_dir: r.get(3)?,
                ref_name: r.get(4)?,
                created_at: r.get(5)?,
                state: r.get(6)?,
                restore_started_at: r.get(7)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let action_log: Vec<V16ActionInput> = {
        let mut stmt = tx.prepare(
            "SELECT id, ts, action, object_id, session_id, harness, trust, hostname, \
             machine_id, os_user, detail FROM action_log ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(V16ActionInput {
                id: r.get(0)?,
                ts: r.get(1)?,
                action: r.get(2)?,
                object_id: r.get(3)?,
                session_id: r.get(4)?,
                harness: r.get(5)?,
                trust: r.get(6)?,
                hostname: r.get(7)?,
                machine_id: r.get(8)?,
                os_user: r.get(9)?,
                detail: r.get(10)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let now = format_ts(jiff::Timestamp::now());
    if objects.is_empty() {
        return Ok(());
    }
    let machine_id = machine_id.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        rusqlite_migration::HookError::Hook(
            "migration 16 requires non-empty meta['machine_id'] for non-empty databases".to_owned(),
        )
    })?;
    let input = V16Input {
        machine_id,
        is_import: false,
        brot_version: env!("CARGO_PKG_VERSION").to_owned(),
        now,
        id_floor_objects,
        id_floor_action_log,
        objects,
        sessions,
        registrations,
        notes,
        blockers,
        object_links,
        claims,
        quarantine_items,
        backup_refs,
        action_log,
    };

    let plan =
        plan_v16_backfill(&input).map_err(|e| rusqlite_migration::HookError::Hook(e.message))?;

    // 1. Update existing objects first (so quarantined rows remain non-live
    //    before Step 3a inserts fresh live rows on the same `(type, locator_key)`).
    for u in &plan.object_updates {
        tx.execute(
            "UPDATE objects \
             SET status = ?2, status_reason = ?3, needs_validation = ?4, \
                 validation_reason = ?5, intent = ?6, observed_state = ?7, \
                 observed_confidence = ?8, observed_fingerprint = ?9, \
                 observed_reason = ?10, observed_at = ?11, ledger_state = ?12 \
             WHERE id = ?1",
            rusqlite::params![
                u.id,
                u.status.as_str(),
                u.status_reason,
                i64::from(u.needs_validation),
                u.validation_reason.map(ValidationReason::as_str),
                u.planes.intent.as_str(),
                u.planes.observed_state.as_str(),
                u.planes
                    .observed_confidence
                    .map(bitrot_sanitation_core::model::ObservedConfidence::as_str),
                u.planes.observed_fingerprint,
                u.planes.observed_reason,
                u.planes.observed_at,
                u.planes.ledger_state.as_str(),
            ],
        )?;
    }

    // 2. Insert newly allocated Step 3a / Step 3b objects.
    for o in &plan.new_objects {
        tx.execute(
            "INSERT INTO objects ( \
               id, type, subtype, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at, \
               revision, lifetime, validation_reason, repo_common_dir, creation_proving, \
               intent, observed_state, observed_confidence, observed_fingerprint, \
               observed_reason, observed_at, ledger_state \
             ) VALUES ( \
               ?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13, ?14, 0, \
               ?15, ?16, ?17, ?18, ?19, ?20, ?21 \
             )",
            rusqlite::params![
                o.id,
                o.type_key,
                o.subtype,
                o.locator_key,
                o.locator_json,
                o.status.as_str(),
                i64::from(o.needs_validation),
                o.status_checked_at,
                o.status_reason,
                o.created_at,
                o.updated_at,
                o.lifetime,
                o.validation_reason.map(ValidationReason::as_str),
                o.repo_common_dir,
                o.planes.intent.as_str(),
                o.planes.observed_state.as_str(),
                o.planes
                    .observed_confidence
                    .map(bitrot_sanitation_core::model::ObservedConfidence::as_str),
                o.planes.observed_fingerprint,
                o.planes.observed_reason,
                o.planes.observed_at,
                o.planes.ledger_state.as_str(),
            ],
        )?;
    }

    // 3. Apply Step 3a registration, note, blocker, and link reassignments.
    for m in &plan.move_registrations {
        tx.execute(
            "UPDATE registrations SET object_id = ?2, lifetime = ?3 WHERE id = ?1",
            rusqlite::params![m.id, m.new_object_id, m.new_lifetime],
        )?;
    }
    for m in &plan.move_notes {
        tx.execute(
            "UPDATE notes SET object_id = ?2 WHERE id = ?1",
            rusqlite::params![m.key, m.new_object_id],
        )?;
    }
    for m in &plan.move_blockers {
        tx.execute(
            "UPDATE blockers SET object_id = ?2 WHERE id = ?1",
            rusqlite::params![m.id, m.new_object_id],
        )?;
    }
    for r in &plan.repoint_blockers {
        tx.execute(
            "UPDATE blockers SET reference = ?2 WHERE id = ?1",
            rusqlite::params![r.id, r.new_reference],
        )?;
    }
    for l in &plan.repoint_links {
        tx.execute(
            "UPDATE object_links SET dst = ?4 WHERE src = ?1 AND dst = ?2 AND kind = ?3",
            rusqlite::params![l.src, l.old_dst, l.kind, l.new_dst],
        )?;
    }

    // 4. Apply Step 3b backup_refs reassignments / stale quarantine_item_id clears.
    for b in &plan.update_backup_refs {
        if b.clear_quarantine_item_id {
            tx.execute(
                "UPDATE backup_refs SET object_id = ?2, quarantine_item_id = NULL WHERE id = ?1",
                rusqlite::params![b.id, b.new_object_id],
            )?;
        } else {
            tx.execute(
                "UPDATE backup_refs SET object_id = ?2 WHERE id = ?1",
                rusqlite::params![b.id, b.new_object_id],
            )?;
        }
    }

    // 5. Append synthetic append-only `action_log` rows (Step 3a & Step 3b).
    for a in &plan.new_actions {
        tx.execute(
            "INSERT INTO action_log ( \
               id, ts, action, object_id, session_id, harness, trust, \
               hostname, machine_id, os_user, brot_version, detail \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            rusqlite::params![
                a.id,
                a.ts,
                a.action.as_str(),
                a.object_id,
                a.session_id,
                a.harness,
                a.trust.as_str(),
                a.hostname,
                a.machine_id,
                a.os_user,
                a.brot_version,
                a.detail,
            ],
        )?;
    }

    Ok(())
}

/// Export files on disk; pre-prune exports go to `<db-dir>/backups/`, next
/// to the migration backups (design §4, §9 "Identifiers"; P05-T06).
#[derive(Debug, Clone)]
pub struct ExportFiles {
    db: Option<PathBuf>,
}

impl ExportFiles {
    /// For the database at `db` (`None` when it cannot be located).
    #[must_use]
    pub fn new(db: Option<&Path>) -> Self {
        Self {
            db: db.map(Path::to_path_buf),
        }
    }
}

/// Sync a directory, so a file just created or renamed in it survives a
/// crash (the file's own `sync_all` does not cover its directory entry).
/// Best-effort: the file is already complete and in place when this runs,
/// and a directory can be writable but not readable (mode 300), so a
/// failure to open or sync it is ignored rather than reported as a failed
/// export.
fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// A new file at `path` with mode 0600 (P09-T01, P06 review F13): an
/// export holds every check command's argument vector and bounded output.
fn private_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

impl DumpFiles for ExportFiles {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path == Path::new("-") {
            let mut bytes = Vec::new();
            io::stdin().lock().read_to_end(&mut bytes)?;
            return Ok(bytes);
        }
        std::fs::read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other(format!("{} is not a file path", path.display())))?;
        let mut tmp_name = std::ffi::OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(format!(".tmp-{}", std::process::id()));
        let tmp = dir.join(tmp_name);
        let result = (|| {
            // A stale temporary file from a killed run would keep its mode.
            let _ = std::fs::remove_file(&tmp);
            let mut f = private_file(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)?;
            sync_dir(dir);
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn save_backup(&self, bytes: &[u8]) -> io::Result<PathBuf> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| io::Error::other("the database location is unknown"))?;
        // Resolved now, not at construction: the database file exists by
        // the time a prune saves its export.
        let dir = crate::paths::db_dir(db)?.join("backups");
        std::fs::create_dir_all(&dir)?;
        let ts = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S%.3fZ");
        let path = dir.join(format!("brot-export-{ts}-{}.json", std::process::id()));
        let mut f = private_file(&path)?;
        // The prune is refused if this fails, so remove a partial export
        // rather than leave a stray file behind.
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        sync_dir(&dir);
        Ok(path)
    }
}
