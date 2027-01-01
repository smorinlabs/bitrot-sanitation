//! `snapshot`, `import_tables`, and `prune_objects` for [`State`].
//!
//! Rows use the SQLite column names. The fake models fewer columns than the
//! schema (no `notes.id`, `session_links.created_at`, the session columns
//! no primitive writes, or a `quarantine_items.method` other than
//! `rename`, the only one P05 writes); it emits and accepts only what it
//! models.

use std::str::FromStr;

use serde_json::{Value, json};

use super::{State, constraint};
use crate::dbio::{
    CURRENT_SCHEMA_VERSION, ID_FLOOR_PREFIX, ROWS_FIT_FROM, Row, Snapshot, TABLES, Tables, id_floor,
};
use crate::error::BrotError;
use crate::model::{
    ActionId, ActionRow, BackupRefId, BackupRefRow, BlockerId, BlockerRow, ClaimRow, CloseMetadata,
    HarnessSlug, HookEventRow, NoteRow, ObjectCommands, ObjectId, ObjectPlanes, ObjectProvenance,
    ObjectRow, QuarantineItemId, QuarantineRow, RegistrationId, RegistrationRow, SessionId,
    SessionLinkRow, SessionRow, Status,
};
use crate::store::{StoreRead, StoreResult, StoreTx};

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
    for (key, value) in &s.meta {
        if key.starts_with("preserve.") {
            meta.push(row(json!({"key":key,"value":value})));
        }
    }
    t.insert("meta".to_owned(), meta);
    t.insert(
        "sessions".to_owned(),
        s.sessions
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "harness": x.harness.as_str(),
                    "harness_session_id": x.harness_session_id, "instance_id": x.instance_id,
                    "start_cwd": x.start_cwd,
                    "start_source": opt(x.start_source.as_ref()),
                    "transcript_path": x.transcript_path, "liveness": x.liveness.as_str(),
                    "started_at": x.started_at, "ended_at": x.ended_at,
                    "harness_pid": x.harness_pid, "harness_pid_started": x.harness_pid_started,
                    "liveness_checked_at": x.liveness_checked_at,
                    "end_reason": x.end_reason, "last_event_at": x.last_event_at,
                    "last_fyi_at": x.last_fyi_at,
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
                    "created_at": s.link_time(x),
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
                    "delete_command": x.commands.delete_command,
                    "check_command": x.commands.check_command,
                    "check_timeout_ms": x.commands.check_timeout_ms,
                    "close_verified": opt(x.close.verified.as_ref()),
                    "close_rule": x.close.rule,
                    "close_prior_status": opt(x.close.prior_status.as_ref()),
                    "close_bypass": i64::from(x.close.bypass),
                    "revision": x.revision,
                    "lifetime": x.lifetime,
                    "validation_reason": opt(x.provenance.validation_reason.as_ref()),
                    "creation_sha": x.provenance.creation_sha,
                    "repo_common_dir": x.provenance.repo_common_dir,
                    "creation_proving": i64::from(x.provenance.creation_proving),
                    "intent": x.planes.intent.as_str(),
                    "observed_state": x.planes.observed_state.as_str(),
                    "observed_confidence": opt(x.planes.observed_confidence.as_ref()),
                    "observed_fingerprint": x.planes.observed_fingerprint,
                    "observed_reason": x.planes.observed_reason,
                    "observed_at": x.planes.observed_at,
                    "ledger_state": x.planes.ledger_state.as_str(),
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
                    "seen_count": x.seen_count, "last_seen_at": x.last_seen_at,
                    "lifetime": x.lifetime,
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
    t.insert(
        "quarantine_items".to_owned(),
        s.quarantine
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "object_id": x.object_id.0,
                    "original_path": x.original_path, "quarantine_path": x.quarantine_path,
                    "method": "rename", "state": x.state.as_str(), "created_at": x.created_at,
                    "moved_at": x.moved_at, "closed_at": x.closed_at,
                    "attempt_token": x.attempt_token, "area_id": x.area_id,
                    "capture_started_at": x.capture_started_at, "verified_at": x.verified_at,
                    "destroy_started_at": x.destroy_started_at,
                    "restore_started_at": x.restore_started_at,
                    "size_bytes": x.size_bytes,
                }))
            })
            .collect(),
    );
    t.insert(
        "backup_refs".to_owned(),
        s.backup_refs
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id.0, "object_id": x.object_id.0,
                    "quarantine_item_id": x.quarantine_item_id.map(|i| i.0),
                    "repo_common_dir": x.repo_common_dir, "ref_name": x.ref_name,
                    "sha": x.sha, "created_at": x.created_at,
                    "state": x.state.as_str(), "closed_at": x.closed_at,
                    "restore_started_at": x.restore_started_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "clean_claims".to_owned(),
        s.claims
            .iter()
            .map(|x| {
                row(json!({
                    "object_id": x.object_id.0, "leader_id": x.leader_id.0,
                    "prior_status": x.prior_status.as_str(), "prior_reason": x.prior_reason,
                    "session_id": x.session_id.map(|i| i.0),
                    "mode": x.mode.map(crate::config::DeleteMode::as_str),
                    "backup_ref": x.backup_ref, "effect_started_at": x.effect_started_at,
                    "created_at": x.created_at,
                }))
            })
            .collect(),
    );
    t.insert(
        "hook_events".to_owned(),
        s.hook_events
            .iter()
            .map(|x| {
                row(json!({
                    "id": x.id, "session_id": x.session_id.map(|i| i.0),
                    "harness": x.harness.as_str(), "event": x.event,
                    "outcome": x.outcome.as_str(), "plugin_version": x.plugin_version,
                    "received_at": x.received_at, "delivery_key": x.delivery_key,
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
        schema_version: CURRENT_SCHEMA_VERSION,
        rows_fit_from: ROWS_FIT_FROM,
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

    /// An integer column with a schema `DEFAULT`, used when it is left out.
    fn int_or(&self, col: &str, default: i64) -> StoreResult<i64> {
        if self.row.get(col).is_none() {
            return Ok(default);
        }
        self.int(col)
    }

    /// A `0`/`1` column whose schema default is `0`.
    fn bool_or_false(&self, col: &str) -> StoreResult<bool> {
        if self.row.get(col).is_none() {
            return Ok(false);
        }
        self.bool(col)
    }

    /// A text column with a schema `DEFAULT`, used when it is left out.
    fn str_or(&self, col: &str, default: &str) -> StoreResult<String> {
        if self.row.get(col).is_none() {
            return Ok(default.to_owned());
        }
        self.str(col)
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
                "instance_id",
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
                "last_fyi_at",
            ])?;
            let id = SessionId(c.int("id")?);
            unique(s.sessions.iter().any(|x| x.id == id), table)?;
            let harness: HarnessSlug = c.parsed("harness")?;
            let hsid = c.str("harness_session_id")?;
            if s.session_by_harness(&harness, &hsid)?.is_some() {
                return Err(constraint(
                    "UNIQUE constraint failed: sessions.harness, sessions.harness_session_id",
                ));
            }
            s.sessions.push(SessionRow {
                id,
                harness,
                harness_session_id: hsid,
                instance_id: c.opt_str("instance_id")?,
                start_cwd: c.opt_str("start_cwd")?,
                start_source: c.opt_parsed("start_source")?,
                transcript_path: c.opt_str("transcript_path")?,
                liveness: c
                    .str_or("liveness", "active")?
                    .parse()
                    .map_err(constraint)?,
                started_at: c.str("started_at")?,
                ended_at: c.opt_str("ended_at")?,
                harness_pid: c.opt_int("harness_pid")?,
                harness_pid_started: c.opt_str("harness_pid_started")?,
                liveness_checked_at: c.opt_str("liveness_checked_at")?,
                end_reason: c.opt_str("end_reason")?,
                last_event_at: c.opt_str("last_event_at")?,
                last_fyi_at: c.opt_str("last_fyi_at")?,
            });
            Ok(())
        }
        "session_links" => {
            c.check(&["src", "dst", "kind", "link_source", "rule", "created_at"])?;
            let link = SessionLinkRow {
                src: SessionId(c.int("src")?),
                dst: SessionId(c.int("dst")?),
                kind: c.str("kind")?,
                link_source: c.str("link_source")?,
                rule: c.str("rule")?,
            };
            // The primitive applies the CHECK and foreign-key rules.
            if s.insert_session_link(&link, &c.str("created_at")?)? {
                Ok(())
            } else {
                Err(constraint(
                    "UNIQUE constraint failed: session_links.src, session_links.dst, session_links.kind",
                ))
            }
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
                "delete_command",
                "check_command",
                "check_timeout_ms",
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
            ])?;
            let id = ObjectId(c.int("id")?);
            unique(s.objects.iter().any(|x| x.id == id), table)?;
            let status: Status = c.parsed("status")?;
            if status == Status::Ready {
                return Err(constraint(
                    "CHECK constraint failed: status IN ('active','blocked','cleaning','quarantined','cleaned','gone','keep')",
                ));
            }
            let type_key = c.str("type")?;
            let locator_key = c.str("locator_key")?;
            if status.is_live_locator() && s.object_by_locator(&type_key, &locator_key)?.is_some() {
                return Err(constraint(
                    "UNIQUE constraint failed: objects.type, objects.locator_key",
                ));
            }
            let revision = c.int_or("revision", 0)?;
            if revision < 0 {
                return Err(constraint("CHECK constraint failed: revision >= 0"));
            }
            let lifetime = c.int_or("lifetime", 0)?;
            if lifetime < 0 {
                return Err(constraint("CHECK constraint failed: lifetime >= 0"));
            }
            let planes = ObjectPlanes {
                intent: c
                    .str_or("intent", "ephemeral")?
                    .parse()
                    .map_err(constraint)?,
                observed_state: c
                    .str_or("observed_state", "unknown")?
                    .parse()
                    .map_err(constraint)?,
                observed_confidence: c.opt_parsed("observed_confidence")?,
                observed_fingerprint: c.opt_str("observed_fingerprint")?,
                observed_reason: c.opt_str("observed_reason")?,
                observed_at: c.opt_str("observed_at")?,
                ledger_state: c
                    .str_or("ledger_state", "none")?
                    .parse()
                    .map_err(constraint)?,
            };
            planes.validate().map_err(constraint)?;
            s.objects.push(ObjectRow {
                id,
                type_key,
                subtype: c.opt_str("subtype")?,
                locator_key,
                locator_json: c.str("locator_json")?,
                status,
                orphaned: c.bool_or_false("orphaned")?,
                needs_validation: c.bool_or_false("needs_validation")?,
                status_checked_at: c.str("status_checked_at")?,
                status_reason: c.str("status_reason")?,
                created_at: c.str("created_at")?,
                updated_at: c.str("updated_at")?,
                commands: ObjectCommands {
                    delete_command: c.opt_str("delete_command")?,
                    check_command: c.opt_str("check_command")?,
                    check_timeout_ms: c.opt_int("check_timeout_ms")?,
                },
                close: CloseMetadata {
                    verified: c.opt_parsed("close_verified")?,
                    rule: c.opt_str("close_rule")?,
                    prior_status: c.opt_parsed("close_prior_status")?,
                    bypass: c.bool_or_false("close_bypass")?,
                },
                revision,
                lifetime,
                provenance: ObjectProvenance {
                    validation_reason: c.opt_parsed("validation_reason")?,
                    creation_sha: c.opt_str("creation_sha")?,
                    repo_common_dir: c.opt_str("repo_common_dir")?,
                    creation_proving: c.bool_or_false("creation_proving")?,
                },
                planes,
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
                "seen_count",
                "last_seen_at",
                "lifetime",
            ])?;
            let id = RegistrationId(c.int("id")?);
            unique(s.registrations.iter().any(|x| x.id == id), table)?;
            let object_id = ObjectId(c.int("object_id")?);
            let session_id = c.opt_int("session_id")?.map(SessionId);
            s.require_object(object_id)?;
            s.require_session(session_id)?;
            let seen_count = c.int_or("seen_count", 1)?;
            if seen_count < 1 {
                return Err(constraint("CHECK constraint failed: seen_count >= 1"));
            }
            let lifetime = c.int_or("lifetime", 0)?;
            if lifetime < 0 {
                return Err(constraint("CHECK constraint failed: lifetime >= 0"));
            }
            s.registrations.push(RegistrationRow {
                id,
                object_id,
                session_id,
                source: c.parsed("source")?,
                origin: c.str("origin")?,
                created_at: c.str("created_at")?,
                seen_count,
                last_seen_at: c.opt_str("last_seen_at")?,
                lifetime,
            });
            Ok(())
        }
        "notes" => {
            c.check(&["id", "object_id", "session_id", "body", "created_at"])?;
            let _ = c.opt_int("id")?;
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
            if c.str("kind")? != "depends_on" {
                return Err(constraint("CHECK constraint failed: kind = 'depends_on'"));
            }
            // The primitive applies the self-link and foreign-key rules.
            if s.insert_object_link(src, dst, &c.str("created_at")?)? {
                Ok(())
            } else {
                Err(constraint(
                    "UNIQUE constraint failed: object_links.src, object_links.dst, object_links.kind",
                ))
            }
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
            let kind: crate::model::BlockerKind = c.parsed("kind")?;
            let last_result = c.opt_str("last_result")?;
            if last_result
                .as_deref()
                .is_some_and(|r| !["true", "false", "unknown"].contains(&r))
            {
                return Err(constraint("CHECK constraint failed: last_result"));
            }
            if kind == crate::model::BlockerKind::Checked
                && (c.opt_str("condition")?.is_none() || c.opt_str("reference")?.is_none())
            {
                return Err(constraint(
                    "CHECK constraint failed: kind = 'agent' OR (condition IS NOT NULL AND reference IS NOT NULL)",
                ));
            }
            s.blockers.push(BlockerRow {
                id,
                object_id,
                kind,
                condition: c.opt_parsed("condition")?,
                reference: c.opt_str("reference")?,
                text: c.opt_str("text")?,
                state: c.str_or("state", "open")?.parse().map_err(constraint)?,
                last_result,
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
                detail: c.str_or("detail", "{}")?,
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
                "delivery_key",
            ])?;
            let id = c.int("id")?;
            unique(s.hook_events.iter().any(|x| x.id == Some(id)), table)?;
            let session_id = c.opt_int("session_id")?.map(SessionId);
            s.require_session(session_id)?;
            let outcome: crate::model::HookOutcome = c.parsed("outcome")?;
            let delivery_key = c.opt_str("delivery_key")?;
            if delivery_key.is_some() && outcome != crate::model::HookOutcome::Ok {
                return Err(constraint(
                    "CHECK constraint failed: hook_events.delivery_key requires outcome = 'ok'",
                ));
            }
            if let Some(ref key) = delivery_key
                && s.hook_events
                    .iter()
                    .any(|x| x.delivery_key.as_deref() == Some(key.as_str()))
            {
                return Err(constraint(
                    "UNIQUE constraint failed: hook_events.delivery_key",
                ));
            }
            s.hook_events.push(HookEventRow {
                id: Some(id),
                session_id,
                harness: c.parsed("harness")?,
                event: c.str("event")?,
                outcome,
                plugin_version: c.opt_str("plugin_version")?,
                received_at: c.str("received_at")?,
                delivery_key,
            });
            Ok(())
        }
        "quarantine_items" => {
            c.check(&[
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
            ])?;
            if c.str("method")? != "rename" {
                return Err(constraint(
                    "the in-memory store holds only quarantine_items with method 'rename'",
                ));
            }
            let id = QuarantineItemId(c.int("id")?);
            unique(s.quarantine.iter().any(|x| x.id == id), table)?;
            let object_id = ObjectId(c.int("object_id")?);
            s.require_object(object_id)?;
            let q = QuarantineRow {
                id,
                object_id,
                original_path: c.str("original_path")?,
                quarantine_path: c.str("quarantine_path")?,
                state: c.parsed("state")?,
                created_at: c.str("created_at")?,
                moved_at: c.opt_str("moved_at")?,
                closed_at: c.opt_str("closed_at")?,
                attempt_token: c.opt_str("attempt_token")?,
                area_id: c.opt_str("area_id")?,
                capture_started_at: c.opt_str("capture_started_at")?,
                verified_at: c.opt_str("verified_at")?,
                destroy_started_at: c.opt_str("destroy_started_at")?,
                restore_started_at: c.opt_str("restore_started_at")?,
                size_bytes: c.opt_int("size_bytes")?,
            };
            if q.state.is_live()
                && s.quarantine
                    .iter()
                    .any(|x| x.object_id == object_id && x.state.is_live())
            {
                return Err(crate::store::live_row_taken(object_id));
            }
            s.quarantine.push(q);
            Ok(())
        }
        "backup_refs" => {
            c.check(&[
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
            ])?;
            let id = BackupRefId(c.int("id")?);
            unique(s.backup_refs.iter().any(|x| x.id == id), table)?;
            let object_id = ObjectId(c.int("object_id")?);
            let quarantine_item_id = c.opt_int("quarantine_item_id")?.map(QuarantineItemId);
            s.require_object(object_id)?;
            s.require_quarantine_item(quarantine_item_id)?;
            s.backup_refs.push(BackupRefRow {
                id,
                object_id,
                quarantine_item_id,
                repo_common_dir: c.str("repo_common_dir")?,
                ref_name: c.str("ref_name")?,
                sha: c.str("sha")?,
                created_at: c.str("created_at")?,
                state: c.str_or("state", "held")?.parse().map_err(constraint)?,
                closed_at: c.opt_str("closed_at")?,
                restore_started_at: c.opt_str("restore_started_at")?,
            });
            Ok(())
        }
        "clean_claims" => {
            c.check(&[
                "object_id",
                "leader_id",
                "prior_status",
                "prior_reason",
                "session_id",
                "mode",
                "backup_ref",
                "effect_started_at",
                "created_at",
            ])?;
            let claim = ClaimRow {
                object_id: ObjectId(c.int("object_id")?),
                leader_id: ObjectId(c.int("leader_id")?),
                prior_status: c.parsed("prior_status")?,
                prior_reason: c.str("prior_reason")?,
                session_id: c.opt_int("session_id")?.map(SessionId),
                mode: c.opt_parsed("mode")?,
                backup_ref: c.opt_str("backup_ref")?,
                effect_started_at: c.opt_str("effect_started_at")?,
                created_at: c.str("created_at")?,
            };
            s.insert_claim(&claim)
        }
        _ => Err(constraint(format!(
            "the in-memory store holds no {table} rows"
        ))),
    }
}

/// An import failure: the file's rows do not fit the schema (`BROT201`,
/// like a bad header).
fn bad_row(e: BrotError) -> BrotError {
    BrotError {
        code: crate::error::ErrorCode::Usage,
        message: format!(
            "the import file's rows do not fit the schema: {}",
            e.message
        ),
        hint: e.hint,
        details: e.details,
    }
}

pub(super) fn import_tables(s: &mut State, tables: &Tables) -> StoreResult<()> {
    import_all(s, tables).map_err(bad_row)
}

fn import_all(s: &mut State, tables: &Tables) -> StoreResult<()> {
    crate::dbio::validate_import_tables(tables, CURRENT_SCHEMA_VERSION)?;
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
    s.quarantine.sort_by_key(|x| x.id);
    s.backup_refs.sort_by_key(|x| x.id);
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
        ("backup_refs", s.backup_refs.iter().map(|x| x.id.0).max()),
    ];
    for (table, top) in tops {
        raise_floor(s, table, top.unwrap_or(0));
    }
    let ids: std::collections::HashSet<ObjectId> = ids.iter().copied().collect();
    let gone = |o: &ObjectId| ids.contains(o);
    s.actions
        .retain(|a| !a.object_id.as_ref().is_some_and(gone));
    s.registrations.retain(|r| !gone(&r.object_id));
    s.notes.retain(|n| !gone(&n.object_id));
    s.object_links.retain(|l| !gone(&l.src) && !gone(&l.dst));
    s.blockers.retain(|b| !gone(&b.object_id));
    s.backup_refs.retain(|b| !gone(&b.object_id));
    s.quarantine.retain(|q| !gone(&q.object_id));
    s.claims
        .retain(|c| !gone(&c.object_id) && !gone(&c.leader_id));
    s.objects.retain(|o| !gone(&o.id));
    Ok(())
}
