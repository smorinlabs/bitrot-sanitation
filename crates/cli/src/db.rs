//! `brot db init|export|import|prune` (NFR-STO-4, 7; design §12.1; Proposal #5).

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

use bitrot_sanitation_core::dbio::{Dump, parse_cutoff};
use bitrot_sanitation_core::service::{PruneRequest, Services};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;

use crate::commands::{Call, DbCmd};
use crate::render::Rendered;
use crate::{Runtime, UnmigratedStore};

/// `brot db init` result (Proposal #5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DbInitReport {
    /// Target database path.
    pub path: String,
    /// `true` when this call created a new database file.
    pub created: bool,
    /// Previous schema version when an older database was migrated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<i64>,
    /// Current schema version after initialization.
    pub schema_version: i64,
}

/// Execute idempotent `brot db init`: create and migrate if missing, migrate
/// if behind, no-op if already current, and fail closed (`BROT501`) if newer.
///
/// # Errors
/// `BROT501` if database schema is newer than this binary; `BROT101`/`BROT104`
/// on filesystem/migration failure.
pub(crate) fn run_init(rt: &Runtime<'_>) -> Result<Rendered, BrotError> {
    let facts = (rt.database_facts)();
    match (rt.open_read_only)()? {
        UnmigratedStore::Current(_) => Ok(Rendered::DbInit(DbInitReport {
            path: facts.path,
            created: false,
            migrated_from: None,
            schema_version: facts.latest,
        })),
        UnmigratedStore::Missing => {
            let _store = (rt.open_store)()?;
            Ok(Rendered::DbInit(DbInitReport {
                path: facts.path,
                created: true,
                migrated_from: None,
                schema_version: facts.latest,
            }))
        }
        UnmigratedStore::Behind(found) => {
            let _store = (rt.open_store)()?;
            Ok(Rendered::DbInit(DbInitReport {
                path: facts.path,
                created: false,
                migrated_from: Some(found),
                schema_version: facts.latest,
            }))
        }
    }
}

/// `db export --output-file`: where it went and what it held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportWritten {
    /// The file written.
    pub path: String,
    /// Rows by table.
    pub rows: BTreeMap<String, usize>,
}

fn io_error(what: &str, path: &Path, e: &io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{what} {}: {e}", path.display()))
}

/// `path` against the working directory; a relative path needs one.
fn absolute(call: &Call<'_>, path: &Path) -> Result<std::path::PathBuf, BrotError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    call.cwd.map(|c| c.join(path)).ok_or_else(|| {
        BrotError::new(ErrorCode::Io, "the current directory cannot be read")
            .with_hint("give an absolute path, or cd to an existing directory and retry")
    })
}

pub(crate) fn execute(
    cmd: DbCmd,
    svc: &Services<'_>,
    call: &Call<'_>,
) -> Result<Rendered, BrotError> {
    Ok(match cmd {
        DbCmd::Init => {
            return Err(BrotError::new(
                ErrorCode::Unexpected,
                "db init is dispatched before the store is opened",
            ));
        }
        DbCmd::Export { output_file } => {
            let dump = svc.db_export()?;
            if output_file == Path::new("-") {
                Rendered::Export(dump.to_json())
            } else {
                let path = absolute(call, &output_file)?;
                call.files
                    .write(&path, &dump.to_json())
                    .map_err(|e| io_error("writing", &path, &e))?;
                Rendered::Exported(ExportWritten {
                    path: path.display().to_string(),
                    rows: dump.row_counts(),
                })
            }
        }
        DbCmd::Import { file } => {
            let path = if file == Path::new("-") {
                file
            } else {
                absolute(call, &file)?
            };
            let bytes = call
                .files
                .read(&path)
                .map_err(|e| io_error("reading", &path, &e))?;
            Rendered::Imported(svc.db_import(call.caller, &Dump::from_json(&bytes)?)?)
        }
        DbCmd::Prune {
            cleaned_before,
            dry_run,
            yes,
        } => Rendered::Pruned(svc.db_prune(
            call.caller,
            &PruneRequest {
                cutoff: parse_cutoff(&cleaned_before)?,
                dry_run,
                yes,
            },
            call.files,
        )?),
    })
}

fn total(rows: &BTreeMap<String, usize>) -> usize {
    rows.values().sum()
}

pub(crate) fn table(r: &Rendered, out: &mut dyn Write) -> io::Result<()> {
    match r {
        Rendered::DbInit(i) => {
            if i.created {
                crate::render::row!(
                    out,
                    "initialized database at {} (schema v{})",
                    i.path,
                    i.schema_version
                )
            } else if let Some(from) = i.migrated_from {
                crate::render::row!(
                    out,
                    "migrated database at {} (schema v{from} -> v{})",
                    i.path,
                    i.schema_version
                )
            } else {
                crate::render::row!(
                    out,
                    "database already initialized at {} (schema v{})",
                    i.path,
                    i.schema_version
                )
            }
        }
        Rendered::Export(bytes) => out.write_all(bytes),
        Rendered::Exported(e) => crate::render::row!(
            out,
            "exported {} rows from {} tables to {}",
            total(&e.rows),
            e.rows.len(),
            e.path
        ),
        Rendered::Imported(i) => {
            crate::render::row!(
                out,
                "imported {} rows into {} tables (export of {} at {})",
                total(&i.rows),
                i.rows.len(),
                i.source_machine_id,
                i.exported_at
            )?;
            for id in &i.check_commands_dropped {
                crate::render::row!(
                    out,
                    "dropped the check command of {id}: an imported check command never runs; \
                     set it again with 'brot object update {id} --check-command …' (the \
                     import action holds the old one)"
                )?;
            }
            Ok(())
        }
        Rendered::Pruned(p) => {
            let verb = if p.dry_run { "would prune" } else { "pruned" };
            for o in &p.objects {
                crate::render::row!(
                    out,
                    "{verb}  {}  {}  {}  {}",
                    o.id,
                    o.type_key,
                    o.locator,
                    o.status
                )?;
            }
            for k in &p.kept {
                let why = serde_json::to_value(k.reason)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                crate::render::row!(out, "kept  {}  ({why})", k.id)?;
            }
            let n = p.objects.len();
            let noun = if n == 1 { "object" } else { "objects" };
            match &p.export {
                Some(path) => crate::render::row!(out, "{n} {noun} pruned; export saved to {path}"),
                None if p.dry_run => crate::render::row!(
                    out,
                    "{n} {noun} would be pruned (cleaned or gone, last action before {}); nothing written",
                    p.cutoff
                ),
                None => crate::render::row!(out, "nothing to prune before {}", p.cutoff),
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_support::Harness;

    /// Two cleaned objects (their files never existed) and one live file.
    fn seeded() -> Harness {
        let h = Harness::new();
        for name in ["gone-a.txt", "gone-b.txt"] {
            h.ok(&["brot", "object", "register", name, "--type", "file"]);
        }
        h.ok(&["brot", "object", "mark-cleaned", "obj_1"]);
        h.ok(&["brot", "object", "mark-cleaned", "obj_2"]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "tmp/out.csv",
            "--type",
            "file",
        ]);
        h
    }

    const DRY: [&str; 6] = [
        "brot",
        "db",
        "prune",
        "--cleaned-before",
        "2026-11-13",
        "--dry-run",
    ];

    #[test]
    fn prune_dry_run_table() {
        insta::assert_snapshot!(seeded().ok(&DRY));
    }

    #[test]
    fn prune_dry_run_json() {
        let h = seeded();
        let mut args = DRY.to_vec();
        args.push("--json");
        insta::assert_snapshot!(h.ok(&args));
    }

    #[test]
    fn prune_json() {
        let h = seeded();
        insta::assert_snapshot!(h.ok(&[
            "brot",
            "db",
            "prune",
            "--cleaned-before",
            "2026-11-13",
            "--yes",
            "--json"
        ]));
        assert_eq!(h.files.backups.lock().expect("lock").len(), 1);
    }

    #[test]
    fn export_to_file_and_import_json() {
        let h = seeded();
        insta::assert_snapshot!(
            "export_to_file_json",
            h.ok(&[
                "brot",
                "db",
                "export",
                "--output-file",
                "/x/e.json",
                "--json"
            ])
        );
        let bytes = h.files.files.lock().expect("lock")[std::path::Path::new("/x/e.json")].clone();
        let to = Harness::new();
        to.files
            .files
            .lock()
            .expect("lock")
            .insert("/in.json".into(), bytes);
        insta::assert_snapshot!(
            "import_json",
            to.ok(&["brot", "db", "import", "--file", "/in.json", "--json"])
        );
        assert_eq!(
            to.ok(&["brot", "object", "list", "--all", "-o", "name"]),
            "obj_3\n"
        );
    }
}
