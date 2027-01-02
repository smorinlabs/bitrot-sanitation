//! `db export`, `db import`, `db prune` (NFR-STO-4, 7; design §12.1).

use std::collections::BTreeMap;

use serde::Serialize;

use serde_json::json;

use super::{ObjectSummary, Services, UNATTRIBUTED_HINT, usage};
use crate::context::Caller;
use crate::dbio::{
    Dump, FORMAT, FORMAT_VERSION, KeepReason, PRUNE_IN_PROGRESS, delete_plan, prune_plan,
};
use crate::error::{BrotError, ErrorCode};
use crate::model::{Action, ActionId, ObjectId, format_ts};
use crate::ports::DumpFiles;
use crate::store::{self, StoreRead};

/// What `db import` loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Rows inserted, by table (`meta` is never imported).
    pub rows: BTreeMap<String, usize>,
    /// When the export was written.
    pub exported_at: String,
    /// The exporting database's machine ID.
    pub source_machine_id: String,
    /// The `import` action-log entry.
    pub action: ActionId,
    /// Objects whose check command was dropped: an imported command never
    /// runs until a human sets it on this machine (FR-CLOUD-7a).
    pub check_commands_dropped: Vec<ObjectId>,
}

/// `db prune`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneRequest {
    /// `--cleaned-before`: objects whose last action is before this go.
    pub cutoff: jiff::Timestamp,
    /// `--dry-run`: list only, write nothing.
    pub dry_run: bool,
    /// `-y/--yes`: consent for a real prune.
    pub yes: bool,
}

/// An object `db prune` kept although it qualified, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeptView {
    /// The object.
    pub id: ObjectId,
    /// Why it was kept.
    pub reason: KeepReason,
}

/// What `db prune` deleted, or would delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PruneReport {
    /// Whether this was `--dry-run`.
    pub dry_run: bool,
    /// The cutoff, RFC 3339 UTC.
    pub cutoff: String,
    /// The objects pruned (or that would be), as they were.
    pub objects: Vec<ObjectSummary>,
    /// Objects that qualified but were kept.
    pub kept: Vec<KeptView>,
    /// The export written before deleting (absent for a dry run or when
    /// nothing qualified).
    pub export: Option<String>,
}

impl Services<'_> {
    fn dump_from(&self, snapshot: crate::dbio::Snapshot, machine_id: String) -> Dump {
        let mut tables = snapshot.tables;
        if let Some(meta) = tables.get_mut("meta") {
            meta.retain(|r| {
                // Local delivery rights must never travel in a database dump.
                r.get("key")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|key| {
                        key != PRUNE_IN_PROGRESS
                            && !key.starts_with("watch.v1.")
                            && !key.starts_with("preserve.grant.")
                    })
            });
        }
        Dump {
            format: FORMAT.to_owned(),
            format_version: FORMAT_VERSION,
            schema_version: snapshot.schema_version,
            brot_version: self.host.brot_version.clone(),
            exported_at: self.now(),
            machine_id,
            tables,
        }
    }

    /// `db export`: every table, from one consistent read.
    ///
    /// # Errors
    /// Storage failure.
    pub fn db_export(&self) -> Result<Dump, BrotError> {
        let (snapshot, machine_id) =
            store::read(self.store, |r| Ok((r.snapshot()?, r.machine_id()?)))?;
        Ok(self.dump_from(snapshot, machine_id))
    }

    /// `db import`: load an export into an empty database. The target keeps
    /// its own `meta` (machine ID, creation facts): an import moves records
    /// between machines (OOS-7), not the database's identity. Only the
    /// ID floors and validated holds for imported recovery records travel.
    /// Executable permissions and watches stay local.
    ///
    /// # Errors
    /// `BROT201` for a schema mismatch or a non-empty database; storage
    /// failure.
    pub fn db_import(&self, caller: &Caller, dump: &Dump) -> Result<ImportReport, BrotError> {
        crate::dbio::check_ids(&dump.tables)?;
        // A caller that may not set a delete command may not import one
        // either (design §11; P06 review F9).
        let carries_delete = dump
            .tables
            .get("objects")
            .into_iter()
            .flatten()
            .any(|r| r.get("delete_command").is_some_and(|v| !v.is_null()));
        if carries_delete && !caller.source.is_explicit() {
            return Err(BrotError::new(
                ErrorCode::TrustRefused,
                format!(
                    "{} {} caller cannot import delete commands; an agent or a human must",
                    caller.source.article(),
                    caller.source
                ),
            )
            .with_hint("run the import from an agent session or a terminal"));
        }
        let mut tables = dump.tables.clone();
        // Recovery holds convey no rights. Never import grants or unrelated
        // meta keys, including those in a hand-authored dump.
        let hold_rows: BTreeMap<_, _> = tables
            .get("meta")
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let key = r.get("key")?.as_str()?;
                let value = r.get("value")?.as_str()?;
                ((key.starts_with("preserve.hold.") || key.starts_with("preserve.pending."))
                    && !value.is_empty())
                .then(|| (key.to_owned(), value.to_owned()))
            })
            .collect();
        if let Some(meta) = tables.get_mut("meta") {
            meta.retain(|r| crate::dbio::id_floor(r).is_some());
        }
        // Check target schema bounds BEFORE version-aware validation/transform
        // so unsupported schema versions always report the schema-range error.
        let target_bounds = store::read(self.store, |r| {
            let target = r.snapshot()?;
            Ok((target.rows_fit_from, target.schema_version))
        })?;
        let fits = target_bounds.0..=target_bounds.1;
        if !fits.contains(&dump.schema_version) {
            return Err(usage(format!(
                "the export is at schema v{} but this database takes v{} to v{}",
                dump.schema_version, target_bounds.0, target_bounds.1
            ))
            .with_hint("import with the brot version that wrote the export"));
        }

        // Exact ADR-0001 §2.4 item 5 `db import` execution order:
        // 1. Version-aware table validation.
        crate::dbio::validate_import_tables(&tables, dump.schema_version)?;
        // 2. If `schema_version < 14`: run v14 PR locator normalization & merge.
        let mut rekey = if dump.schema_version < 14 {
            crate::dbio::rekey_v14_tables(&mut tables)?
        } else {
            crate::dbio::RekeyV14Report::default()
        };
        // 3. If `schema_version < 16`: run shared v16 three-plane backfill Steps 1–4.
        // 4. If `schema_version >= 16`: validate all 7 plane columns + M6 CHECK +
        //    `derive_status` agreement + cross-table integrity in both stores.
        let import_now = self.now();
        if dump.schema_version < 16 {
            crate::dbio::backfill_v16_tables(&mut tables, &self.host.brot_version, &import_now)?;
        } else {
            crate::dbio::validate_v16_semantic_integrity(&tables)?;
        }
        // 5. AFTER Step 3: P36 Q1 imported-row provenance pass — imported rows
        //    never carry source-machine `creation_proving` or `hook-capture`
        //    auto-eligibility into the target machine; any imported row with
        //    `needs_validation != 0` is explicitly stamped `imported`.
        if let Some(objects) = tables.get_mut("objects") {
            for row in objects.iter_mut() {
                row.insert(
                    "creation_proving".to_owned(),
                    serde_json::Value::from(0_i64),
                );
                let nv = row
                    .get("needs_validation")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                if nv != 0 {
                    row.insert(
                        "validation_reason".to_owned(),
                        serde_json::Value::String(
                            crate::model::ValidationReason::Imported.as_str().to_owned(),
                        ),
                    );
                }
            }
        }
        // 6. On EVERY import (`v1`–`v15` AND `>= 16`), scan imported PR rows
        //    (live and historical) and reconstruct `meta['rekey.v14']` whenever
        //    any non-canonical PR alias exists so alias protection never disables.
        crate::dbio::reconstruct_rekey_v14_collisions(&tables, &mut rekey);
        let dropped = drop_check_commands(&mut tables);
        let dropped_ids: Vec<ObjectId> = dropped.iter().map(|(id, _)| *id).collect();
        let rows: BTreeMap<String, usize> = tables
            .iter()
            .filter(|(k, _)| k.as_str() != "meta")
            .map(|(k, v)| (k.clone(), v.len()))
            .collect();
        store::write(self.store, |tx| {
            let target = tx.snapshot()?;
            let fits = target.rows_fit_from..=target.schema_version;
            if !fits.contains(&dump.schema_version) {
                return Err(usage(format!(
                    "the export is at schema v{} but this database takes v{} to v{}",
                    dump.schema_version, target.rows_fit_from, target.schema_version
                ))
                .with_hint("import with the brot version that wrote the export"));
            }
            if !target.is_empty() {
                return Err(usage(
                    "the database is not empty; import only loads into an empty one",
                )
                .with_hint("point BROT_DB at a new file, import, then switch to it"));
            }
            tx.import_tables(&tables)?;
            if !hold_rows.is_empty() {
                let mut keys: Vec<_> = tx
                    .backup_refs(&[crate::model::BackupRefState::Held])?
                    .into_iter()
                    .map(|b| format!("preserve.hold.{}.{}", b.id, b.sha))
                    .collect();
                keys.extend(
                    tx.claims(None)?
                        .into_iter()
                        .filter(|c| c.object_id == c.leader_id)
                        .map(|c| format!("preserve.pending.{}", c.object_id)),
                );
                for key in keys {
                    if let Some(value) = hold_rows.get(&key) {
                        if !std::path::Path::new(value).is_absolute()
                            || value.chars().any(char::is_control)
                        {
                            return Err(usage("invalid protected recovery path"));
                        }
                        tx.meta_set(&key, value)?;
                    }
                }
            }
            if !rekey.is_empty()
                && let Ok(summary) = serde_json::to_string(&rekey)
            {
                tx.meta_set(crate::dbio::REKEY_V14_META_KEY, &summary)?;
            }
            let now = import_now.clone();
            let actor = self.actor(tx, caller, &now)?;
            let mut detail = json!({
                "exported_at": dump.exported_at,
                "source_machine_id": dump.machine_id,
                "source_brot_version": dump.brot_version,
                "rows": rows,
                "check_commands_dropped": dropped
                    .iter()
                    .map(|(id, argv)| json!({"object": id, "check_command": argv}))
                    .collect::<Vec<_>>(),
            });
            if !rekey.is_empty()
                && let Some(obj) = detail.as_object_mut()
            {
                obj.insert("rekey_v14".to_owned(), json!(rekey));
            }
            let action = self.log(tx, &actor, Action::Import, None, &detail, &now)?;
            Ok(ImportReport {
                rows: rows.clone(),
                exported_at: dump.exported_at.clone(),
                source_machine_id: dump.machine_id.clone(),
                action,
                check_commands_dropped: dropped_ids.clone(),
            })
        })
    }

    /// `db prune` (NFR-STO-7): plan from one read, save a full export, then
    /// delete in one write transaction only the objects that were in that
    /// export and still qualify. The `prune` entry is appended before the
    /// deletes, so its ID follows every existing entry.
    ///
    /// # Errors
    /// `BROT205` without `yes`; `BROT402` for a `hook` or `unattributed`
    /// caller; `BROT101` when the export cannot be saved (nothing is
    /// deleted then); storage failure.
    pub fn db_prune(
        &self,
        caller: &Caller,
        req: &PruneRequest,
        files: &dyn DumpFiles,
    ) -> Result<PruneReport, BrotError> {
        if !req.dry_run {
            if !req.yes {
                return Err(BrotError::new(
                    ErrorCode::ConsentUnavailable,
                    "db prune deletes records and needs consent",
                )
                .with_hint("rerun with --yes, or with --dry-run to list what it would delete"));
            }
            if !caller.source.is_explicit() {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    format!(
                        "{} {} caller cannot prune; an agent or a human must",
                        caller.source.article(),
                        caller.source
                    ),
                )
                .with_hint(UNATTRIBUTED_HINT));
            }
        }
        let cutoff = format_ts(req.cutoff);
        let (snapshot, machine_id, plan, objects) = store::read(self.store, |r| {
            let snapshot = r.snapshot()?;
            let plan = prune_plan(&snapshot.tables, &cutoff);
            let objects = summaries(r, &plan.prune)?;
            Ok((snapshot, r.machine_id()?, plan, objects))
        })?;
        let kept = plan
            .kept
            .iter()
            .map(|(id, reason)| KeptView {
                id: *id,
                reason: *reason,
            })
            .collect();
        let mut report = PruneReport {
            dry_run: req.dry_run,
            cutoff: cutoff.clone(),
            objects,
            kept,
            export: None,
        };
        if req.dry_run || plan.prune.is_empty() {
            return Ok(report);
        }
        let exported = snapshot.tables.clone();
        let bytes = self.dump_from(snapshot, machine_id).to_json();
        let path = files.save_backup(&bytes).map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("saving the pre-prune export failed: {e}; nothing was pruned"),
            )
        })?;
        let export = path.display().to_string();
        let (objects, spared) = store::write(self.store, |tx| {
            let current = tx.snapshot()?.tables;
            // Delete only what the export holds exactly, closed against the
            // keep rules: an object spared here keeps what it points at.
            let final_plan = delete_plan(&exported, &current, &plan.prune, &cutoff, &mut 0);
            let ids = final_plan.prune;
            let objects = summaries(tx, &ids)?;
            let now = self.now();
            let actor = self.actor(tx, caller, &now)?;
            self.log(
                tx,
                &actor,
                Action::Prune,
                None,
                &json!({ "cutoff": cutoff, "export": export, "objects": ids }),
                &now,
            )?;
            tx.prune_objects(&ids)?;
            Ok((objects, final_plan.kept))
        })?;
        report.objects = objects;
        report.kept.extend(
            spared
                .into_iter()
                .map(|(id, reason)| KeptView { id, reason }),
        );
        report.kept.sort_by_key(|k| k.id);
        report.export = Some(export);
        Ok(report)
    }
}

/// Clear `check_command` and `check_timeout_ms` on every exported object
/// row (design §11, as built P06): a check command is run by brot, so one
/// written on another machine, or edited in the file, must not run here
/// until a human sets it again (FR-CLOUD-7a). Returns each object whose
/// command was dropped, with the command as exported (`null` when it was
/// not JSON), for the `import` action and the report. The delete command
/// stays: it is only ever printed.
fn drop_check_commands(tables: &mut crate::dbio::Tables) -> Vec<(ObjectId, serde_json::Value)> {
    let mut dropped = Vec::new();
    for row in tables.get_mut("objects").into_iter().flatten() {
        let command = row.remove("check_command");
        row.remove("check_timeout_ms");
        let Some(command) = command.filter(|v| !v.is_null()) else {
            continue;
        };
        let argv = command
            .as_str()
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or(serde_json::Value::Null);
        if let Some(id) = row.get("id").and_then(serde_json::Value::as_i64) {
            dropped.push((ObjectId(id), argv));
        }
    }
    dropped
}

fn summaries(r: &dyn StoreRead, ids: &[ObjectId]) -> Result<Vec<ObjectSummary>, BrotError> {
    let import = r.newest_action(crate::model::Action::Import)?;
    ids.iter()
        .filter_map(|id| r.object(*id).transpose())
        .map(|o| super::summary_with(r, &o?, import.as_ref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::context::SessionRef;
    use crate::dbio::{Snapshot, Tables};
    use crate::fakes::{FakeDumpFiles, FakeFs, FakeGit, FixedClock};
    use crate::model::{Action, Harness, Source, Status};
    use crate::ports::Ports;
    use crate::service::{HostFacts, RegisterRequest};
    use crate::store::{InMemoryStore, Store, read};
    use crate::types::{RawLocator, builtin_registry};

    struct World {
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
        types: crate::types::TypeRegistry,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/w");
            Self {
                fs,
                git: FakeGit::new(),
                clock: FixedClock::default_start(),
                host: HostFacts {
                    hostname: "host-a".to_owned(),
                    os_user: "sam".to_owned(),
                    brot_version: "0.3.0".to_owned(),
                },
                types: builtin_registry(),
            }
        }

        fn svc<'a>(&'a self, store: &'a dyn Store) -> Services<'a> {
            Services {
                store,
                types: &self.types,
                ports: Ports {
                    fs: &self.fs,
                    git: &self.git,
                },
                clock: &self.clock,
                host: &self.host,
            }
        }
    }

    fn agent() -> Caller {
        Caller {
            session: Some(SessionRef::from_harness(Harness::ClaudeCode, "s-1")),
            source: Source::Agent,
        }
    }

    fn unattributed() -> Caller {
        Caller {
            session: None,
            source: Source::Unattributed,
        }
    }

    fn register(svc: &Services<'_>, name: &str, exists: bool, w: &World) -> ObjectId {
        let path = format!("/w/{name}");
        if exists {
            w.fs.file(&path);
        }
        svc.register(
            &agent(),
            &RegisterRequest {
                type_key: "file".to_owned(),
                raw: RawLocator::new(path, PathBuf::from("/w")),
                origin: "argv:test".to_owned(),
                note: Some(format!("note on {name}")),
                blockers: Vec::new(),
            },
        )
        .expect("register")
        .object
        .id
    }

    /// Objects 1 and 2 cleaned, 3 active.
    fn seeded(w: &World, store: &dyn Store) -> (ObjectId, ObjectId, ObjectId) {
        let svc = w.svc(store);
        let a = register(&svc, "a", false, w);
        let b = register(&svc, "b", false, w);
        let c = register(&svc, "c", true, w);
        svc.object_mark_cleaned(&agent(), a, None, crate::service::NO_CHECKS)
            .expect("clean a");
        svc.object_mark_cleaned(&agent(), b, None, crate::service::NO_CHECKS)
            .expect("clean b");
        (a, b, c)
    }

    fn snap(store: &dyn Store) -> Snapshot {
        read(store, |r| r.snapshot()).expect("snapshot")
    }

    fn after() -> jiff::Timestamp {
        "2026-11-13T00:00:00Z".parse().expect("ts")
    }

    fn without_import(t: &Tables, import: ActionId) -> Tables {
        let mut t: Tables = t
            .iter()
            .filter(|(k, _)| *k != "meta")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(rows) = t.get_mut("action_log") {
            rows.retain(|r| r.get("id").and_then(serde_json::Value::as_i64) != Some(import.0));
        }
        t
    }

    #[test]
    fn export_then_import_round_trips_every_row() {
        let w = World::new();
        let from = InMemoryStore::with_machine_id("source-machine");
        seeded(&w, &from);
        let dump = w.svc(&from).db_export().expect("export");
        assert_eq!(dump.format, crate::dbio::FORMAT);
        assert_eq!(dump.machine_id, "source-machine");
        assert_eq!(dump.brot_version, "0.3.0");
        let dump = Dump::from_json(&dump.to_json()).expect("file round-trips");

        let to = InMemoryStore::new();
        let report = w.svc(&to).db_import(&agent(), &dump).expect("import");
        assert_eq!(report.source_machine_id, "source-machine");
        assert_eq!(report.rows["objects"], 3);
        assert!(!report.rows.contains_key("meta"));
        let got = snap(&to);
        // The target keeps its own identity; everything else matches, plus
        // the import's own action-log entry.
        assert_eq!(got.tables["meta"][0]["value"], InMemoryStore::MACHINE_ID);
        let mut expected = dump.tables.clone();
        expected.remove("meta");
        assert_eq!(without_import(&got.tables, report.action), expected);
        let import = read(&to, |r| r.actions(None)).expect("actions");
        let last = import.last().expect("an action");
        assert_eq!(last.action, Action::Import);
        assert_eq!(last.id, Some(report.action));
    }

    /// Review F9: a caller that may not set a delete command (hook,
    /// unattributed) may not import one either: `BROT402`, nothing loaded.
    #[test]
    fn importing_delete_commands_needs_an_explicit_caller() {
        let w = World::new();
        let from = InMemoryStore::new();
        let (_, _, c) = seeded(&w, &from);
        crate::store::write(&from, |tx| {
            tx.set_commands(
                c,
                &crate::model::ObjectCommands {
                    delete_command: Some(r#"["gcloud","delete","x"]"#.to_owned()),
                    ..crate::model::ObjectCommands::default()
                },
                "2026-11-12T09:00:00.000Z",
            )
        })
        .expect("seed");
        let dump = w.svc(&from).db_export().expect("export");
        for source in [Source::Unattributed, Source::Hook] {
            let to = InMemoryStore::new();
            let caller = Caller {
                session: None,
                source,
            };
            let e = w.svc(&to).db_import(&caller, &dump).expect_err("refused");
            assert_eq!(e.code, ErrorCode::TrustRefused, "{source:?}");
            // Final review W5: an import needs an empty database, so there
            // is no session to name.
            assert_eq!(
                e.hint.as_deref(),
                Some("run the import from an agent session or a terminal")
            );
            assert!(
                e.message
                    .starts_with(&format!("{} {source} caller", source.article())),
                "{e:?}"
            );
            assert!(snap(&to).is_empty(), "nothing loads");
        }
        let plain = w
            .svc(&InMemoryStore::new())
            .db_export()
            .expect("empty export");
        let to = InMemoryStore::new();
        w.svc(&to)
            .db_import(&unattributed(), &plain)
            .expect("no delete command: any caller may import");
        let to = InMemoryStore::new();
        w.svc(&to).db_import(&agent(), &dump).expect("an agent may");
    }

    /// P06: an imported check command never runs on this machine until a
    /// human sets it here (FR-CLOUD-7a): import drops it, says so in the
    /// report and the `import` action, and keeps the delete command.
    #[test]
    fn import_drops_check_commands_and_says_so() {
        let w = World::new();
        let from = InMemoryStore::with_machine_id("source-machine");
        let (a, _, c) = seeded(&w, &from);
        let commands = crate::model::ObjectCommands {
            delete_command: Some(r#"["gcloud","run","services","delete","api"]"#.to_owned()),
            check_command: Some(r#"["/Users/you/bin/check-api-gone","api"]"#.to_owned()),
            check_timeout_ms: Some(5000),
        };
        crate::store::write(&from, |tx| {
            tx.set_commands(c, &commands, "2026-11-12T09:00:00.000Z")
        })
        .expect("seed commands");
        let dump = w.svc(&from).db_export().expect("export");
        let exported = &dump.tables["objects"][2];
        assert_eq!(
            exported["check_command"],
            commands.check_command.clone().unwrap()
        );
        assert_eq!(exported["check_timeout_ms"], 5000, "export keeps them");

        let to = InMemoryStore::new();
        let report = w.svc(&to).db_import(&agent(), &dump).expect("import");
        let row = read(&to, |r| r.object(c)).expect("read").expect("object");
        assert_eq!(row.commands.check_command, None);
        assert_eq!(row.commands.check_timeout_ms, None);
        assert_eq!(row.commands.delete_command, commands.delete_command);
        assert_eq!(report.check_commands_dropped, vec![c]);
        let untouched = read(&to, |r| r.object(a)).expect("read").expect("object");
        assert_eq!(untouched.commands, crate::model::ObjectCommands::default());
        let import = read(&to, |r| r.actions(None)).expect("actions");
        let detail: serde_json::Value =
            serde_json::from_str(&import.last().expect("an action").detail).expect("json");
        assert_eq!(detail["check_commands_dropped"][0]["object"], c.to_string());
        assert_eq!(
            detail["check_commands_dropped"][0]["check_command"],
            serde_json::json!(["/Users/you/bin/check-api-gone", "api"]),
            "the dropped command is kept in the log for a human to re-set"
        );
    }

    #[test]
    fn import_into_a_non_empty_database_is_refused_and_writes_nothing() {
        let w = World::new();
        let from = InMemoryStore::new();
        seeded(&w, &from);
        let dump = w.svc(&from).db_export().expect("export");
        let to = InMemoryStore::new();
        register(&w.svc(&to), "z", true, &w);
        let before = snap(&to);
        let e = w.svc(&to).db_import(&agent(), &dump).expect_err("refused");
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(e.message.contains("not empty"), "{}", e.message);
        assert_eq!(snap(&to), before);
    }

    #[test]
    fn import_refuses_ids_and_floors_above_two_to_the_53() {
        let w = World::new();
        let from = InMemoryStore::new();
        seeded(&w, &from);
        let dump = w.svc(&from).db_export().expect("export");
        let too_big = serde_json::json!(9_223_372_036_854_775_807_i64);

        let mut floor = dump.clone();
        floor.tables.get_mut("meta").expect("meta").push(
            serde_json::json!({ "key": "id_floor.objects", "value": too_big.to_string() })
                .as_object()
                .expect("row")
                .clone(),
        );
        let mut id = dump.clone();
        id.tables.get_mut("objects").expect("objects")[0].insert(
            "id".to_owned(),
            serde_json::json!(9_007_199_254_740_993_i64),
        );
        // Exactly 2^53 is refused too: it would leave no room for one more ID.
        let with_floor = |value: i64| {
            let mut d = dump.clone();
            d.tables.get_mut("meta").expect("meta").push(
                serde_json::json!({ "key": "id_floor.objects", "value": value.to_string() })
                    .as_object()
                    .expect("row")
                    .clone(),
            );
            d
        };
        let mut id_at_max = dump.clone();
        id_at_max.tables.get_mut("objects").expect("objects")[0]
            .insert("id".to_owned(), serde_json::json!(1_i64 << 53));
        for (bad, what) in [
            (floor, "id_floor.objects"),
            (id, "objects.id"),
            (with_floor(1 << 53), "id_floor.objects"),
            (id_at_max, "objects.id"),
        ] {
            let to = InMemoryStore::new();
            let e = w.svc(&to).db_import(&agent(), &bad).expect_err("refused");
            assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
            assert!(e.message.contains(what), "{}", e.message);
            assert!(snap(&to).is_empty());
        }
        // One below leaves room for exactly one more ID.
        let to = InMemoryStore::new();
        w.svc(&to)
            .db_import(&agent(), &with_floor((1 << 53) - 1))
            .expect("2^53 - 1 is accepted");
    }

    #[test]
    fn import_of_another_schema_version_is_refused() {
        let w = World::new();
        let from = InMemoryStore::new();
        seeded(&w, &from);
        let mut dump = w.svc(&from).db_export().expect("export");
        dump.schema_version += 1;
        let to = InMemoryStore::new();
        let e = w.svc(&to).db_import(&agent(), &dump).expect_err("refused");
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(e.message.contains("schema"), "{}", e.message);
        assert!(snap(&to).is_empty());
    }

    #[test]
    fn dry_run_lists_only_cleaned_and_gone_past_the_cutoff_and_writes_nothing() {
        let w = World::new();
        let store = InMemoryStore::new();
        let (a, b, _) = seeded(&w, &store);
        let files = FakeDumpFiles::default();
        let before = snap(&store);
        let req = PruneRequest {
            cutoff: after(),
            dry_run: true,
            yes: false,
        };
        // A dry run needs neither consent nor an explicit caller.
        let r = w
            .svc(&store)
            .db_prune(&unattributed(), &req, &files)
            .expect("dry run");
        assert!(r.dry_run);
        assert_eq!(r.objects.iter().map(|o| o.id).collect::<Vec<_>>(), [a, b]);
        assert!(r.objects.iter().all(|o| o.status == Status::Cleaned));
        assert_eq!(r.export, None);
        assert_eq!(snap(&store), before, "a dry run writes nothing");
        assert!(files.backups.lock().expect("lock").is_empty());
        // Before every action: nothing qualifies.
        let early = PruneRequest {
            cutoff: "2026-11-12T00:00:00Z".parse().expect("ts"),
            ..req
        };
        assert!(
            w.svc(&store)
                .db_prune(&unattributed(), &early, &files)
                .expect("dry run")
                .objects
                .is_empty()
        );
    }

    #[test]
    fn prune_exports_first_then_deletes() {
        let w = World::new();
        let store = InMemoryStore::new();
        let (a, b, c) = seeded(&w, &store);
        let files = FakeDumpFiles::default();
        let before = w.svc(&store).db_export().expect("export");
        let req = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: true,
        };
        let r = w
            .svc(&store)
            .db_prune(&agent(), &req, &files)
            .expect("prune");
        assert_eq!(r.objects.iter().map(|o| o.id).collect::<Vec<_>>(), [a, b]);
        assert_eq!(r.export.as_deref(), Some("/backups/export-1.json"));
        // The saved export holds every row as it was before the delete.
        let saved = Dump::from_json(&files.backups.lock().expect("lock")[0]).expect("an export");
        assert_eq!(saved.tables, before.tables);
        read(&store, |s| {
            assert!(s.object(a)?.is_none() && s.object(b)?.is_none());
            assert!(s.object(c)?.is_some());
            assert!(s.actions(Some(a))?.is_empty());
            let prune = s
                .actions(None)?
                .into_iter()
                .filter(|x| x.action == Action::Prune)
                .count();
            assert_eq!(prune, 1, "one prune entry");
            Ok(())
        })
        .expect("read");
    }

    #[test]
    fn an_import_keeps_pruned_ids_retired() {
        let w = World::new();
        let from = InMemoryStore::new();
        seeded(&w, &from);
        // Make the highest object prunable too, then prune every cleaned one.
        let top = register(&w.svc(&from), "top", false, &w);
        w.svc(&from)
            .object_mark_cleaned(&agent(), top, None, crate::service::NO_CHECKS)
            .expect("clean");
        let req = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: true,
        };
        w.svc(&from)
            .db_prune(&agent(), &req, &FakeDumpFiles::default())
            .expect("prune");
        let dump = w.svc(&from).db_export().expect("export");
        let to = InMemoryStore::new();
        w.svc(&to).db_import(&agent(), &dump).expect("import");
        let next = register(&w.svc(&to), "next", true, &w);
        assert!(
            next.0 > top.0,
            "{next} reuses an ID pruned before the export"
        );
    }

    #[test]
    fn a_failed_export_deletes_nothing() {
        let w = World::new();
        let store = InMemoryStore::new();
        seeded(&w, &store);
        let files = FakeDumpFiles::default();
        files.fail_backups.store(true, Ordering::SeqCst);
        let before = snap(&store);
        let req = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: true,
        };
        let e = w
            .svc(&store)
            .db_prune(&agent(), &req, &files)
            .expect_err("export failed");
        assert_eq!(e.code, ErrorCode::Io);
        assert!(e.message.contains("nothing was pruned"), "{}", e.message);
        assert_eq!(snap(&store), before);
    }

    #[test]
    fn a_real_prune_needs_consent_and_an_explicit_caller() {
        let w = World::new();
        let store = InMemoryStore::new();
        seeded(&w, &store);
        let files = FakeDumpFiles::default();
        let before = snap(&store);
        let no_yes = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: false,
        };
        assert_eq!(
            w.svc(&store)
                .db_prune(&agent(), &no_yes, &files)
                .expect_err("no consent")
                .code,
            ErrorCode::ConsentUnavailable
        );
        let yes = PruneRequest {
            yes: true,
            ..no_yes
        };
        let e = w
            .svc(&store)
            .db_prune(&unattributed(), &yes, &files)
            .expect_err("unattributed");
        assert_eq!(e.code, ErrorCode::TrustRefused);
        assert!(
            e.message.starts_with("an unattributed caller cannot prune"),
            "{e:?}"
        );
        assert_eq!(snap(&store), before);
        assert!(files.backups.lock().expect("lock").is_empty());
    }

    /// Adds a note to `target` while the export is being saved.
    struct NoteDuringExport<'a> {
        svc: Services<'a>,
        target: ObjectId,
        inner: FakeDumpFiles,
    }

    impl DumpFiles for NoteDuringExport<'_> {
        fn read(&self, path: &std::path::Path) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn write(&self, path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
            self.inner.write(path, bytes)
        }
        fn save_backup(&self, bytes: &[u8]) -> std::io::Result<PathBuf> {
            self.svc
                .object_note(&agent(), self.target, "late note")
                .expect("note");
            self.inner.save_backup(bytes)
        }
    }

    #[test]
    fn an_object_that_changes_after_the_export_is_spared() {
        let w = World::new();
        let store = InMemoryStore::new();
        let (a, b, _) = seeded(&w, &store);
        let files = NoteDuringExport {
            svc: w.svc(&store),
            target: a,
            inner: FakeDumpFiles::default(),
        };
        let req = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: true,
        };
        let r = w
            .svc(&store)
            .db_prune(&agent(), &req, &files)
            .expect("prune");
        assert_eq!(r.objects.iter().map(|o| o.id).collect::<Vec<_>>(), [b]);
        assert_eq!(
            r.kept,
            [KeptView {
                id: a,
                reason: KeepReason::ChangedDuringPrune
            }]
        );
        read(&store, |s| {
            assert!(s.object(a)?.is_some(), "a's late note is in no export");
            assert!(s.object(b)?.is_none());
            Ok(())
        })
        .expect("read");
    }

    #[test]
    fn an_object_spared_at_delete_time_keeps_what_it_depends_on() {
        let w = World::new();
        let store = InMemoryStore::new();
        let (a, b, _) = seeded(&w, &store);
        w.svc(&store)
            .object_link(&agent(), b, a)
            .expect("b depends on a");
        let files = NoteDuringExport {
            svc: w.svc(&store),
            target: b,
            inner: FakeDumpFiles::default(),
        };
        let req = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: true,
        };
        let r = w
            .svc(&store)
            .db_prune(&agent(), &req, &files)
            .expect("prune");
        assert!(r.objects.is_empty(), "{:?}", r.objects);
        assert_eq!(
            r.kept,
            [
                KeptView {
                    id: a,
                    reason: KeepReason::DependedOn
                },
                KeptView {
                    id: b,
                    reason: KeepReason::ChangedDuringPrune
                }
            ]
        );
        read(&store, |s| {
            assert!(s.object(a)?.is_some() && s.object(b)?.is_some());
            assert_eq!(s.object_links(b)?.len(), 1, "b still depends on a");
            Ok(())
        })
        .expect("read");
    }

    #[test]
    fn nothing_to_prune_takes_no_export() {
        let w = World::new();
        let store = InMemoryStore::new();
        register(&w.svc(&store), "live", true, &w);
        let files = FakeDumpFiles::default();
        let req = PruneRequest {
            cutoff: after(),
            dry_run: false,
            yes: true,
        };
        let r = w
            .svc(&store)
            .db_prune(&agent(), &req, &files)
            .expect("prune");
        assert!(r.objects.is_empty() && r.export.is_none());
        assert!(files.backups.lock().expect("lock").is_empty());
    }
}
