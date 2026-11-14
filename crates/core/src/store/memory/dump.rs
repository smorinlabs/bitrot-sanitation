//! `snapshot`, `import_tables`, and `prune_objects` for [`State`].
//!
//! Rows use the SQLite column names. The fake models fewer columns than the
//! schema (no `notes.id`, `session_links.created_at`, or the session columns
//! no primitive writes, such as `last_fyi_at`) and
//! holds no `quarantine_items`; it emits and accepts only what it models.

use std::str::FromStr;

use serde_json::{Value, json};

use super::{State, constraint};
use crate::dbio::{ID_FLOOR_PREFIX, Row, Snapshot, TABLES, Tables, id_floor};
use crate::error::BrotError;
use crate::model::{
    ActionId, ActionRow, BlockerId, BlockerRow, HookEventRow, NoteRow, ObjectId, ObjectLinkRow,
    ObjectRow, RegistrationId, RegistrationRow, SessionId, SessionLinkRow, SessionRow,
};
use crate::store::StoreResult;

/// The schema version an `InMemoryStore` reports.
pub(super) const SCHEMA_VERSION: i64 = 0;

fn row(v: Value) -> Row {
    match v {
        Value::Object(m) => m,
        _ => Row::new(),
    }
}

fn opt<T: ToString>(v: Option<&T>) -> Value {
    v.map_or(Value::Null, |x| Value::String(x.to_string()))
}

pub(super) fn snapshot(s: &State) -> StoreResult<Snapshot> {
    let mut t = Tables::new();
    let mut meta = vec![row(json!({ "key": "machine_id", "value": s.machine_id }))];
    for (table, floor) in &s.floors {
        meta.push(row(
            json!({ "key": format!("{ID_FLOOR_PREFIX}{table}"), "value": floor.to_string() }),
        ));
    }
    t.insert("meta".to_owned(), meta);
    t.insert(
        "sessions".to_owned(),
        s.sessions
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "harness": x.harness.as_str(),
                    "harness_session_id": x.harness_session_id, "start_cwd": x.start_cwd,
                    "start_source": opt(x.start_source.as_ref()),
                    "transcript_path": x.transcript_path, "liveness": x.liveness.as_str(),
                    "started_at": x.started_at, "ended_at": x.ended_at,
                    "harness_pid": x.harness_pid, "harness_pid_started": x.harness_pid_started,
                    "liveness_checked_at": x.liveness_checked_at,
                    "end_reason": x.end_reason, "last_event_at": x.last_event_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "session_links".to_owned(),
        s.session_links
            .iter()
            .map(|x| {
                row(json!({
                    "src": x.src.0, "dst": x.dst.0, "kind": x.kind,
                    "link_source": x.link_source, "rule": x.rule,
                }))
            })
            .collect(),
    );
    t.insert(
        "objects".to_owned(),
        s.objects
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "type": x.type_key, "subtype": x.subtype,
                    "locator_key": x.locator_key, "locator_json": x.locator_json,
                    "status": x.status.as_str(), "orphaned": i64::from(x.orphaned),
                    "needs_validation": i64::from(x.needs_validation),
                    "status_checked_at": x.status_checked_at, "status_reason": x.status_reason,
                    "created_at": x.created_at, "updated_at": x.updated_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "registrations".to_owned(),
        s.registrations
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "object_id": x.object_id.0,
                    "session_id": x.session_id.map(|i| i.0), "source": x.source.as_str(),
                    "origin": x.origin, "created_at": x.created_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "notes".to_owned(),
        s.notes
            .iter()
            .map(|x| {
                row(json!({
                    "object_id": x.object_id.0, "session_id": x.session_id.map(|i| i.0),
                    "body": x.body, "created_at": x.created_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "object_links".to_owned(),
        s.object_links
            .iter()
            .map(|x| {
                row(json!({
                    "src": x.src.0, "dst": x.dst.0, "kind": "depends_on",
                    "created_at": x.created_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "blockers".to_owned(),
        s.blockers
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "object_id": x.object_id.0, "kind": x.kind.as_str(),
                    "condition": opt(x.condition.as_ref()), "reference": x.reference,
                    "text": x.text, "state": x.state.as_str(), "last_result": x.last_result,
                    "last_evaluated_at": x.last_evaluated_at,
                    "created_by_session": x.created_by_session.map(|i| i.0),
                    "resolved_by_session": x.resolved_by_session.map(|i| i.0),
                    "resolved_note": x.resolved_note, "created_at": x.created_at,
                    "resolved_at": x.resolved_at,
                }))
            })
            .collect(),
    );
    t.insert("quarantine_items".to_owned(), Vec::new());
    t.insert(
        "hook_events".to_owned(),
        s.hook_events
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id, "session_id": x.session_id.map(|i| i.0),
                    "harness": x.harness.as_str(), "event": x.event,
                    "outcome": x.outcome.as_str(), "plugin_version": x.plugin_version,
                    "received_at": x.received_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "action_log".to_owned(),
        s.actions
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.map(|i| i.0), "ts": x.ts, "action": x.action.as_str(),
                    "object_id": x.object_id.map(|i| i.0),
                    "session_id": x.session_id.map(|i| i.0),
                    "harness": opt(x.harness.as_ref()), "trust": x.trust.as_str(),
                    "hostname": x.hostname, "machine_id": x.machine_id, "os_user": x.os_user,
                    "brot_version": x.brot_version, "detail": x.detail,
                }))
            })
            .collect(),
    );
    Ok(Snapshot {
        schema_version: SCHEMA_VERSION,
        tables: t,
    })
}

/// Reads typed columns from one imported row, refusing columns the fake
/// does not model.
struct Cols<'r> {
    table: &'r str,
    row: &'r Row,
}

impl Cols<'_> {
    fn check(&self, known: &[&str]) -> StoreResult<()> {
        match self.row.keys().find(|k| !known.contains(&k.as_str())) {
            Some(k) => Err(constraint(format!(
                "table {} has no column named {k}",
                self.table
            ))),
            None => Ok(()),
        }
    }

    fn bad(&self, col: &str) -> BrotError {
        constraint(format!("{}.{col}: wrong type or missing", self.table))
    }

    fn opt_str(&self, col: &str) -> StoreResult<Option<String>> {
        match self.row.get(col) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(self.bad(col)),
        }
    }

    fn str(&self, col: &str) -> StoreResult<String> {
        self.opt_str(col)?.ok_or_else(|| self.bad(col))
    }

    fn opt_int(&self, col: &str) -> StoreResult<Option<i64>> {
        match self.row.get(col) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_i64().map(Some).ok_or_else(|| self.bad(col)),
        }
    }

    fn int(&self, col: &str) -> StoreResult<i64> {
        self.opt_int(col)?.ok_or_else(|| self.bad(col))
    }

    fn bool(&self, col: &str) -> StoreResult<bool> {
        match self.int(col)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(self.bad(col)),
        }
    }

    fn parsed<T: FromStr<Err = String>>(&self, col: &str) -> StoreResult<T> {
        self.str(col)?.parse().map_err(constraint)
    }

    fn opt_parsed<T: FromStr<Err = String>>(&self, col: &str) -> StoreResult<Option<T>> {
        self.opt_str(col)?
            .map(|s| s.parse().map_err(constraint))
            .transpose()
    }
}

fn unique(taken: bool, table: &str) -> StoreResult<()> {
    if taken {
        Err(constraint(format!("UNIQUE constraint failed: {table}.id")))
    } else {
        Ok(())
    }
}

#[expect(clippy::too_many_lines, reason = "one arm per table")]
fn import_row(s: &mut State, table: &str, r: &Row) -> StoreResult<()> {
    let c = Cols { table, row: r };
    match table {
        "meta" => {
            let (t, floor) =
                id_floor(r).ok_or_else(|| constraint("only id_floor.* meta rows are imported"))?;
            raise_floor(s, t, floor);
            Ok(())
        }
        "sessions" => {
            c.check(&[
                "id",
                "harness",
                "harness_session_id",
                "start_cwd",
                "start_source",
                "transcript_path",
                "liveness",
                "started_at",
                "ended_at",
                "harness_pid",
                "harness_pid_started",
                "liveness_checked_at",
                "end_reason",
                "last_event_at",
            ])?;
            let id = SessionId(c.int("id")?);
            unique(s.sessions.iter().any(|x| x.id == id), table)?;
            s.sessions.push(SessionRow {
                id,
                harness: c.parsed("harness")?,
                harness_session_id: c.str("harness_session_id")?,
                start_cwd: c.opt_str("start_cwd")?,
                start_source: c.opt_parsed("start_source")?,
                transcript_path: c.opt_str("transcript_path")?,
                liveness: c.parsed("liveness")?,
                started_at: c.str("started_at")?,
                ended_at: c.opt_str("ended_at")?,
                harness_pid: c.opt_int("harness_pid")?,
                harness_pid_started: c.opt_str("harness_pid_started")?,
                liveness_checked_at: c.opt_str("liveness_checked_at")?,
                end_reason: c.opt_str("end_reason")?,
                last_event_at: c.opt_str("last_event_at")?,
            });
            Ok(())
        }
        "session_links" => {
            c.check(&["src", "dst", "kind", "link_source", "rule"])?;
            let (src, dst) = (SessionId(c.int("src")?), SessionId(c.int("dst")?));
            s.require_session(Some(src))?;
            s.require_session(Some(dst))?;
            s.session_links.push(SessionLinkRow {
                src,
                dst,
                kind: c.str("kind")?,
                link_source: c.str("link_source")?,
                rule: c.str("rule")?,
            });
            Ok(())
        }
        "objects" => {
            c.check(&[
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
                "created_at",
                "updated_at",
            ])?;
            let id = ObjectId(c.int("id")?);
            unique(s.objects.iter().any(|x| x.id == id), table)?;
            s.objects.push(ObjectRow {
                id,
                type_key: c.str("type")?,
                subtype: c.opt_str("subtype")?,
                locator_key: c.str("locator_key")?,
                locator_json: c.str("locator_json")?,
                status: c.parsed("status")?,
                orphaned: c.bool("orphaned")?,
                needs_validation: c.bool("needs_validation")?,
                status_checked_at: c.str("status_checked_at")?,
                status_reason: c.str("status_reason")?,
                created_at: c.str("created_at")?,
                updated_at: c.str("updated_at")?,
            });
            Ok(())
        }
        "registrations" => {
            c.check(&[
                "id",
                "object_id",
                "session_id",
                "source",
                "origin",
                "created_at",
            ])?;
            let id = RegistrationId(c.int("id")?);
            unique(s.registrations.iter().any(|x| x.id == id), table)?;
            let object_id = ObjectId(c.int("object_id")?);
            let session_id = c.opt_int("session_id")?.map(SessionId);
            s.require_object(object_id)?;
            s.require_session(session_id)?;
            s.registrations.push(RegistrationRow {
                id,
                object_id,
                session_id,
                source: c.parsed("source")?,
                origin: c.str("origin")?,
                created_at: c.str("created_at")?,
            });
            Ok(())
        }
        "notes" => {
            c.check(&["object_id", "session_id", "body", "created_at"])?;
            let object_id = ObjectId(c.int("object_id")?);
            let session_id = c.opt_int("session_id")?.map(SessionId);
            s.require_object(object_id)?;
            s.require_session(session_id)?;
            s.notes.push(NoteRow {
                object_id,
                session_id,
                body: c.str("body")?,
                created_at: c.str("created_at")?,
            });
            Ok(())
        }
        "object_links" => {
            c.check(&["src", "dst", "kind", "created_at"])?;
            let (src, dst) = (ObjectId(c.int("src")?), ObjectId(c.int("dst")?));
            s.require_object(src)?;
            s.require_object(dst)?;
            s.object_links.push(ObjectLinkRow {
                src,
                dst,
                created_at: c.str("created_at")?,
            });
            Ok(())
        }
        "blockers" => {
            c.check(&[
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
            ])?;
            let id = BlockerId(c.int("id")?);
            unique(s.blockers.iter().any(|x| x.id == id), table)?;
            let object_id = ObjectId(c.int("object_id")?);
            s.require_object(object_id)?;
            let created_by_session = c.opt_int("created_by_session")?.map(SessionId);
            let resolved_by_session = c.opt_int("resolved_by_session")?.map(SessionId);
            s.require_session(created_by_session)?;
            s.require_session(resolved_by_session)?;
            s.blockers.push(BlockerRow {
                id,
                object_id,
                kind: c.parsed("kind")?,
                condition: c.opt_parsed("condition")?,
                reference: c.opt_str("reference")?,
                text: c.opt_str("text")?,
                state: c.parsed("state")?,
                last_result: c.opt_str("last_result")?,
                last_evaluated_at: c.opt_str("last_evaluated_at")?,
                created_by_session,
                resolved_by_session,
                resolved_note: c.opt_str("resolved_note")?,
                created_at: c.str("created_at")?,
                resolved_at: c.opt_str("resolved_at")?,
            });
            Ok(())
        }
        "action_log" => {
            c.check(&[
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
            ])?;
            let id = ActionId(c.int("id")?);
            unique(s.actions.iter().any(|x| x.id == Some(id)), table)?;
            let object_id = c.opt_int("object_id")?.map(ObjectId);
            let session_id = c.opt_int("session_id")?.map(SessionId);
            if let Some(o) = object_id {
                s.require_object(o)?;
            }
            s.require_session(session_id)?;
            s.actions.push(ActionRow {
                id: Some(id),
                ts: c.str("ts")?,
                action: c.parsed("action")?,
                object_id,
                session_id,
                harness: c.opt_parsed("harness")?,
                trust: c.parsed("trust")?,
                hostname: c.str("hostname")?,
                machine_id: c.str("machine_id")?,
                os_user: c.str("os_user")?,
                brot_version: c.str("brot_version")?,
                detail: c.str("detail")?,
            });
            Ok(())
        }
        "hook_events" => {
            c.check(&[
                "id",
                "session_id",
                "harness",
                "event",
                "outcome",
                "plugin_version",
                "received_at",
            ])?;
            let id = c.int("id")?;
            unique(s.hook_events.iter().any(|x| x.id == Some(id)), table)?;
            let session_id = c.opt_int("session_id")?.map(SessionId);
            s.require_session(session_id)?;
            s.hook_events.push(HookEventRow {
                id: Some(id),
                session_id,
                harness: c.parsed("harness")?,
                event: c.str("event")?,
                outcome: c.parsed("outcome")?,
                plugin_version: c.opt_str("plugin_version")?,
                received_at: c.str("received_at")?,
            });
            Ok(())
        }
        _ => Err(constraint(format!(
            "the in-memory store holds no {table} rows"
        ))),
    }
}

pub(super) fn import_tables(s: &mut State, tables: &Tables) -> StoreResult<()> {
    if let Some(name) = tables.keys().find(|n| !TABLES.contains(&n.as_str())) {
        return Err(constraint(format!("no such table: {name}")));
    }
    for name in TABLES {
        for r in tables.get(name).map_or(&[][..], Vec::as_slice) {
            import_row(s, name, r)?;
        }
    }
    // Keep each list in key order, as SQLite reads them.
    s.sessions.sort_by_key(|x| x.id);
    s.objects.sort_by_key(|x| x.id);
    s.registrations.sort_by_key(|x| x.id);
    s.blockers.sort_by_key(|x| x.id);
    s.actions.sort_by_key(|x| x.id);
    s.hook_events.sort_by_key(|x| x.id);
    Ok(())
}

fn raise_floor(s: &mut State, table: &str, floor: i64) {
    let f = s.floors.entry(table.to_owned()).or_insert(floor);
    *f = (*f).max(floor);
}

pub(super) fn prune_objects(s: &mut State, ids: &[ObjectId]) -> StoreResult<()> {
    // Retire every ID in use before any row goes, so none is assigned again.
    // The fake keeps no note IDs, so notes have no floor here.
    let tops = [
        ("objects", s.objects.iter().map(|x| x.id.0).max()),
        ("blockers", s.blockers.iter().map(|x| x.id.0).max()),
        ("sessions", s.sessions.iter().map(|x| x.id.0).max()),
        (
            "registrations",
            s.registrations.iter().map(|x| x.id.0).max(),
        ),
        (
            "action_log",
            s.actions.iter().filter_map(|x| x.id.map(|i| i.0)).max(),
        ),
    ];
    for (table, top) in tops {
        raise_floor(s, table, top.unwrap_or(0));
    }
    let gone = |o: &ObjectId| ids.contains(o);
    s.actions
        .retain(|a| !a.object_id.as_ref().is_some_and(gone));
    s.registrations.retain(|r| !gone(&r.object_id));
    s.notes.retain(|n| !gone(&n.object_id));
    s.object_links.retain(|l| !gone(&l.src) && !gone(&l.dst));
    s.blockers.retain(|b| !gone(&b.object_id));
    s.objects.retain(|o| !gone(&o.id));
    Ok(())
}
