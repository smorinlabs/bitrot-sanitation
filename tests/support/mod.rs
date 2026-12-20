//! Shared helpers for the facade's integration tests.
#![allow(dead_code, reason = "each test crate uses a different subset")]

pub mod brot;
pub mod repo;
pub mod volumes;

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh, empty, `realpath`-resolved directory under Cargo's per-target
/// temp dir, wrapped in a [`TempDirGuard`] that removes it on drop. `realpath`
/// matters on macOS, where `/var` and `/tmp` resolve through `/private`.
pub fn temp_dir(label: &str) -> TempDirGuard {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = sandbox().join(format!(
        "{label}-{}-{n}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    TempDirGuard::new(std::fs::canonicalize(&dir).expect("canonicalize temp dir"))
}

/// Make any read-only directories under `dir` writable (without following
/// symlinks) so recursive removal succeeds even on read-only fixtures.
#[cfg(unix)]
fn make_tree_writable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        let mode = meta.permissions().mode();
        if mode & 0o700 != 0o700 {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700));
        }
        if let Ok(it) = std::fs::read_dir(path) {
            for entry in it.flatten() {
                make_tree_writable(&entry.path());
            }
        }
    }
}

/// Remove a temporary test directory created by [`temp_dir`], making any
/// read-only subdirectories writable first (without following symlinks).
/// Best-effort: never panics in `Drop`, and preserves the directory when the
/// current thread is panicking so failed tests remain inspectable on disk.
pub fn cleanup_temp_dir(dir: &std::path::Path) {
    if std::thread::panicking() || !dir.exists() {
        return;
    }
    #[cfg(unix)]
    make_tree_writable(dir);
    let _ = std::fs::remove_dir_all(dir);
}

/// RAII guard that removes `dir` when dropped (preserving it when the current
/// thread is panicking so failed tests remain inspectable on disk).
#[must_use = "dropping a TempDirGuard immediately removes the directory"]
#[derive(Debug)]
pub struct TempDirGuard(PathBuf);

impl TempDirGuard {
    /// Wrap a temporary directory root for RAII cleanup.
    pub fn new(dir: PathBuf) -> Self {
        Self(dir)
    }

    /// The directory path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Alias for [`Self::path`], matching [`PathBuf::as_path`].
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// An owned copy of the directory path.
    #[must_use]
    pub fn to_path_buf(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Deref for TempDirGuard {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDirGuard {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempDirGuard {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        cleanup_temp_dir(&self.0);
    }
}

/// RAII handle to a database file inside a fresh temporary directory; dropping
/// it removes the enclosing directory (unless the current thread is panicking).
#[must_use = "dropping a TempDb immediately removes its enclosing directory"]
#[derive(Debug)]
pub struct TempDb {
    _dir: TempDirGuard,
    path: PathBuf,
}

impl TempDb {
    /// The database file path (`<dir>/brot.db`).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The enclosing temporary directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self._dir.path()
    }
}

impl Deref for TempDb {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempDb {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<std::ffi::OsStr> for TempDb {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path.as_os_str()
    }
}

/// A database path inside a fresh temp dir, cleaned up on drop.
pub fn fresh_db(label: &str) -> TempDb {
    let dir = temp_dir(label);
    let path = dir.join("brot.db");
    TempDb { _dir: dir, path }
}

/// Recursively copy `src` into `dst` (which must not yet exist), preserving
/// regular files, directories, file permissions, and Unix symlinks without
/// spawning a subprocess.
pub fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).expect("create copy dest dir");
    for entry in std::fs::read_dir(src).expect("read template dir") {
        let entry = entry.expect("dir entry");
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src_path).expect("symlink_metadata");
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let target = std::fs::read_link(&src_path).expect("read_link");
                std::os::unix::fs::symlink(target, &dst_path).expect("symlink");
            }
        } else if meta.is_dir() {
            copy_dir_all(&src_path, &dst_path);
        } else {
            std::fs::copy(&src_path, &dst_path).expect("copy template file");
            #[cfg(unix)]
            {
                let _ = std::fs::set_permissions(&dst_path, meta.permissions());
            }
        }
    }
}

const TEMPLATE_MANIFEST_HEADER: &str = "brot-template-manifest-v1";
const TEMPLATE_MANIFEST_FOOTER: &str = "brot-template-manifest-end";

fn templates_root() -> PathBuf {
    // On GitHub Actions, keep test templates in RUNNER_TEMP (outside `target/`)
    // so `Swatinem/rust-cache` never archives or strips nested `.git/` dirs from
    // cached fixtures. Locally, stay under `CARGO_TARGET_TMPDIR` so `cargo clean`
    // removes them and executable stub binaries stay on the build filesystem.
    if let Ok(runner_temp) = std::env::var("RUNNER_TEMP")
        && !runner_temp.is_empty()
    {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        fnv1a_64_update(&mut h, env!("CARGO_TARGET_TMPDIR").as_bytes());
        fnv1a_64_update(&mut h, &[0]);
        if let Ok(run_id) = std::env::var("GITHUB_RUN_ID") {
            fnv1a_64_update(&mut h, run_id.as_bytes());
        }
        fnv1a_64_update(&mut h, &[0]);
        if let Ok(attempt) = std::env::var("GITHUB_RUN_ATTEMPT") {
            fnv1a_64_update(&mut h, attempt.as_bytes());
        }
        return PathBuf::from(runner_temp).join(format!("brot-templates-{h:016x}"));
    }
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("templates-v2")
}

fn collect_relative_paths(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir != root => return,
        Err(e) => panic!("read template staging dir {}: {e}", dir.display()),
    };
    for entry in entries {
        let entry = entry.expect("template staging dir entry");
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            // Skip transient entries (e.g. background lock/metadata files) that
            // vanished between `read_dir` and `lstat`.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => panic!("stat template staging entry {}: {e}", path.display()),
        };
        let rel = path
            .strip_prefix(root)
            .expect("template path under staging root")
            .to_str()
            .expect("utf-8 template relative path");
        assert!(!rel.contains('\0'), "template path contains NUL: {rel}");
        out.push(rel.to_owned());
        if meta.is_dir() {
            collect_relative_paths(root, &path, out);
        }
    }
}

fn template_is_intact(entry_dir: &std::path::Path) -> bool {
    let payload = entry_dir.join("payload");
    if !payload.is_dir() {
        return false;
    }
    let Ok(manifest) = std::fs::read_to_string(entry_dir.join("manifest.txt")) else {
        return false;
    };
    let mut parts = manifest.split('\0');
    if parts.next() != Some(TEMPLATE_MANIFEST_HEADER) {
        return false;
    }
    if parts.next_back() != Some(TEMPLATE_MANIFEST_FOOTER) {
        return false;
    }
    parts.all(|rel| !rel.is_empty() && std::fs::symlink_metadata(payload.join(rel)).is_ok())
}

/// Build or reuse a manifest-verified immutable template under `root/<name>`.
/// If any recorded file, directory, or dotfile (such as `.git/config`) is
/// missing, the template is rebuilt cleanly under an exclusive lock.
pub fn ensure_template_dir_in(
    root: &std::path::Path,
    name: &str,
    build: impl FnOnce(&std::path::Path),
) -> PathBuf {
    let entry_dir = root.join(name);
    if template_is_intact(&entry_dir) {
        return entry_dir.join("payload");
    }
    std::fs::create_dir_all(root).expect("create templates root");
    let lock_path = root.join(format!(".lock-{name}"));
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open template lock file");
    lock_file.lock().expect("lock template build");
    if template_is_intact(&entry_dir) {
        return entry_dir.join("payload");
    }
    if entry_dir.exists() {
        #[cfg(unix)]
        make_tree_writable(&entry_dir);
        std::fs::remove_dir_all(&entry_dir).expect("remove corrupted template dir");
    }
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let tmp = root.join(format!(
        ".tmp-{name}-{}-{n}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    let staging_payload = tmp.join("payload");
    std::fs::create_dir_all(&staging_payload).expect("create template staging dir");
    build(&staging_payload);
    let mut paths = Vec::new();
    collect_relative_paths(&staging_payload, &staging_payload, &mut paths);
    paths.sort();
    let mut manifest = String::from(TEMPLATE_MANIFEST_HEADER);
    manifest.push('\0');
    for rel in &paths {
        manifest.push_str(rel);
        manifest.push('\0');
    }
    manifest.push_str(TEMPLATE_MANIFEST_FOOTER);
    std::fs::write(tmp.join("manifest.txt"), manifest).expect("write template manifest");
    std::fs::rename(&tmp, &entry_dir).unwrap_or_else(|e| {
        panic!(
            "publish template dir {} -> {}: {e}",
            tmp.display(),
            entry_dir.display()
        )
    });
    drop(lock_file);
    entry_dir.join("payload")
}

/// Return an immutable, manifest-verified on-disk template directory, building
/// it once atomically across parallel test processes. Callers must treat the
/// returned directory as read-only and copy from it into their own temp dir.
pub fn ensure_template_dir(name: &str, build: impl FnOnce(&std::path::Path)) -> PathBuf {
    let root = templates_root();
    ensure_template_dir_in(&root, name, build)
}

/// Deterministic 64-bit FNV-1a update for fingerprinting on-disk test templates.
pub fn fnv1a_64_update(state: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *state ^= u64::from(b);
        *state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// Deterministic 64-bit FNV-1a hash of `bytes`.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    fnv1a_64_update(&mut h, bytes);
    h
}

/// Encode `value` as a double-quoted `git-config(1)` value so characters such
/// as `#`, `;`, spaces, quotes, and backslashes survive verbatim.
pub fn encode_git_config_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// POSIX single-quote `value` for safe interpolation into shell-evaluated git
/// settings such as `core.sshCommand`.
pub fn shell_quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Replace `placeholder` inside a copied `.git/config` file with `value`
/// encoded as a valid `git-config(1)` value.
pub fn retarget_git_config_placeholder(cfg_path: &std::path::Path, placeholder: &str, value: &str) {
    let cfg = std::fs::read_to_string(cfg_path).expect("read copied git config");
    let encoded = encode_git_config_value(value);
    let updated = cfg.replace(placeholder, &encoded);
    assert_ne!(
        updated,
        cfg,
        "failed to retarget placeholder {placeholder} in {}",
        cfg_path.display()
    );
    std::fs::write(cfg_path, updated).expect("write retargeted git config");
}

/// Path to a pre-migrated empty SQLite database template (shared read-only
/// across tests in this target dir, keyed by schema `user_version`, crate
/// version, and a content fingerprint of `src/migrations/` + `src/sqlite.rs`).
pub fn empty_migrated_db_template() -> PathBuf {
    static TEMPLATE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    TEMPLATE
        .get_or_init(|| {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            fnv1a_64_update(
                &mut h,
                &bitrot_sanitation::sqlite::latest_version().to_le_bytes(),
            );
            fnv1a_64_update(&mut h, env!("CARGO_PKG_VERSION").as_bytes());
            fnv1a_64_update(&mut h, &[0]);
            let mut migration_files = files_in(&root.join("src/migrations"));
            migration_files.sort();
            for path in migration_files {
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        fnv1a_64_update(&mut h, name.as_bytes());
                    }
                    fnv1a_64_update(&mut h, &[0]);
                    let bytes = std::fs::read(&path).expect("read migration file for fingerprint");
                    fnv1a_64_update(&mut h, &bytes);
                    fnv1a_64_update(&mut h, &[0]);
                }
            }
            let sqlite_rs = std::fs::read(root.join("src/sqlite.rs")).expect("read src/sqlite.rs");
            fnv1a_64_update(&mut h, &sqlite_rs);

            let name = format!(
                "empty-migrated-v{}-{h:016x}",
                bitrot_sanitation::sqlite::latest_version()
            );
            let dir = ensure_template_dir(&name, |staging| {
                let db = staging.join("brot.db");
                drop(
                    bitrot_sanitation::sqlite::SqliteStore::open(&db)
                        .expect("build empty migrated db template"),
                );
            });
            dir.join("brot.db")
        })
        .clone()
}

/// Copy the pre-migrated empty SQLite template into `dst` (creating parent
/// directories and setting private `0o600` permissions on Unix).
pub fn copy_migrated_db_to(dst: &std::path::Path) {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).expect("create db parent dir");
    }
    std::fs::copy(empty_migrated_db_template(), dst).expect("copy migrated db template");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o600))
            .expect("chmod copied db");
    }
}

/// A fresh pre-migrated database file inside a fresh temp dir (skips repeating
/// full schema migrations in high-iteration store/proptest cases).
pub fn fresh_migrated_db(label: &str) -> TempDb {
    let db = fresh_db(label);
    copy_migrated_db_to(&db);
    db
}

/// Every file in `dir`, sorted (empty when `dir` is missing).
pub fn files_in(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|it| it.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// The variables that pick the caller's session (design §10.2); binary
/// tests remove them so they do not depend on the runner's environment.
pub const SESSION_ENV: [&str; 9] = [
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "BORG1_SESSION_ID",
    "PI_SESSION_ID",
    "DSH_SESSION_ID",
];

/// The variables that locate each harness's own configuration, which
/// `doctor` reads (design §10.5). Binary tests that run `doctor` remove
/// them and set `HOME` to a temp directory, so the owner's real harness
/// configuration is never read.
pub const HARNESS_CONFIG_ENV: [&str; 6] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
    "PI_CODING_AGENT_DIR",
    "DSH_HOME",
    "XDG_DATA_HOME",
];

/// Point every configuration layer at an empty directory (design §13), so a
/// test never reads the real `~/.config/brot` or `/etc/xdg`. Pass the pairs
/// to `.envs(..)` and also remove `BROT_CONFIG`.
pub fn config_env() -> [(&'static str, PathBuf); 2] {
    let empty = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-config");
    [
        ("XDG_CONFIG_HOME", empty.join("home")),
        ("XDG_CONFIG_DIRS", empty.join("dirs")),
    ]
}

/// The parent of every test directory: `CARGO_TARGET_TMPDIR/sandbox`,
/// holding an empty `.git` directory. `CARGO_TARGET_TMPDIR` lies inside this
/// checkout, so without that marker the project-config walk (design §13)
/// from a test directory would climb to the checkout's root and read its
/// `.brot/brot_config.toml`, if one existed. git ignores an empty `.git`.
fn sandbox() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sandbox");
    std::fs::create_dir_all(root.join(".git")).expect("create sandbox");
    root
}

/// Canonical path to the shared sandbox root, used for `GIT_CEILING_DIRECTORIES`
/// so `git` invocations inside test directories never ascend into the host
/// checkout and its sibling worktrees.
pub fn sandbox_root() -> PathBuf {
    let root = sandbox();
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// A working directory for binary tests that need none of their own; its
/// project-config walk ends inside the sandbox.
pub fn isolated_cwd() -> PathBuf {
    let dir = sandbox().join("cwd");
    std::fs::create_dir_all(&dir).expect("create cwd");
    std::fs::canonicalize(&dir).expect("canonicalize cwd")
}

/// Set object `id`'s check command (`argv_json`, JSON text) in the database
/// at `db` the way `brot object update --check-command` run by a human
/// records it: the column, and the `update` action naming it on this
/// database's machine. A binary test has no terminal, so it cannot be
/// `human` through the CLI; brot refuses to run a check command no such
/// action set (P06 review round 2, F3).
pub fn set_check_as_human(db: &std::path::Path, id: i64, argv_json: &str) {
    let conn = rusqlite::Connection::open(db).expect("open the test database");
    let n = conn
        .execute(
            "UPDATE objects SET check_command = ?1 WHERE id = ?2",
            rusqlite::params![argv_json, id],
        )
        .expect("set the column");
    assert_eq!(n, 1, "no object {id}");
    let detail = format!("{{\"check_command\":{argv_json}}}");
    conn.execute(
        "INSERT INTO action_log (ts, action, object_id, trust, hostname, machine_id, os_user, \
         brot_version, detail) VALUES ('2026-11-14T00:00:00.000Z', 'update', ?1, 'human', 'host', \
         (SELECT value FROM meta WHERE key = 'machine_id'), 'user', 'test', ?2)",
        rusqlite::params![id, detail],
    )
    .expect("record the update");
}
