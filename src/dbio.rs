//! SQLite halves of the export, import, and prune primitives, and the
//! production [`DumpFiles`] (NFR-STO-4, 7).

use std::io;
use std::path::{Path, PathBuf};

use std::io::{Read, Write};

use bitrot_sanitation_core::dbio::{
    ID_FLOOR_PREFIX, ID_TABLES, MAX_ID, PRUNE_IN_PROGRESS, Row, Snapshot, TABLES, Tables, id_floor,
};
use bitrot_sanitation_core::model::ObjectId;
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
    bitrot_sanitation_core::dbio::check_command_columns(tables)?;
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
