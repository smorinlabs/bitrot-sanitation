//! `SqliteStore`: the production `Store` adapter (design §3, §4, §5).

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bitrot_sanitation_core::model::{
    Action, ActionId, ActionRow, BackupRefId, BackupRefRow, BackupRefState, BlockerId, BlockerRow,
    BlockerState, ClaimRow, CloseMetadata, HarnessSlug, HookEventRow, Liveness, NewBackupRef,
    NewBlocker, NewObject, NewQuarantineItem, NoteRow, ObjectCommands, ObjectId, ObjectLinkRow,
    ObjectPlanes, ObjectProvenance, ObjectRow, QuarantineItemId, QuarantineMarker, QuarantineRow,
    QuarantineState, QuarantineSummary, RegistrationId, RegistrationRow, ScopeProvenance,
    SessionEnd, SessionId, SessionLinkRow, SessionProcess, SessionRow, Source, StartSource,
    StatusUpdate,
};
use bitrot_sanitation_core::store::{
    HookEventStats, InstanceCwdFilter, PostHoldSplit, RegistrationStats, Store, StoreRead,
    StoreResult, StoreTx, claim_taken, live_row_taken, origin_names_session_flag, unverified_hold,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use rusqlite::config::DbConfig;
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use rusqlite_migration::{M, Migrations};

/// The default `busy_timeout` (design §3.1).
pub const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

/// Asks whether the caller wants to stop waiting: the code of a pending
/// SIGINT, SIGTERM or SIGHUP (`BROT901` to `BROT903`), checked while
/// waiting on `migrate.lock` or a busy database.
pub type Cancelled = Arc<dyn Fn() -> Option<ErrorCode> + Send + Sync>;

/// How often a blocked lock or busy wait re-checks [`Cancelled`].
const WAIT_SLICE: Duration = Duration::from_millis(10);

/// The pending signal's own code (P09-T12), with what was being waited for.
fn interrupted(code: ErrorCode, what: &str) -> BrotError {
    BrotError::new(code, format!("interrupted while waiting for {what}"))
}

/// The embedded, forward-only migrations (design §4).
#[must_use]
pub fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up_with_hook(
            include_str!("migrations/001_init.sql"),
            |tx: &rusqlite::Transaction<'_>| {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES ('created_by_version', ?1)",
                    [env!("CARGO_PKG_VERSION")],
                )?;
                Ok(())
            },
        ),
        M::up(include_str!("migrations/002_action_log_no_replace.sql")),
        M::up(include_str!("migrations/003_fk_indexes.sql")),
        M::up(include_str!("migrations/004_clean_claims.sql")),
        M::up(include_str!("migrations/005_action_log_action_id.sql")),
        M::up(include_str!("migrations/006_antigravity_harness.sql")).foreign_key_check(),
        M::up(include_str!("migrations/007_soft_delete_modes.sql")).foreign_key_check(),
        M::up(include_str!("migrations/008_backup_refs.sql")),
        M::up(include_str!("migrations/009_quarantine_size_bytes.sql")),
        M::up(include_str!("migrations/010_auto_close_and_reconcile.sql")).foreign_key_check(),
        M::up(include_str!("migrations/011_borg1_harness.sql")).foreign_key_check(),
        M::up(include_str!("migrations/012_pi_harness.sql")).foreign_key_check(),
        M::up(include_str!("migrations/013_deepseek_harness.sql")).foreign_key_check(),
        M::up_with_hook(
            include_str!("migrations/014_registration_idempotency.sql"),
            crate::dbio::rekey_v14_sqlite,
        )
        .foreign_key_check(),
        M::up(include_str!("migrations/015_status_sweep_provenance.sql")),
        M::up_with_hook(
            include_str!("migrations/016_three_plane_and_harness_text.sql"),
            crate::dbio::migrate_v16_sqlite,
        )
        .foreign_key_check(),
    ])
}

/// The schema version this binary migrates to.
#[must_use]
pub const fn latest_version() -> usize {
    16
}

/// The oldest schema version whose rows fit the latest (with version-aware
/// v14 PR rekeying and v16 three-plane backfill on import): `v1` through
/// `v16` all import cleanly (`ROWS_FIT_FROM = 1`).
pub const ROWS_FIT_FROM: i64 = bitrot_sanitation_core::dbio::ROWS_FIT_FROM;

fn db_error(e: &rusqlite::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("database: {e}"))
}

fn db_error_at(step: &str, e: &rusqlite::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("database ({step}): {e}"))
}

fn migration_error(e: &rusqlite_migration::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("database migration: {e}"))
}

fn too_new(found: i64) -> BrotError {
    BrotError::new(
        ErrorCode::SchemaTooNew,
        format!(
            "database schema v{found} is newer than this brot supports (v{})",
            latest_version()
        ),
    )
    .with_hint("upgrade brot; downgrades are never attempted")
}

fn user_version(conn: &Connection) -> Result<i64, BrotError> {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| db_error_at("user_version", &e))
}

/// Where the migration lock file and backups for `db` live: in `<db-dir>`,
/// the directory of the database path after `realpath` (design §9
/// "Identifiers", P05-T06), so a database reached through a symlink and by
/// its real path shares one `migrate.lock` and one `backups/`.
fn side_paths(db: &Path) -> Result<(PathBuf, PathBuf), BrotError> {
    let dir = crate::paths::db_dir(db).map_err(|e| {
        BrotError::new(
            ErrorCode::Io,
            format!("resolving the directory of {}: {e}", db.display()),
        )
    })?;
    Ok((dir.join("migrate.lock"), dir.join("backups")))
}

/// The design §4 sequence: lock, re-check, back up, migrate, unlock.
fn migrate(conn: &mut Connection, db: &Path, cancelled: &Cancelled) -> Result<(), BrotError> {
    let ms = migrations();
    let pending = |c: &Connection| ms.pending_migrations(c).map_err(|e| migration_error(&e));
    let n = pending(conn)?;
    if n < 0 {
        return Err(too_new(user_version(conn)?));
    }
    if n == 0 {
        return Ok(());
    }
    let lock = lock_beside(db, cancelled)?;
    tracing::debug!(pending = n, "took migrate.lock");
    let (_, backups) = side_paths(db)?;
    let n = pending(conn)?;
    if n < 0 {
        return Err(too_new(user_version(conn)?));
    }
    if n > 0 {
        let from = user_version(conn)?;
        let backup = backup_path(&backups, from);
        tracing::info!(from, to = latest_version(), backup = %backup.display(), "migrating database");
        fs::create_dir_all(&backups)
            // `VACUUM INTO` accepts an existing empty file.
            .and_then(|()| create_private(&backup))
            .and_then(|()| {
                let target = backup
                    .to_str()
                    .ok_or_else(|| std::io::Error::other("backup path is not valid UTF-8"))?;
                conn.execute("VACUUM INTO ?1", [target])
                    .map(drop)
                    .map_err(std::io::Error::other)
            })
            .map_err(|e| {
                BrotError::new(
                    ErrorCode::ConfigUnreadable,
                    format!("migration backup to {} failed: {e}", backup.display()),
                )
                .with_hint("the migration did not run; free space or fix permissions, then retry")
            })?;
        // Migrations that rebuild a referenced table (such as migration 6 on
        // `sessions`) require `PRAGMA foreign_keys = OFF` outside the
        // transaction; `M::foreign_key_check()` verifies integrity before each
        // such step commits, and `ON` is always restored afterwards.
        conn.pragma_update(None, "foreign_keys", "OFF")
            .map_err(|e| db_error_at("foreign_keys", &e))?;
        let migrated = ms.to_latest(conn).map_err(|e| migration_error(&e));
        let restored = conn
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| db_error_at("foreign_keys", &e));
        migrated?;
        restored?;
    } else {
        tracing::debug!("another process migrated the database");
    }
    drop(lock);
    Ok(())
}

/// Take the exclusive advisory lock on `migrate.lock` beside `db`; it is
/// released when the returned file is dropped. The wait polls, so
/// `cancelled` can end it.
fn lock_beside(db: &Path, cancelled: &Cancelled) -> Result<File, BrotError> {
    let (lock_path, _) = side_paths(db)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| BrotError::new(ErrorCode::Io, format!("{}: {e}", lock_path.display())))?;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("locking {}: {e}", lock_path.display()),
                ));
            }
        }
        if let Some(code) = cancelled() {
            return Err(interrupted(code, "migrate.lock"));
        }
        std::thread::sleep(WAIT_SLICE);
    }
}

/// Wait up to `busy` for a locked database, as `busy_timeout` would, but
/// in short slices that give up as soon as `cancelled` says so.
fn set_busy_handler(
    conn: &mut Connection,
    busy: Duration,
    cancelled: &Cancelled,
) -> rusqlite::Result<()> {
    let cancelled = Arc::clone(cancelled);
    let mut start = Instant::now();
    conn.busy_handler(Some(move |count: i32| {
        if count == 0 {
            start = Instant::now();
        }
        let waited = start.elapsed();
        if waited >= busy || cancelled().is_some() {
            return false;
        }
        std::thread::sleep(WAIT_SLICE.min(busy - waited));
        true
    }))
}

/// Put the file in WAL mode (design §3.1). The mode persists, so this only
/// writes on a new file. Converting needs an exclusive lock, and SQLite
/// returns `SQLITE_BUSY` for it without consulting `busy_timeout` when
/// another process has the file open; so the conversion runs under
/// `migrate.lock`, which serializes every process that finds the file
/// not yet in WAL mode.
fn ensure_wal(conn: &Connection, db: &Path, cancelled: &Cancelled) -> Result<(), BrotError> {
    let mode = |c: &Connection| -> Result<String, BrotError> {
        c.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
            .map_err(|e| db_error_at("journal_mode", &e))
    };
    if mode(conn)?.eq_ignore_ascii_case("wal") {
        return Ok(());
    }
    let lock = lock_beside(db, cancelled)?;
    tracing::debug!(db = %db.display(), "converting the database to WAL under migrate.lock");
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| db_error_at("journal_mode", &e))?;
    drop(lock);
    Ok(())
}

/// Create `path` empty with mode 0600 if it does not exist (P09-T01, P06
/// review F13): SQLite would create it 0644, and the database and its
/// backups hold every check command's argument vector and bounded output.
/// SQLite gives `-wal` and `-shm` the database file's own mode. An
/// existing file is left as it is and never opened for writing here, so a
/// read-only database still opens (P09 review M1).
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(path) {
        Ok(_) => Ok(()),
        // `O_EXCL` does not follow a symlink: a link whose target does not
        // exist yet also answers "exists". Create the target 0600 through
        // the link then (P09 confirmation review); an existing target is
        // still never opened for writing.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match std::fs::metadata(path) {
            Err(m) if m.kind() == std::io::ErrorKind::NotFound => {
                let mut through = File::options();
                through.write(true).create(true).truncate(false);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut through, 0o600);
                through.open(path).map(drop)
            }
            _ => Ok(()),
        },
        Err(e) => Err(e),
    }
}

fn backup_path(dir: &Path, from: i64) -> PathBuf {
    let ts = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S%.3fZ");
    dir.join(format!("brot-v{from}-{ts}-{}.db", std::process::id()))
}

/// The SQLite-backed [`Store`]. One connection, guarded by a mutex, because
/// `rusqlite::Connection` is `Send` but not `Sync`.
#[derive(Debug)]
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    /// Open (creating if needed) and migrate the database at `path`, with
    /// the default busy timeout.
    ///
    /// # Errors
    /// `BROT501` for a newer schema; `BROT104` when the migration backup
    /// fails; `BROT101` for other database or filesystem failures.
    pub fn open(path: &Path) -> Result<Self, BrotError> {
        Self::open_with_timeout(path, BUSY_TIMEOUT)
    }

    /// [`Self::open`] with an explicit busy timeout (hooks use 250 ms, §5).
    ///
    /// # Errors
    /// As [`Self::open`].
    pub fn open_with_timeout(path: &Path, busy: Duration) -> Result<Self, BrotError> {
        Self::open_interruptible(path, busy, Arc::new(|| None))
    }

    /// [`Self::open_with_timeout`] whose waits on `migrate.lock` and on a
    /// busy database end early once `cancelled` returns a signal's code;
    /// the busy wait then fails as `SQLITE_BUSY` would, and the lock wait
    /// with that code.
    ///
    /// # Errors
    /// As [`Self::open`], plus `BROT901`, `BROT902` or `BROT903` (the
    /// pending signal's) when cancelled waiting for the lock.
    pub fn open_interruptible(
        path: &Path,
        busy: Duration,
        cancelled: Cancelled,
    ) -> Result<Self, BrotError> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)
                .map_err(|e| BrotError::new(ErrorCode::Io, format!("{}: {e}", dir.display())))?;
        }
        create_private(path)
            .map_err(|e| BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display())))?;
        let mut conn = Connection::open(path).map_err(|e| db_error(&e))?;
        set_busy_handler(&mut conn, busy, &cancelled).map_err(|e| db_error(&e))?;
        ensure_wal(&conn, path, &cancelled)?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| db_error_at("foreign_keys", &e))?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(|e| db_error_at("synchronous", &e))?;
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        migrate(&mut conn, path, &cancelled)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

/// What [`SqliteStore::open_unmigrated`] found.
#[derive(Debug)]
pub enum Unmigrated {
    /// The schema is at [`latest_version`]; the store is ready.
    Current(SqliteStore),
    /// The schema is behind, at this version (0: an empty file).
    Behind(i64),
    /// No file at the path.
    Missing,
}

impl SqliteStore {
    /// Open an existing database read-write without creating, converting, or
    /// migrating anything: used by `brot hook`, `brot maintain`, `brot sweep`,
    /// and detached background workers (never by read-only commands, which use
    /// [`Self::open_read_only`]). No directory is created, the journal mode is
    /// left as it is, and `migrate.lock` is never taken. A schema behind this
    /// binary is returned as [`Unmigrated::Behind`] and the connection is
    /// closed at once, so nothing reads it with newer code.
    ///
    /// Side files: SQLite may create `<db>-wal` and `<db>-shm` while a WAL
    /// database is open; when none existed beforehand they are removed again
    /// when the store closes. When either existed beforehand (another
    /// process has the database open, or left them behind), the WAL is made
    /// persistent, so closing removes neither (a missing one may then be
    /// created and left in place).
    ///
    /// The database file: a schema that is behind or too new is closed
    /// without a checkpoint, so frames another process left in the WAL stay
    /// there and the file's bytes do not change. (With no side files
    /// beforehand the WAL is empty, so the close writes nothing either.) A
    /// current schema is closed normally so the close checkpoints the WAL into
    /// the file after writes.
    ///
    /// # Errors
    /// `BROT501` for a newer schema; `BROT101` for database failures.
    pub fn open_unmigrated(
        path: &Path,
        busy: Duration,
        cancelled: Cancelled,
    ) -> Result<Unmigrated, BrotError> {
        match fs::metadata(path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Unmigrated::Missing),
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("{}: {e}", path.display()),
                ));
            }
        }
        // SQLite keeps `-wal` and `-shm` beside the real file, so a symlink
        // at `path` is resolved before looking for them, and the resolved
        // path is the one opened.
        let real = fs::canonicalize(path)
            .map_err(|e| BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display())))?;
        let path = real.as_path();
        let side_existed = ["-wal", "-shm"].iter().any(|s| {
            let mut p = path.as_os_str().to_owned();
            p.push(s);
            fs::symlink_metadata(Path::new(&p)).is_ok()
        });
        let open = |flags: rusqlite::OpenFlags| -> Result<Connection, BrotError> {
            let mut conn = Connection::open_with_flags(
                path,
                flags
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | rusqlite::OpenFlags::SQLITE_OPEN_URI,
            )
            .map_err(|e| db_error(&e))?;
            set_busy_handler(&mut conn, busy, &cancelled).map_err(|e| db_error(&e))?;
            if side_existed {
                let mut persist: std::ffi::c_int = 1;
                conn.file_control(
                    Some(rusqlite::MAIN_DB),
                    rusqlite::FileControl::PersistWal(&mut persist),
                )
                .map_err(|e| db_error_at("persist_wal", &e))?;
                // A WAL that already existed may hold another process's
                // frames; closing must not checkpoint them into the file.
                conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
                    .map_err(|e| db_error_at("no_ckpt_on_close", &e))?;
            }
            Ok(conn)
        };
        // Read-write even for the version check: a read-only connection to
        // a WAL database still creates `-wal` and `-shm` but cannot remove
        // them on close, so it would leave files behind.
        let mut conn = open(rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let found = user_version(&conn)?;
        let latest = i64::try_from(latest_version()).unwrap_or(i64::MAX);
        if found > latest {
            return Err(too_new(found));
        }
        if found < latest {
            return Ok(Unmigrated::Behind(found));
        }
        // A current schema gets the normal close so a checkpoint keeps the WAL
        // from growing after writes on `maintain`, `sweep`, or background runs.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)
            .map_err(|e| db_error_at("no_ckpt_on_close", &e))?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| db_error_at("foreign_keys", &e))?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(|e| db_error_at("synchronous", &e))?;
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        Ok(Unmigrated::Current(Self {
            conn: Mutex::new(conn),
        }))
    }
}

impl SqliteStore {
    /// Open an existing database strictly read-only (`SQLITE_OPEN_READ_ONLY`),
    /// used by all read commands (including report-only `brot doctor`, lists,
    /// views, `status`, and `--dry-run` previews; ADR-0001 §3.2 / Q5.A):
    /// nothing is created, converted, or migrated, and SQLite rejects every
    /// write statement. A schema behind this binary is [`Unmigrated::Behind`]
    /// (the caller fails closed with `BROT501`), and a missing file is
    /// [`Unmigrated::Missing`]. SQLite may create `<db>-wal` and `<db>-shm`
    /// beside a WAL database; they hold no registry content (§9.3).
    ///
    /// # Errors
    /// `BROT501` for a newer schema; `BROT101` for database failures.
    pub fn open_read_only(
        path: &Path,
        busy: Duration,
        cancelled: Cancelled,
    ) -> Result<Unmigrated, BrotError> {
        match fs::metadata(path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Unmigrated::Missing),
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("{}: {e}", path.display()),
                ));
            }
        }
        let real = fs::canonicalize(path)
            .map_err(|e| BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display())))?;
        let mut conn = Connection::open_with_flags(
            &real,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
                | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| db_error(&e))?;
        set_busy_handler(&mut conn, busy, &cancelled).map_err(|e| db_error(&e))?;
        let found = user_version(&conn)?;
        let latest = i64::try_from(latest_version()).unwrap_or(i64::MAX);
        if found > latest {
            return Err(too_new(found));
        }
        if found < latest {
            return Ok(Unmigrated::Behind(found));
        }
        Ok(Unmigrated::Current(Self {
            conn: Mutex::new(conn),
        }))
    }

    /// Exact SQL used by [`StoreRead::live_objects`] so query-plan integration
    /// tests verify the production query directly against `objects_live_status`.
    #[must_use]
    pub fn live_objects_sql(typed: bool) -> String {
        if typed {
            format!(
                "SELECT {OBJECT_COLS} FROM objects INDEXED BY objects_live_status \
                 WHERE status NOT IN ('cleaned', 'gone', 'quarantined') \
                   AND status IN ('active', 'blocked', 'cleaning', 'keep') \
                   AND type IN (SELECT value FROM json_each(?1)) \
                 ORDER BY id"
            )
        } else {
            format!(
                "SELECT {OBJECT_COLS} FROM objects INDEXED BY objects_live_status \
                 WHERE status NOT IN ('cleaned', 'gone', 'quarantined') \
                 ORDER BY id"
            )
        }
    }
}

impl Store for SqliteStore {
    fn read(&self, f: &mut dyn FnMut(&dyn StoreRead) -> StoreResult<()>) -> StoreResult<()> {
        let mut conn = self.conn.lock().expect("sqlite store lock");
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|e| db_error(&e))?;
        f(&Db { conn: &tx })?;
        tx.commit().map_err(|e| db_error(&e))
    }

    fn write(&self, f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>) -> StoreResult<()> {
        let mut conn = self.conn.lock().expect("sqlite store lock");
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| db_error(&e))?;
        f(&mut Db { conn: &tx })?;
        tx.commit().map_err(|e| db_error(&e))
    }
}

struct Db<'c> {
    conn: &'c Connection,
}

/// A SQL `count(*)` as a `usize`.
fn count(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

fn parsed<T: FromStr<Err = String>>(row: &Row<'_>, i: usize) -> rusqlite::Result<T> {
    row.get::<_, String>(i)?
        .parse()
        .map_err(|e: String| rusqlite::Error::FromSqlConversionFailure(i, Type::Text, e.into()))
}

fn parsed_opt<T: FromStr<Err = String>>(row: &Row<'_>, i: usize) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<String>>(i)?
        .map(|s| {
            s.parse().map_err(|e: String| {
                rusqlite::Error::FromSqlConversionFailure(i, Type::Text, e.into())
            })
        })
        .transpose()
}

const CLAIM_COLS: &str = "object_id, leader_id, prior_status, prior_reason, session_id, mode, \
     backup_ref, effect_started_at, created_at";

fn claim_row(r: &Row<'_>) -> rusqlite::Result<ClaimRow> {
    Ok(ClaimRow {
        object_id: ObjectId(r.get(0)?),
        leader_id: ObjectId(r.get(1)?),
        prior_status: parsed(r, 2)?,
        prior_reason: r.get(3)?,
        session_id: r.get::<_, Option<i64>>(4)?.map(SessionId),
        mode: parsed_opt(r, 5)?,
        backup_ref: r.get(6)?,
        effect_started_at: r.get(7)?,
        created_at: r.get(8)?,
    })
}

const QUARANTINE_COLS: &str = "id, object_id, original_path, quarantine_path, state, created_at, \
     moved_at, closed_at, attempt_token, area_id, capture_started_at, verified_at, \
     destroy_started_at, restore_started_at, size_bytes";

fn quarantine_row(r: &Row<'_>) -> rusqlite::Result<QuarantineRow> {
    Ok(QuarantineRow {
        id: QuarantineItemId(r.get(0)?),
        object_id: ObjectId(r.get(1)?),
        original_path: r.get(2)?,
        quarantine_path: r.get(3)?,
        state: parsed(r, 4)?,
        created_at: r.get(5)?,
        moved_at: r.get(6)?,
        closed_at: r.get(7)?,
        attempt_token: r.get(8)?,
        area_id: r.get(9)?,
        capture_started_at: r.get(10)?,
        verified_at: r.get(11)?,
        destroy_started_at: r.get(12)?,
        restore_started_at: r.get(13)?,
        size_bytes: r.get(14)?,
    })
}

const BACKUP_REF_COLS: &str = "id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, \
     created_at, state, closed_at, restore_started_at";

fn backup_ref_row(r: &Row<'_>) -> rusqlite::Result<BackupRefRow> {
    Ok(BackupRefRow {
        id: BackupRefId(r.get(0)?),
        object_id: ObjectId(r.get(1)?),
        quarantine_item_id: r.get::<_, Option<i64>>(2)?.map(QuarantineItemId),
        repo_common_dir: r.get(3)?,
        ref_name: r.get(4)?,
        sha: r.get(5)?,
        created_at: r.get(6)?,
        state: parsed(r, 7)?,
        closed_at: r.get(8)?,
        restore_started_at: r.get(9)?,
    })
}

/// Whether `e` is the constraint violation `extended` (for example
/// `SQLITE_CONSTRAINT_UNIQUE`).
fn is_constraint(e: &rusqlite::Error, extended: std::ffi::c_int) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.extended_code == extended)
}

const OBJECT_COLS: &str = "id, type, subtype, locator_key, locator_json, status, orphaned, \
     needs_validation, status_checked_at, status_reason, created_at, updated_at, \
     delete_command, check_command, check_timeout_ms, \
     close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime, \
     validation_reason, creation_sha, repo_common_dir, creation_proving, \
     intent, observed_state, observed_confidence, observed_fingerprint, \
     observed_reason, observed_at, ledger_state";

fn object_row(r: &Row<'_>) -> rusqlite::Result<ObjectRow> {
    Ok(ObjectRow {
        id: ObjectId(r.get(0)?),
        type_key: r.get(1)?,
        subtype: r.get(2)?,
        locator_key: r.get(3)?,
        locator_json: r.get(4)?,
        status: parsed(r, 5)?,
        orphaned: r.get(6)?,
        needs_validation: r.get(7)?,
        status_checked_at: r.get(8)?,
        status_reason: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        commands: ObjectCommands {
            delete_command: r.get(12)?,
            check_command: r.get(13)?,
            check_timeout_ms: r.get(14)?,
        },
        close: CloseMetadata {
            verified: parsed_opt(r, 15)?,
            rule: r.get(16)?,
            prior_status: parsed_opt(r, 17)?,
            bypass: r.get::<_, i64>(18)? != 0,
        },
        revision: r.get(19)?,
        lifetime: r.get(20)?,
        provenance: ObjectProvenance {
            validation_reason: parsed_opt(r, 21)?,
            creation_sha: r.get(22)?,
            repo_common_dir: r.get(23)?,
            creation_proving: r.get::<_, i64>(24)? != 0,
        },
        planes: ObjectPlanes {
            intent: parsed(r, 25)?,
            observed_state: parsed(r, 26)?,
            observed_confidence: parsed_opt(r, 27)?,
            observed_fingerprint: r.get(28)?,
            observed_reason: r.get(29)?,
            observed_at: r.get(30)?,
            ledger_state: parsed(r, 31)?,
        },
    })
}

const SESSION_COLS: &str = "id, harness, harness_session_id, instance_id, start_cwd, start_source, \
     transcript_path, liveness, started_at, ended_at, harness_pid, harness_pid_started, \
     liveness_checked_at, end_reason, last_event_at, last_fyi_at";

fn session_row(r: &Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: SessionId(r.get(0)?),
        harness: parsed(r, 1)?,
        harness_session_id: r.get(2)?,
        instance_id: r.get(3)?,
        start_cwd: r.get(4)?,
        start_source: parsed_opt(r, 5)?,
        transcript_path: r.get(6)?,
        liveness: parsed(r, 7)?,
        started_at: r.get(8)?,
        ended_at: r.get(9)?,
        harness_pid: r.get(10)?,
        harness_pid_started: r.get(11)?,
        liveness_checked_at: r.get(12)?,
        end_reason: r.get(13)?,
        last_event_at: r.get(14)?,
        last_fyi_at: r.get(15)?,
    })
}

/// `NON_SCOPING_ACTIONS` as SQL text; the store contract checks they agree.
const NON_SCOPING: &str = "'blocker-evaluate', 'doctor', 'doctor-fix', 'reconcile', \
     'reconcile-verify', 'reconcile-reopen', 'check-run', 'import', 'prune'";

/// The D-21 walk (design §7) with authoritative vs inferred link provenance
/// (`inferred = 0` for paths using only `hook`/`human` links; `inferred = 1`
/// once any `inferred` link is crossed). `UNION`, not `UNION ALL`, so cycles end
/// because the `(sid, inferred)` domain is finite (`<= 2 * |sessions|`).
const SCOPE_CTE: &str = "WITH RECURSIVE scope(sid, inferred) AS (\
     SELECT ?1, 0 \
     UNION \
     SELECT l.dst, CASE WHEN s.inferred = 1 OR l.link_source = 'inferred' THEN 1 ELSE 0 END \
     FROM session_links AS l JOIN scope AS s ON l.src = s.sid \
     WHERE l.kind IN ('continues', 'spawned'))";

const HOOK_EVENT_COLS: &str =
    "id, session_id, harness, event, outcome, plugin_version, received_at, delivery_key";

fn hook_event_row(r: &Row<'_>) -> rusqlite::Result<HookEventRow> {
    Ok(HookEventRow {
        id: Some(r.get(0)?),
        session_id: r.get::<_, Option<i64>>(1)?.map(SessionId),
        harness: parsed(r, 2)?,
        event: r.get(3)?,
        outcome: parsed(r, 4)?,
        plugin_version: r.get(5)?,
        received_at: r.get(6)?,
        delivery_key: r.get(7)?,
    })
}

const BLOCKER_COLS: &str = "id, object_id, kind, condition, reference, text, state, last_result, \
     last_evaluated_at, created_by_session, resolved_by_session, resolved_note, created_at, \
     resolved_at";

fn blocker_row(r: &Row<'_>) -> rusqlite::Result<BlockerRow> {
    Ok(BlockerRow {
        id: BlockerId(r.get(0)?),
        object_id: ObjectId(r.get(1)?),
        kind: parsed(r, 2)?,
        condition: parsed_opt(r, 3)?,
        reference: r.get(4)?,
        text: r.get(5)?,
        state: parsed(r, 6)?,
        last_result: r.get(7)?,
        last_evaluated_at: r.get(8)?,
        created_by_session: r.get::<_, Option<i64>>(9)?.map(SessionId),
        resolved_by_session: r.get::<_, Option<i64>>(10)?.map(SessionId),
        resolved_note: r.get(11)?,
        created_at: r.get(12)?,
        resolved_at: r.get(13)?,
    })
}

const ACTION_COLS: &str = "id, ts, action, object_id, session_id, harness, trust, hostname, \
     machine_id, os_user, brot_version, detail";

fn action_row(r: &Row<'_>) -> rusqlite::Result<ActionRow> {
    Ok(ActionRow {
        id: Some(ActionId(r.get(0)?)),
        ts: r.get(1)?,
        action: parsed(r, 2)?,
        object_id: r.get::<_, Option<i64>>(3)?.map(ObjectId),
        session_id: r.get::<_, Option<i64>>(4)?.map(SessionId),
        harness: parsed_opt(r, 5)?,
        trust: parsed(r, 6)?,
        hostname: r.get(7)?,
        machine_id: r.get(8)?,
        os_user: r.get(9)?,
        brot_version: r.get(10)?,
        detail: r.get(11)?,
    })
}

impl Db<'_> {
    fn all<T>(
        &self,
        sql: &str,
        args: impl rusqlite::Params,
        map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> StoreResult<Vec<T>> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(|e| db_error(&e))?;
        stmt.query_map(args, map)
            .and_then(Iterator::collect)
            .map_err(|e| db_error(&e))
    }

    fn one<T>(
        &self,
        sql: &str,
        args: impl rusqlite::Params,
        map: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> StoreResult<Option<T>> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(|e| db_error(&e))?;
        stmt.query_row(args, map)
            .optional()
            .map_err(|e| db_error(&e))
    }

    fn exec(&self, sql: &str, args: impl rusqlite::Params) -> StoreResult<usize> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(|e| db_error(&e))?;
        stmt.execute(args).map_err(|e| db_error(&e))
    }

    fn insert(&self, sql: &str, args: impl rusqlite::Params) -> StoreResult<i64> {
        self.exec(sql, args)?;
        Ok(self.conn.last_insert_rowid())
    }

    /// [`Self::exec`], with one constraint violation mapped to its own
    /// error.
    fn exec_or(
        &self,
        sql: &str,
        args: impl rusqlite::Params,
        extended: std::ffi::c_int,
        mapped: impl FnOnce() -> BrotError,
    ) -> StoreResult<usize> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(|e| db_error(&e))?;
        stmt.execute(args).map_err(|e| {
            if is_constraint(&e, extended) {
                mapped()
            } else {
                db_error(&e)
            }
        })
    }
}

impl StoreRead for Db<'_> {
    fn machine_id(&self) -> StoreResult<String> {
        self.one("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
            r.get(0)
        })?
        .ok_or_else(|| BrotError::new(ErrorCode::Unexpected, "meta.machine_id is missing"))
    }

    fn object(&self, id: ObjectId) -> StoreResult<Option<ObjectRow>> {
        self.one(
            &format!("SELECT {OBJECT_COLS} FROM objects WHERE id = ?1"),
            [id.0],
            object_row,
        )
    }

    fn object_by_locator(
        &self,
        type_key: &str,
        locator_key: &str,
    ) -> StoreResult<Option<ObjectRow>> {
        self.one(
            &format!(
                "SELECT {OBJECT_COLS} FROM objects \
                 WHERE type = ?1 AND locator_key = ?2 \
                   AND status NOT IN ('cleaned', 'gone', 'quarantined')"
            ),
            [type_key, locator_key],
            object_row,
        )
    }

    fn objects_by_locator_all(
        &self,
        type_key: &str,
        locator_key: &str,
    ) -> StoreResult<Vec<ObjectRow>> {
        self.all(
            &format!(
                "SELECT {OBJECT_COLS} FROM objects \
                 WHERE type = ?1 AND locator_key = ?2 \
                 ORDER BY id DESC"
            ),
            [type_key, locator_key],
            object_row,
        )
    }

    fn objects(&self, session: Option<SessionId>) -> StoreResult<Vec<ObjectRow>> {
        match session {
            None => self.all(
                &format!("SELECT {OBJECT_COLS} FROM objects ORDER BY id"),
                [],
                object_row,
            ),
            Some(s) => self.all(
                &format!(
                    "SELECT {OBJECT_COLS} FROM objects WHERE id IN \
                     (SELECT object_id FROM action_log WHERE session_id = ?1 \
                     AND action NOT IN ({NON_SCOPING})) ORDER BY id"
                ),
                [s.0],
                object_row,
            ),
        }
    }

    fn live_objects(&self, types: &[&str]) -> StoreResult<Vec<ObjectRow>> {
        if types.is_empty() {
            return self.all(&SqliteStore::live_objects_sql(false), [], object_row);
        }
        let wanted = serde_json::to_string(types)
            .map_err(|e| BrotError::new(ErrorCode::Unexpected, e.to_string()))?;
        self.all(&SqliteStore::live_objects_sql(true), [wanted], object_row)
    }

    fn registrations(&self, object: ObjectId) -> StoreResult<Vec<RegistrationRow>> {
        self.all(
            "SELECT id, object_id, session_id, source, origin, created_at, seen_count, \
             last_seen_at, lifetime FROM registrations WHERE object_id = ?1 ORDER BY id",
            [object.0],
            |r| {
                Ok(RegistrationRow {
                    id: RegistrationId(r.get(0)?),
                    object_id: ObjectId(r.get(1)?),
                    session_id: r.get::<_, Option<i64>>(2)?.map(SessionId),
                    source: parsed::<Source>(r, 3)?,
                    origin: r.get(4)?,
                    created_at: r.get(5)?,
                    seen_count: r.get(6)?,
                    last_seen_at: r.get(7)?,
                    lifetime: r.get(8)?,
                })
            },
        )
    }

    fn notes(&self, object: ObjectId) -> StoreResult<Vec<NoteRow>> {
        self.all(
            "SELECT object_id, session_id, body, created_at FROM notes WHERE object_id = ?1 \
             ORDER BY id",
            [object.0],
            |r| {
                Ok(NoteRow {
                    object_id: ObjectId(r.get(0)?),
                    session_id: r.get::<_, Option<i64>>(1)?.map(SessionId),
                    body: r.get(2)?,
                    created_at: r.get(3)?,
                })
            },
        )
    }

    fn object_links(&self, object: ObjectId) -> StoreResult<Vec<ObjectLinkRow>> {
        self.all(
            "SELECT src, dst, created_at FROM object_links WHERE src = ?1 OR dst = ?1 \
             ORDER BY rowid",
            [object.0],
            |r| {
                Ok(ObjectLinkRow {
                    src: ObjectId(r.get(0)?),
                    dst: ObjectId(r.get(1)?),
                    created_at: r.get(2)?,
                })
            },
        )
    }

    fn blocker(&self, id: BlockerId) -> StoreResult<Option<BlockerRow>> {
        self.one(
            &format!("SELECT {BLOCKER_COLS} FROM blockers WHERE id = ?1"),
            [id.0],
            blocker_row,
        )
    }

    fn blockers(&self, object: Option<ObjectId>) -> StoreResult<Vec<BlockerRow>> {
        match object {
            None => self.all(
                &format!("SELECT {BLOCKER_COLS} FROM blockers ORDER BY id"),
                [],
                blocker_row,
            ),
            Some(o) => self.all(
                &format!("SELECT {BLOCKER_COLS} FROM blockers WHERE object_id = ?1 ORDER BY id"),
                [o.0],
                blocker_row,
            ),
        }
    }

    fn actions(&self, object: Option<ObjectId>) -> StoreResult<Vec<ActionRow>> {
        match object {
            None => self.all(
                &format!("SELECT {ACTION_COLS} FROM action_log ORDER BY id"),
                [],
                action_row,
            ),
            Some(o) => self.all(
                &format!("SELECT {ACTION_COLS} FROM action_log WHERE object_id = ?1 ORDER BY id"),
                [o.0],
                action_row,
            ),
        }
    }

    fn newest_action(&self, kind: Action) -> StoreResult<Option<ActionRow>> {
        self.one(
            &format!(
                "SELECT {ACTION_COLS} FROM action_log WHERE action = ?1 ORDER BY id DESC LIMIT 1"
            ),
            [kind.as_str()],
            action_row,
        )
    }

    fn session(&self, id: SessionId) -> StoreResult<Option<SessionRow>> {
        self.one(
            &format!("SELECT {SESSION_COLS} FROM sessions WHERE id = ?1"),
            [id.0],
            session_row,
        )
    }

    fn session_by_harness(
        &self,
        harness: &HarnessSlug,
        harness_session_id: &str,
    ) -> StoreResult<Option<SessionRow>> {
        self.one(
            &format!(
                "SELECT {SESSION_COLS} FROM sessions WHERE harness = ?1 AND harness_session_id = ?2"
            ),
            [harness.as_str(), harness_session_id],
            session_row,
        )
    }

    fn active_sessions_by_instance(
        &self,
        harness: &HarnessSlug,
        instance_id: &str,
        cwd: InstanceCwdFilter<'_>,
    ) -> StoreResult<Vec<SessionRow>> {
        match cwd {
            InstanceCwdFilter::Any => self.all(
                &format!(
                    "SELECT {SESSION_COLS} FROM sessions \
                     WHERE harness = ?1 AND instance_id = ?2 AND liveness = 'active' \
                     ORDER BY id"
                ),
                [harness.as_str(), instance_id],
                session_row,
            ),
            InstanceCwdFilter::Exact(dir) => self.all(
                &format!(
                    "SELECT {SESSION_COLS} FROM sessions \
                     WHERE harness = ?1 AND instance_id = ?2 AND start_cwd = ?3 \
                       AND liveness = 'active' \
                     ORDER BY id"
                ),
                [harness.as_str(), instance_id, dir],
                session_row,
            ),
            InstanceCwdFilter::Missing => self.all(
                &format!(
                    "SELECT {SESSION_COLS} FROM sessions \
                     WHERE harness = ?1 AND instance_id = ?2 AND start_cwd IS NULL \
                       AND liveness = 'active' \
                     ORDER BY id"
                ),
                [harness.as_str(), instance_id],
                session_row,
            ),
        }
    }

    fn sessions(&self) -> StoreResult<Vec<SessionRow>> {
        self.all(
            &format!("SELECT {SESSION_COLS} FROM sessions ORDER BY id"),
            [],
            session_row,
        )
    }

    fn session_links(&self, session: SessionId) -> StoreResult<Vec<SessionLinkRow>> {
        self.all(
            "SELECT src, dst, kind, link_source, rule FROM session_links \
             WHERE src = ?1 OR dst = ?1 ORDER BY created_at, src, dst, kind",
            [session.0],
            |r| {
                Ok(SessionLinkRow {
                    src: SessionId(r.get(0)?),
                    dst: SessionId(r.get(1)?),
                    kind: r.get(2)?,
                    link_source: r.get(3)?,
                    rule: r.get(4)?,
                })
            },
        )
    }

    fn snapshot(&self) -> StoreResult<bitrot_sanitation_core::dbio::Snapshot> {
        crate::dbio::snapshot(self.conn)
    }

    fn related_sessions(&self, session: SessionId) -> StoreResult<Vec<SessionId>> {
        self.all(
            &format!("{SCOPE_CTE} SELECT DISTINCT sid FROM scope ORDER BY sid"),
            [session.0],
            |r| Ok(SessionId(r.get(0)?)),
        )
    }

    fn related_session_provenance(
        &self,
        session: SessionId,
    ) -> StoreResult<Vec<(SessionId, ScopeProvenance)>> {
        self.all(
            &format!("{SCOPE_CTE} SELECT sid, MIN(inferred) FROM scope GROUP BY sid ORDER BY sid"),
            [session.0],
            |r| {
                let sid = SessionId(r.get(0)?);
                let inf: i64 = r.get(1)?;
                let prov = if inf == 0 {
                    ScopeProvenance::Authoritative
                } else {
                    ScopeProvenance::Inferred
                };
                Ok((sid, prov))
            },
        )
    }

    fn related_objects(&self, session: SessionId) -> StoreResult<Vec<ObjectRow>> {
        self.all(
            &format!(
                "{SCOPE_CTE} SELECT {OBJECT_COLS} FROM objects WHERE id IN \
                 (SELECT a.object_id FROM action_log AS a \
                  WHERE a.session_id IN (SELECT DISTINCT sid FROM scope) AND a.object_id IS NOT NULL \
                  AND a.action NOT IN ({NON_SCOPING})) \
                 ORDER BY id"
            ),
            [session.0],
            object_row,
        )
    }

    fn has_delivery_key(&self, key: &str) -> StoreResult<bool> {
        Ok(self
            .one(
                "SELECT 1 FROM hook_events WHERE delivery_key = ?1 LIMIT 1",
                [key],
                |r| r.get::<_, i64>(0),
            )?
            .is_some())
    }

    fn has_verified_start_hook(&self, session: SessionId) -> StoreResult<bool> {
        Ok(self
            .one(
                "SELECT 1 FROM hook_events \
                 WHERE session_id = ?1 AND outcome = 'ok' \
                   AND event IN ('session-start', 'session-created', 'session-fork', \
                                 'session-forked', 'subagent-start') \
                 LIMIT 1",
                [session.0],
                |r| r.get::<_, i64>(0),
            )?
            .is_some())
    }

    fn hook_events(&self) -> StoreResult<Vec<HookEventRow>> {
        self.all(
            &format!("SELECT {HOOK_EVENT_COLS} FROM hook_events ORDER BY id"),
            [],
            hook_event_row,
        )
    }

    fn related_hook_events(&self, session: SessionId) -> StoreResult<Vec<HookEventRow>> {
        self.all(
            &format!(
                "{SCOPE_CTE} SELECT {HOOK_EVENT_COLS} FROM hook_events \
                 WHERE session_id IN (SELECT DISTINCT sid FROM scope) ORDER BY id"
            ),
            [session.0],
            hook_event_row,
        )
    }

    fn hook_event_stats(&self, since: &str) -> StoreResult<Vec<HookEventStats>> {
        // One grouped pass over the table, then a lookup by ID for each
        // harness's newest row and newest plugin version.
        let groups = self.all(
            "SELECT harness, max(id), \
             count(*) FILTER (WHERE received_at >= ?1), \
             count(*) FILTER (WHERE received_at >= ?1 AND outcome = 'error'), \
             max(id) FILTER (WHERE plugin_version IS NOT NULL) \
             FROM hook_events GROUP BY harness ORDER BY harness",
            [since],
            |r| {
                Ok((
                    r.get::<_, i64>(1)?,
                    count(r.get(2)?),
                    count(r.get(3)?),
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )?;
        let mut out = Vec::with_capacity(groups.len());
        for (last_id, events, errors, version_id) in groups {
            let last = self
                .one(
                    "SELECT id, session_id, harness, event, outcome, plugin_version, received_at, \
                     delivery_key FROM hook_events WHERE id = ?1",
                    [last_id],
                    |r| {
                        Ok(HookEventRow {
                            id: Some(r.get(0)?),
                            session_id: r.get::<_, Option<i64>>(1)?.map(SessionId),
                            harness: parsed(r, 2)?,
                            event: r.get(3)?,
                            outcome: parsed(r, 4)?,
                            plugin_version: r.get(5)?,
                            received_at: r.get(6)?,
                            delivery_key: r.get(7)?,
                        })
                    },
                )?
                .ok_or_else(|| BrotError::new(ErrorCode::Io, "hook_events row vanished"))?;
            let plugin_version = match version_id {
                None => None,
                Some(id) => self
                    .one(
                        "SELECT plugin_version FROM hook_events WHERE id = ?1",
                        [id],
                        |r| r.get::<_, Option<String>>(0),
                    )?
                    .flatten(),
            };
            out.push(HookEventStats {
                harness: last.harness.clone(),
                last,
                plugin_version,
                events,
                errors,
            });
        }
        Ok(out)
    }

    fn registration_stats(&self, since: &str) -> StoreResult<RegistrationStats> {
        let unattributed: i64 = self
            .one(
                "SELECT count(*) FROM registrations WHERE created_at >= ?1 \
                 AND source = 'unattributed'",
                [since],
                |r| r.get(0),
            )?
            .unwrap_or(0);
        let rows = self.all(
            "SELECT s.harness, r.origin FROM registrations r \
             JOIN sessions s ON s.id = r.session_id \
             WHERE r.created_at >= ?1 AND r.source IN ('agent', 'agent-requested') \
             ORDER BY s.harness",
            [since],
            |r| Ok((parsed::<HarnessSlug>(r, 0)?, r.get::<_, String>(1)?)),
        )?;
        let mut resolved: Vec<(HarnessSlug, usize)> = Vec::new();
        for (h, origin) in rows {
            if origin_names_session_flag(&origin) {
                continue;
            }
            match resolved.last_mut() {
                Some((last, n)) if *last == h => *n += 1,
                _ => resolved.push((h, 1)),
            }
        }
        Ok(RegistrationStats {
            unattributed: count(unattributed),
            resolved,
        })
    }

    fn claim(&self, object: ObjectId) -> StoreResult<Option<ClaimRow>> {
        self.one(
            &format!("SELECT {CLAIM_COLS} FROM clean_claims WHERE object_id = ?1"),
            [object.0],
            claim_row,
        )
    }

    fn claims(&self, leader: Option<ObjectId>) -> StoreResult<Vec<ClaimRow>> {
        self.all(
            &format!(
                "SELECT {CLAIM_COLS} FROM clean_claims \
                 WHERE ?1 IS NULL OR leader_id = ?1 ORDER BY object_id"
            ),
            [leader.map(|l| l.0)],
            claim_row,
        )
    }

    fn quarantine_item(&self, id: QuarantineItemId) -> StoreResult<Option<QuarantineRow>> {
        self.one(
            &format!("SELECT {QUARANTINE_COLS} FROM quarantine_items WHERE id = ?1"),
            [id.0],
            quarantine_row,
        )
    }

    fn live_quarantine_item(&self, object: ObjectId) -> StoreResult<Option<QuarantineRow>> {
        self.one(
            &format!(
                "SELECT {QUARANTINE_COLS} FROM quarantine_items \
                 WHERE object_id = ?1 AND state IN ('pending','held')"
            ),
            [object.0],
            quarantine_row,
        )
    }

    fn quarantine_items(&self, states: &[QuarantineState]) -> StoreResult<Vec<QuarantineRow>> {
        let wanted = serde_json::to_string(&states.iter().map(|s| s.as_str()).collect::<Vec<_>>())
            .map_err(|e| BrotError::new(ErrorCode::Unexpected, e.to_string()))?;
        self.all(
            &format!(
                "SELECT {QUARANTINE_COLS} FROM quarantine_items \
                 WHERE json_array_length(?1) = 0 \
                    OR state IN (SELECT value FROM json_each(?1)) ORDER BY id"
            ),
            [wanted],
            quarantine_row,
        )
    }

    fn has_override(&self, object: ObjectId) -> StoreResult<bool> {
        Ok(self
            .one(
                "SELECT 1 FROM action_log WHERE object_id = ?1 AND action = 'override' LIMIT 1",
                [object.0],
                |r| r.get::<_, i64>(0),
            )?
            .is_some())
    }

    fn backup_ref(&self, id: BackupRefId) -> StoreResult<Option<BackupRefRow>> {
        self.one(
            &format!("SELECT {BACKUP_REF_COLS} FROM backup_refs WHERE id = ?1"),
            [id.0],
            backup_ref_row,
        )
    }

    fn backup_refs(&self, states: &[BackupRefState]) -> StoreResult<Vec<BackupRefRow>> {
        let wanted = serde_json::to_string(&states.iter().map(|s| s.as_str()).collect::<Vec<_>>())
            .map_err(|e| BrotError::new(ErrorCode::Unexpected, e.to_string()))?;
        self.all(
            &format!(
                "SELECT {BACKUP_REF_COLS} FROM backup_refs \
                 WHERE json_array_length(?1) = 0 \
                    OR state IN (SELECT value FROM json_each(?1)) ORDER BY id"
            ),
            [wanted],
            backup_ref_row,
        )
    }

    fn backup_refs_for_object(
        &self,
        object: ObjectId,
        states: &[BackupRefState],
    ) -> StoreResult<Vec<BackupRefRow>> {
        let wanted = serde_json::to_string(&states.iter().map(|s| s.as_str()).collect::<Vec<_>>())
            .map_err(|e| BrotError::new(ErrorCode::Unexpected, e.to_string()))?;
        self.all(
            &format!(
                "SELECT {BACKUP_REF_COLS} FROM backup_refs \
                 WHERE object_id = ?1 \
                   AND (json_array_length(?2) = 0 \
                        OR state IN (SELECT value FROM json_each(?2))) \
                 ORDER BY id"
            ),
            params![object.0, wanted],
            backup_ref_row,
        )
    }

    fn backup_refs_for_quarantine_item(
        &self,
        item: QuarantineItemId,
    ) -> StoreResult<Vec<BackupRefRow>> {
        self.all(
            &format!(
                "SELECT {BACKUP_REF_COLS} FROM backup_refs \
                 WHERE quarantine_item_id = ?1 ORDER BY id"
            ),
            [item.0],
            backup_ref_row,
        )
    }

    fn quarantine_summary(
        &self,
        cutoff: &str,
        max_size_bytes: Option<u64>,
    ) -> StoreResult<QuarantineSummary> {
        let (
            held_items,
            expired_items,
            total_size_bytes,
            remaining_size_bytes,
            oldest_held_moved_at,
            oldest_expired_moved_at,
        ): (i64, i64, i64, i64, Option<String>, Option<String>) = self
            .conn
            .query_row(
                "SELECT \
                   COUNT(*), \
                   COALESCE(SUM(CASE WHEN moved_at IS NOT NULL AND moved_at < ?1 THEN 1 ELSE 0 END), 0), \
                   COALESCE(SUM(CASE WHEN size_bytes > 0 THEN size_bytes ELSE 0 END), 0), \
                   COALESCE(SUM(CASE WHEN destroy_started_at IS NULL \
                     AND (moved_at IS NULL OR moved_at >= ?1) \
                     AND size_bytes > 0 THEN size_bytes ELSE 0 END), 0), \
                   MIN(moved_at), \
                   MIN(CASE WHEN moved_at IS NOT NULL AND moved_at < ?1 THEN moved_at END) \
                 FROM quarantine_items \
                 WHERE state = 'held' AND NOT EXISTS ( \
                       SELECT 1 FROM backup_refs b JOIN meta m ON m.key = 'preserve.hold.' || b.id || '.' || b.sha \
                       WHERE b.quarantine_item_id = quarantine_items.id AND b.state = 'held' AND m.value <> '')",
                [cutoff],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .map_err(|e| db_error(&e))?;

        let (expired_backup_refs, oldest_expired_backup_ref_at): (i64, Option<String>) = self
            .conn
            .query_row(
                "SELECT COUNT(*), MIN(b.created_at) \
                 FROM backup_refs b \
                 WHERE b.state = 'held' \
                   AND NOT EXISTS (SELECT 1 FROM meta m WHERE m.key = 'preserve.hold.' || b.id || '.' || b.sha AND m.value <> '') \
                   AND b.created_at < ?1 \
                   AND (b.quarantine_item_id IS NULL \
                        OR NOT EXISTS ( \
                             SELECT 1 FROM quarantine_items q \
                             WHERE q.id = b.quarantine_item_id AND q.state = 'held' \
                           ))",
                [cutoff],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| db_error(&e))?;

        let remaining_u64 = u64::try_from(remaining_size_bytes).unwrap_or(0);
        let mut size_evict_items = 0_u64;
        if let Some(cap) = max_size_bytes
            && cap > 0
            && remaining_u64 > cap
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT size_bytes FROM quarantine_items \
                     WHERE state = 'held' AND NOT EXISTS ( \
                       SELECT 1 FROM backup_refs b JOIN meta m ON m.key = 'preserve.hold.' || b.id || '.' || b.sha \
                       WHERE b.quarantine_item_id = quarantine_items.id AND b.state = 'held' AND m.value <> '') \
                       AND destroy_started_at IS NULL \
                       AND (moved_at IS NULL OR moved_at >= ?1) \
                       AND size_bytes > 0 \
                     ORDER BY moved_at ASC, id ASC",
                )
                .map_err(|e| db_error(&e))?;
            let mut rows = stmt.query([cutoff]).map_err(|e| db_error(&e))?;
            let mut cur = remaining_u64;
            while let Some(r) = rows.next().map_err(|e| db_error(&e))? {
                if cur <= cap {
                    break;
                }
                let sz = u64::try_from(r.get::<_, i64>(0).map_err(|e| db_error(&e))?).unwrap_or(0);
                size_evict_items += 1;
                cur = cur.saturating_sub(sz);
            }
        }

        Ok(QuarantineSummary {
            held_items: u64::try_from(held_items).unwrap_or(0),
            expired_items: u64::try_from(expired_items).unwrap_or(0),
            total_size_bytes: u64::try_from(total_size_bytes).unwrap_or(0),
            remaining_size_bytes: remaining_u64,
            size_evict_items,
            oldest_held_moved_at,
            oldest_expired_moved_at,
            expired_backup_refs: u64::try_from(expired_backup_refs).unwrap_or(0),
            oldest_expired_backup_ref_at,
        })
    }

    fn verify_schema_tables(&self) -> StoreResult<()> {
        const REQUIRED_TABLES: &[&str] = &[
            "action_log",
            "backup_refs",
            "blockers",
            "clean_claims",
            "hook_events",
            "meta",
            "notes",
            "object_links",
            "objects",
            "quarantine_items",
            "registrations",
            "session_links",
            "sessions",
        ];
        let existing: std::collections::HashSet<String> = self
            .all(
                "SELECT name FROM sqlite_master WHERE type = 'table'",
                [],
                |r| r.get::<_, String>(0),
            )?
            .into_iter()
            .collect();
        for table in REQUIRED_TABLES {
            if !existing.contains(*table) {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("database schema is missing required table '{table}'"),
                ));
            }
        }
        Ok(())
    }

    fn meta_get(&self, key: &str) -> StoreResult<Option<String>> {
        self.one("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
    }
}

impl StoreTx for Db<'_> {
    fn insert_object(&mut self, o: &NewObject) -> StoreResult<ObjectId> {
        let id = crate::dbio::next_id(self.conn, "objects")?;
        let lifetime = i64::from(o.status.ends_lifetime());
        self.insert(
            "INSERT INTO objects (id, type, subtype, locator_key, locator_json, status, \
             needs_validation, status_checked_at, status_reason, created_at, updated_at, \
             lifetime, intent, observed_state, observed_confidence, observed_fingerprint, \
             observed_reason, observed_at, ledger_state) \
             VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?7, ?7, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                o.type_key,
                o.subtype,
                o.locator_key,
                o.locator_json,
                o.status.as_str(),
                o.needs_validation,
                o.now,
                o.status_reason,
                id,
                lifetime,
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
        )
        .map(ObjectId)
    }

    fn set_status(&mut self, id: ObjectId, u: &StatusUpdate) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE objects SET status = ?2, status_reason = ?3, needs_validation = ?4, \
             validation_reason = CASE WHEN ?4 = 0 THEN NULL ELSE validation_reason END, \
             status_checked_at = ?6, updated_at = ?5, revision = revision + 1, \
             lifetime = CASE \
                 WHEN status NOT IN ('cleaned', 'gone', 'quarantined') \
                  AND ledger_state != 'restoring' \
                  AND ?2 IN ('cleaned', 'gone', 'quarantined') \
                 THEN lifetime + 1 \
                 ELSE lifetime \
             END, \
             intent = ?7, observed_state = ?8, observed_confidence = ?9, \
             observed_fingerprint = ?10, observed_reason = ?11, observed_at = ?12, \
             ledger_state = ?13 \
             WHERE id = ?1",
            params![
                id.0,
                u.status.as_str(),
                u.reason,
                u.needs_validation,
                u.now,
                u.checked_at,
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
        if n == 1 {
            Ok(())
        } else {
            Err(BrotError::new(ErrorCode::Io, format!("no object {id}")))
        }
    }

    fn set_close_metadata(&mut self, id: ObjectId, close: &CloseMetadata) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE objects SET close_verified = ?2, close_rule = ?3, \
             close_prior_status = ?4, close_bypass = ?5, revision = revision + 1 WHERE id = ?1",
            params![
                id.0,
                close
                    .verified
                    .map(bitrot_sanitation_core::model::CloseVerification::as_str),
                close.rule.as_deref(),
                close
                    .prior_status
                    .map(bitrot_sanitation_core::model::Status::as_str),
                i64::from(close.bypass),
            ],
        )?;
        one_row(n, || format!("no object {id}"))
    }

    fn set_provenance(&mut self, id: ObjectId, provenance: &ObjectProvenance) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE objects SET validation_reason = ?2, creation_sha = ?3, \
             repo_common_dir = ?4, creation_proving = ?5, revision = revision + 1 WHERE id = ?1",
            params![
                id.0,
                provenance
                    .validation_reason
                    .map(bitrot_sanitation_core::model::ValidationReason::as_str),
                provenance.creation_sha.as_deref(),
                provenance.repo_common_dir.as_deref(),
                i64::from(provenance.creation_proving),
            ],
        )?;
        one_row(n, || format!("no object {id}"))
    }

    fn meta_set(&mut self, key: &str, value: &str) -> StoreResult<()> {
        self.exec(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    fn insert_registration(
        &mut self,
        object: ObjectId,
        session: Option<SessionId>,
        source: Source,
        origin: &str,
        now: &str,
    ) -> StoreResult<RegistrationId> {
        let id = crate::dbio::next_id(self.conn, "registrations")?;
        let rid = self
            .insert(
                "INSERT INTO registrations (id, object_id, session_id, source, origin, created_at, \
                 lifetime) \
                 VALUES (?6, ?1, ?2, ?3, ?4, ?5, coalesce((SELECT lifetime FROM objects WHERE id = ?1), 0))",
                params![
                    object.0,
                    session.map(|s| s.0),
                    source.as_str(),
                    origin,
                    now,
                    id
                ],
            )
            .map(RegistrationId)?;
        self.exec(
            "UPDATE objects SET revision = revision + 1 WHERE id = ?1",
            [object.0],
        )?;
        Ok(rid)
    }

    fn bump_registration(
        &mut self,
        object: ObjectId,
        id: RegistrationId,
        now: &str,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE registrations \
             SET seen_count = seen_count + 1, \
                 last_seen_at = max(created_at, coalesce(last_seen_at, created_at), ?3) \
             WHERE id = ?1 AND object_id = ?2",
            params![id.0, object.0, now],
        )?;
        one_row(n, || format!("no registration {id} for {object}"))?;
        let m = self.exec(
            "UPDATE objects SET revision = revision + 1 WHERE id = ?1",
            [object.0],
        )?;
        one_row(m, || format!("no object {object}"))
    }

    fn insert_session(
        &mut self,
        harness: &HarnessSlug,
        harness_session_id: &str,
        start_source: StartSource,
        now: &str,
    ) -> StoreResult<SessionId> {
        let id = crate::dbio::next_id(self.conn, "sessions")?;
        self.insert(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at) \
             VALUES (?5, ?1, ?2, ?3, ?4)",
            params![
                harness.as_str(),
                harness_session_id,
                start_source.as_str(),
                now,
                id
            ],
        )
        .map(SessionId)
    }

    fn set_session_instance_id(
        &mut self,
        id: SessionId,
        instance_id: Option<&str>,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE sessions SET instance_id = ?2 WHERE id = ?1",
            params![id.0, instance_id],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn insert_note(&mut self, n: &NoteRow) -> StoreResult<()> {
        let id = crate::dbio::next_id(self.conn, "notes")?;
        self.exec(
            "INSERT INTO notes (id, object_id, session_id, body, created_at) VALUES (?5, ?1, ?2, ?3, ?4)",
            params![
                n.object_id.0,
                n.session_id.map(|s| s.0),
                n.body,
                n.created_at, id],
        )
        .map(drop)
    }

    fn insert_object_link(&mut self, src: ObjectId, dst: ObjectId, now: &str) -> StoreResult<bool> {
        self.exec(
            "INSERT INTO object_links (src, dst, kind, created_at) \
             VALUES (?1, ?2, 'depends_on', ?3) ON CONFLICT (src, dst, kind) DO NOTHING",
            params![src.0, dst.0, now],
        )
        .map(|n| n == 1)
    }

    fn insert_blocker(
        &mut self,
        object: ObjectId,
        b: &NewBlocker,
        session: Option<SessionId>,
        now: &str,
    ) -> StoreResult<BlockerId> {
        let id = crate::dbio::next_id(self.conn, "blockers")?;
        self.insert(
            "INSERT INTO blockers (id, object_id, kind, condition, reference, text, \
             created_by_session, created_at) VALUES (?8, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                object.0,
                b.kind.as_str(),
                b.condition.map(|c| c.as_str()),
                b.reference,
                b.text,
                session.map(|s| s.0),
                now,
                id
            ],
        )
        .map(BlockerId)
    }

    fn resolve_blocker(
        &mut self,
        id: BlockerId,
        session: Option<SessionId>,
        note: Option<&str>,
        now: &str,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE blockers SET state = 'resolved', resolved_by_session = ?2, \
             resolved_note = ?3, resolved_at = ?4 WHERE id = ?1",
            params![id.0, session.map(|s| s.0), note, now],
        )?;
        if n == 1 {
            Ok(())
        } else {
            Err(BrotError::new(ErrorCode::Io, format!("no blocker {id}")))
        }
    }

    fn record_evaluation(
        &mut self,
        id: BlockerId,
        result: &str,
        state: BlockerState,
        now: &str,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE blockers SET state = ?2, last_result = ?3, last_evaluated_at = ?4 \
             WHERE id = ?1",
            params![id.0, state.as_str(), result, now],
        )?;
        if n == 1 {
            Ok(())
        } else {
            Err(BrotError::new(ErrorCode::Io, format!("no blocker {id}")))
        }
    }

    fn append_action(&mut self, a: &ActionRow) -> StoreResult<ActionId> {
        let id = crate::dbio::next_id(self.conn, "action_log")?;
        self.insert(
            "INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, \
             hostname, machine_id, os_user, brot_version, detail) \
             VALUES (?12, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                a.ts,
                a.action.as_str(),
                a.object_id.map(|o| o.0),
                a.session_id.map(|s| s.0),
                a.harness.as_ref().map(HarnessSlug::as_str),
                a.trust.as_str(),
                a.hostname,
                a.machine_id,
                a.os_user,
                a.brot_version,
                a.detail,
                id
            ],
        )
        .map(ActionId)
    }

    fn import_tables(&mut self, tables: &bitrot_sanitation_core::dbio::Tables) -> StoreResult<()> {
        crate::dbio::import_tables(self.conn, tables)
    }

    fn prune_objects(&mut self, ids: &[ObjectId]) -> StoreResult<()> {
        crate::dbio::prune_objects(self.conn, ids)
    }

    fn insert_session_link(&mut self, l: &SessionLinkRow, now: &str) -> StoreResult<bool> {
        self.exec(
            "INSERT INTO session_links (src, dst, kind, link_source, rule, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (src, dst, kind) DO NOTHING",
            params![l.src.0, l.dst.0, l.kind, l.link_source, l.rule, now],
        )
        .map(|n| n == 1)
    }

    fn set_session_liveness(
        &mut self,
        id: SessionId,
        liveness: Liveness,
        checked_at: &str,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE sessions SET liveness = ?2, liveness_checked_at = ?3 WHERE id = ?1",
            params![id.0, liveness.as_str(), checked_at],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn set_session_process(&mut self, id: SessionId, p: &SessionProcess) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE sessions SET transcript_path = ?2, harness_pid = ?3, \
             harness_pid_started = ?4 WHERE id = ?1",
            params![
                id.0,
                p.transcript_path,
                p.harness_pid,
                p.harness_pid_started
            ],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn set_session_start(
        &mut self,
        id: SessionId,
        source: StartSource,
        cwd: Option<&str>,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE sessions SET start_source = ?2, start_cwd = ?3 WHERE id = ?1",
            params![id.0, source.as_str(), cwd],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn set_session_end(&mut self, id: SessionId, end: Option<&SessionEnd>) -> StoreResult<()> {
        let liveness = if end.is_some() {
            Liveness::Ended
        } else {
            Liveness::Active
        };
        let n = self.exec(
            "UPDATE sessions SET liveness = ?2, end_reason = ?3, ended_at = ?4 WHERE id = ?1",
            params![
                id.0,
                liveness.as_str(),
                end.map(|e| e.reason.as_str()),
                end.map(|e| e.at.as_str())
            ],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn set_last_event(&mut self, id: SessionId, at: &str) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE sessions SET last_event_at = ?2 WHERE id = ?1",
            params![id.0, at],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn set_last_fyi(&mut self, id: SessionId, at: &str) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE sessions SET last_fyi_at = ?2 WHERE id = ?1",
            params![id.0, at],
        )?;
        one_row(n, || format!("no session {id}"))
    }

    fn set_commands(&mut self, id: ObjectId, c: &ObjectCommands, now: &str) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE objects SET delete_command = ?2, check_command = ?3, check_timeout_ms = ?4, \
             updated_at = ?5, revision = revision + 1 WHERE id = ?1",
            params![
                id.0,
                c.delete_command,
                c.check_command,
                c.check_timeout_ms,
                now
            ],
        )?;
        one_row(n, || format!("no object {id}"))
    }

    fn set_orphaned(&mut self, id: ObjectId, orphaned: bool, now: &str) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE objects SET orphaned = ?2, updated_at = ?3, revision = revision + 1 \
             WHERE id = ?1",
            params![id.0, orphaned, now],
        )?;
        one_row(n, || format!("no object {id}"))
    }

    fn insert_hook_event(&mut self, e: &HookEventRow) -> StoreResult<i64> {
        self.insert(
            "INSERT INTO hook_events (session_id, harness, event, outcome, plugin_version, \
             received_at, delivery_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                e.session_id.map(|s| s.0),
                e.harness.as_str(),
                e.event,
                e.outcome.as_str(),
                e.plugin_version,
                e.received_at,
                e.delivery_key,
            ],
        )
    }

    fn insert_claim(&mut self, c: &ClaimRow) -> StoreResult<()> {
        self.exec_or(
            "INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, \
             session_id, mode, backup_ref, effect_started_at, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                c.object_id.0,
                c.leader_id.0,
                c.prior_status.as_str(),
                c.prior_reason,
                c.session_id.map(|s| s.0),
                c.mode.map(|m| m.as_str()),
                c.backup_ref,
                c.effect_started_at,
                c.created_at,
            ],
            rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY,
            || claim_taken(c.object_id),
        )
        .map(drop)
    }

    fn delete_claims(&mut self, leader: ObjectId) -> StoreResult<usize> {
        self.exec("DELETE FROM clean_claims WHERE leader_id = ?1", [leader.0])
    }

    fn set_effect_started(&mut self, object: ObjectId, at: &str) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE clean_claims SET effect_started_at = ?2 WHERE object_id = ?1",
            params![object.0, at],
        )?;
        one_row(n, || format!("no claim row for {object}"))
    }

    fn insert_quarantine_item(&mut self, q: &NewQuarantineItem) -> StoreResult<QuarantineItemId> {
        self.exec_or(
            "INSERT INTO quarantine_items (object_id, original_path, quarantine_path, method, \
             state, created_at, attempt_token) VALUES (?1, ?2, ?3, 'rename', 'pending', ?4, ?5)",
            params![
                q.object_id.0,
                q.original_path,
                q.quarantine_path,
                q.now,
                q.attempt_token
            ],
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE,
            || live_row_taken(q.object_id),
        )?;
        Ok(QuarantineItemId(self.conn.last_insert_rowid()))
    }

    fn set_quarantine_place(
        &mut self,
        id: QuarantineItemId,
        area_id: &str,
        quarantine_path: &str,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE quarantine_items SET area_id = ?2, quarantine_path = ?3 WHERE id = ?1",
            params![id.0, area_id, quarantine_path],
        )?;
        one_row(n, || format!("no quarantine item {id}"))
    }

    fn set_quarantine_size(&mut self, id: QuarantineItemId, size_bytes: i64) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE quarantine_items SET size_bytes = ?2 WHERE id = ?1",
            params![id.0, size_bytes],
        )?;
        one_row(n, || format!("no quarantine item {id}"))
    }

    fn set_quarantine_marker(
        &mut self,
        id: QuarantineItemId,
        marker: QuarantineMarker,
        at: Option<&str>,
    ) -> StoreResult<()> {
        // The column name comes from a fixed match, never from input.
        let n = self.exec(
            &format!(
                "UPDATE quarantine_items SET {} = ?2 WHERE id = ?1",
                marker.column()
            ),
            params![id.0, at],
        )?;
        one_row(n, || format!("no quarantine item {id}"))
    }

    fn set_quarantine_state(
        &mut self,
        id: QuarantineItemId,
        state: QuarantineState,
        at: &str,
    ) -> StoreResult<()> {
        let Some(row) = self.quarantine_item(id)? else {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!("no quarantine item {id}"),
            ));
        };
        if state == QuarantineState::Held && row.verified_at.is_none() {
            return Err(unverified_hold(id));
        }
        let sql = match state {
            QuarantineState::Held => {
                "UPDATE quarantine_items SET state = ?2, moved_at = ?3 WHERE id = ?1"
            }
            QuarantineState::Pending => {
                "UPDATE quarantine_items SET state = ?2 WHERE id = ?1 AND ?3 = ?3"
            }
            QuarantineState::Abandoned | QuarantineState::Restored | QuarantineState::Purged => {
                "UPDATE quarantine_items SET state = ?2, closed_at = ?3 WHERE id = ?1"
            }
        };
        let n = self.exec_or(
            sql,
            params![id.0, state.as_str(), at],
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE,
            || live_row_taken(row.object_id),
        )?;
        one_row(n, || format!("no quarantine item {id}"))
    }

    fn insert_backup_ref(&mut self, item: &NewBackupRef) -> StoreResult<BackupRefId> {
        let id = crate::dbio::next_id(self.conn, "backup_refs")?;
        self.insert(
            "INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, \
             sha, created_at, state) VALUES (?7, ?1, ?2, ?3, ?4, ?5, ?6, 'held')",
            params![
                item.object_id.0,
                item.quarantine_item_id.map(|q| q.0),
                item.repo_common_dir,
                item.ref_name,
                item.sha,
                item.now,
                id,
            ],
        )
        .map(BackupRefId)
    }

    fn set_backup_ref_state(
        &mut self,
        id: BackupRefId,
        state: BackupRefState,
        at: &str,
    ) -> StoreResult<()> {
        let sql = match state {
            BackupRefState::Held => {
                "UPDATE backup_refs SET state = ?2, closed_at = NULL WHERE id = ?1 AND ?3 = ?3"
            }
            BackupRefState::Restored | BackupRefState::Purged => {
                "UPDATE backup_refs SET state = ?2, closed_at = ?3 WHERE id = ?1"
            }
        };
        let n = self.exec(sql, params![id.0, state.as_str(), at])?;
        one_row(n, || format!("no backup ref {id}"))
    }

    fn set_backup_ref_restore_started(
        &mut self,
        id: BackupRefId,
        at: Option<&str>,
    ) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE backup_refs SET restore_started_at = ?2 WHERE id = ?1",
            params![id.0, at],
        )?;
        one_row(n, || format!("no backup ref {id}"))
    }

    fn increment_lifetime(&mut self, id: ObjectId) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE objects SET lifetime = lifetime + 1, revision = revision + 1 WHERE id = ?1",
            params![id.0],
        )?;
        one_row(n, || format!("no object {id}"))
    }

    fn detach_backup_ref(&mut self, id: BackupRefId, new_object: ObjectId) -> StoreResult<()> {
        let n = self.exec(
            "UPDATE backup_refs SET object_id = ?2, quarantine_item_id = NULL, \
             restore_started_at = NULL WHERE id = ?1",
            params![id.0, new_object.0],
        )?;
        one_row(n, || format!("no backup ref {id}"))
    }

    fn reassign_post_hold_rows(&mut self, spec: &PostHoldSplit) -> StoreResult<()> {
        self.exec(
            "UPDATE objects SET lifetime = ?2 WHERE id = ?1",
            params![spec.new_object.0, spec.new_lifetime],
        )?;
        for rid in &spec.registrations {
            self.exec(
                "UPDATE registrations SET object_id = ?2, lifetime = ?3 \
                 WHERE id = ?1 AND object_id = ?4",
                params![
                    rid.0,
                    spec.new_object.0,
                    spec.new_lifetime,
                    spec.old_object.0
                ],
            )?;
        }
        if !spec.note_indices.is_empty() {
            let note_ids: Vec<i64> = self.all(
                "SELECT id FROM notes WHERE object_id = ?1 ORDER BY id",
                [spec.old_object.0],
                |r| r.get(0),
            )?;
            for &idx in &spec.note_indices {
                if let Some(&nid) = note_ids.get(idx) {
                    self.exec(
                        "UPDATE notes SET object_id = ?2 WHERE id = ?1",
                        params![nid, spec.new_object.0],
                    )?;
                }
            }
        }
        for bid in &spec.blockers {
            self.exec(
                "UPDATE blockers SET object_id = ?2 WHERE id = ?1 AND object_id = ?3",
                params![bid.0, spec.new_object.0, spec.old_object.0],
            )?;
        }
        let new_ref = spec.new_object.to_string();
        for bid in &spec.inbound_blockers {
            self.exec(
                "UPDATE blockers SET reference = ?2 WHERE id = ?1",
                params![bid.0, new_ref],
            )?;
        }
        for src in &spec.inbound_link_srcs {
            if *src == spec.new_object {
                continue;
            }
            let exists: Option<i64> = self.one(
                "SELECT 1 FROM object_links WHERE src = ?1 AND dst = ?2 AND kind = 'depends_on' LIMIT 1",
                params![src.0, spec.new_object.0],
                |r| r.get(0),
            )?;
            if exists.is_some() {
                self.exec(
                    "DELETE FROM object_links WHERE src = ?1 AND dst = ?2 AND kind = 'depends_on'",
                    params![src.0, spec.old_object.0],
                )?;
            } else {
                self.exec(
                    "UPDATE object_links SET dst = ?3 WHERE src = ?1 AND dst = ?2 AND kind = 'depends_on'",
                    params![src.0, spec.old_object.0, spec.new_object.0],
                )?;
            }
        }
        Ok(())
    }
}

fn one_row(n: usize, what: impl FnOnce() -> String) -> StoreResult<()> {
    if n == 1 {
        Ok(())
    } else {
        Err(BrotError::new(ErrorCode::Io, what()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use bitrot_sanitation_core::model::{NewObject, Status};
    use bitrot_sanitation_core::store::{self, Store};
    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    use super::SqliteStore;

    /// Every insert runs the same statement text whatever ID it assigns,
    /// so `prepare_cached` reuses one prepared statement instead of
    /// preparing a new one per row.
    #[test]
    fn inserts_keep_their_statement_text_constant() {
        let dir = std::env::temp_dir().join(format!(
            "brot-sqlite-trace-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        let store = SqliteStore::open(&dir.join("brot.db")).unwrap();
        let seen: Arc<StdMutex<Vec<String>>> = Arc::default();
        let sink = Arc::clone(&seen);
        store
            .conn
            .lock()
            .unwrap()
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |e: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(_, sql) = e
                        && sql.starts_with("INSERT INTO objects")
                    {
                        sink.lock().unwrap().push(sql.to_owned());
                    }
                }),
            )
            .unwrap();
        for k in 0..3 {
            store::write(&store as &dyn Store, |tx| {
                tx.insert_object(&NewObject {
                    type_key: "file".to_owned(),
                    subtype: None,
                    locator_key: format!("/w/{k}"),
                    locator_json: "{}".to_owned(),
                    status: Status::Active,
                    needs_validation: false,
                    status_reason: "registered".to_owned(),
                    now: "2026-11-14T00:00:00.000Z".to_owned(),
                    planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
                })
            })
            .unwrap();
        }
        let texts = seen.lock().unwrap().clone();
        assert_eq!(texts.len(), 3, "{texts:#?}");
        assert!(
            texts.iter().all(|t| *t == texts[0]),
            "distinct texts: {texts:#?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
