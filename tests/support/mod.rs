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
    std::fs::create_dir_all(dst)
        .unwrap_or_else(|e| panic!("create copy dest dir {}: {e}", dst.display()));
    for entry in std::fs::read_dir(src)
        .unwrap_or_else(|e| panic!("read template dir {}: {e}", src.display()))
    {
        let entry =
            entry.unwrap_or_else(|e| panic!("read template dir entry in {}: {e}", src.display()));
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src_path)
            .unwrap_or_else(|e| panic!("symlink_metadata {}: {e}", src_path.display()));
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let target = std::fs::read_link(&src_path)
                    .unwrap_or_else(|e| panic!("read_link {}: {e}", src_path.display()));
                std::os::unix::fs::symlink(&target, &dst_path).unwrap_or_else(|e| {
                    panic!(
                        "symlink {} -> {}: {e}",
                        dst_path.display(),
                        target.display()
                    )
                });
            }
        } else if meta.is_dir() {
            copy_dir_all(&src_path, &dst_path);
        } else {
            std::fs::copy(&src_path, &dst_path).unwrap_or_else(|e| {
                panic!(
                    "copy template file {} -> {}: {e}",
                    src_path.display(),
                    dst_path.display()
                )
            });
            #[cfg(unix)]
            {
                let _ = std::fs::set_permissions(&dst_path, meta.permissions());
            }
        }
    }
}

const TEMPLATE_MANIFEST_HEADER: &str = "brot-template-manifest-v1";
const TEMPLATE_MANIFEST_FOOTER: &str = "brot-template-manifest-end";
const TEMPLATE_CURRENT_FILE: &str = "current";
const TEMPLATE_GEN_LOCK_FILE: &str = ".lock";
const TEMPLATE_GEN_PREFIX: &str = "gen-";
const TEMPLATE_TMP_PREFIX: &str = ".tmp-";

/// Shared RAII lease on an immutable, manifest-verified on-disk template
/// payload directory.
///
/// While this lease is held, concurrent rebuilds publish a new generation
/// directory and atomically swap the `current` pointer without deleting this
/// generation out from under active readers.
#[derive(Debug)]
#[must_use = "keep the TemplateLease alive while reading or copying from the template"]
pub struct TemplateLease {
    payload: PathBuf,
    _lock: std::fs::File,
}

impl TemplateLease {
    /// Path to the immutable template payload directory.
    pub fn path(&self) -> &std::path::Path {
        &self.payload
    }

    /// Join `rel` onto the immutable template payload directory.
    pub fn join(&self, rel: impl AsRef<std::path::Path>) -> PathBuf {
        self.payload.join(rel)
    }

    /// Consume the lease and return the payload path, releasing the shared
    /// lock. Callers copying from the template should prefer keeping the
    /// [`TemplateLease`] alive across the copy.
    pub fn into_path(self) -> PathBuf {
        self.payload
    }
}

struct StagingCleanupGuard(Option<PathBuf>);

impl StagingCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            #[cfg(unix)]
            make_tree_writable(&path);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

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
        return PathBuf::from(runner_temp).join(format!("brot-templates-v3-{h:016x}"));
    }
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("templates-v3")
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

fn template_is_intact(gen_dir: &std::path::Path) -> bool {
    if !gen_dir.join(TEMPLATE_GEN_LOCK_FILE).is_file() {
        return false;
    }
    let payload = gen_dir.join("payload");
    if !payload.is_dir() {
        return false;
    }
    let Ok(manifest) = std::fs::read_to_string(gen_dir.join("manifest.txt")) else {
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

fn read_current_gen_name(entry_root: &std::path::Path) -> Option<String> {
    let raw = std::fs::read_to_string(entry_root.join(TEMPLATE_CURRENT_FILE)).ok()?;
    let name = raw.trim();
    if name.is_empty()
        || !name.starts_with(TEMPLATE_GEN_PREFIX)
        || name.contains('/')
        || name.contains('\\')
    {
        return None;
    }
    Some(name.to_owned())
}

fn try_acquire_current_lease(entry_root: &std::path::Path) -> Option<TemplateLease> {
    // Retry briefly when a concurrent rebuild swaps `current` and GCs the
    // previous generation between reading `current` and locking `gen/.lock`.
    for _ in 0..8 {
        let gen_name = read_current_gen_name(entry_root)?;
        let gen_dir = entry_root.join(&gen_name);
        let lock_file = match std::fs::File::open(gen_dir.join(TEMPLATE_GEN_LOCK_FILE)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if read_current_gen_name(entry_root).as_deref() == Some(gen_name.as_str()) {
                    return None;
                }
                continue;
            }
            Err(_) => return None,
        };
        if lock_file.lock_shared().is_err() {
            return None;
        }
        if template_is_intact(&gen_dir) {
            return Some(TemplateLease {
                payload: gen_dir.join("payload"),
                _lock: lock_file,
            });
        }
        // Release the shared lock before checking whether `current` moved on
        // or falling back to an exclusive rebuild.
        drop(lock_file);
        if read_current_gen_name(entry_root).as_deref() == Some(gen_name.as_str()) {
            return None;
        }
    }
    None
}

/// Remove superseded generations (when no reader holds a shared lease on them)
/// and orphaned staging entries. Caller must hold the exclusive build lock for
/// `entry_root`.
fn gc_stale_generations(entry_root: &std::path::Path, active_gen_name: &str) {
    let Ok(entries) = std::fs::read_dir(entry_root) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let path = entry.path();
        if name.starts_with(TEMPLATE_TMP_PREFIX) {
            #[cfg(unix)]
            make_tree_writable(&path);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if !name.starts_with(TEMPLATE_GEN_PREFIX) || name == active_gen_name {
            continue;
        }
        let Ok(lock_file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.join(TEMPLATE_GEN_LOCK_FILE))
        else {
            continue;
        };
        if lock_file.try_lock().is_err() {
            // An active reader still holds a shared lease on this generation.
            continue;
        }
        #[cfg(unix)]
        make_tree_writable(&path);
        // Unlink the manifest first so any concurrent probe rejects this
        // generation immediately even if cleanup is interrupted.
        let _ = std::fs::remove_file(path.join("manifest.txt"));
        let _ = std::fs::remove_dir_all(&path);
        drop(lock_file);
    }
}

/// Acquire a shared [`TemplateLease`] on a manifest-verified immutable template
/// under `root/<name>`, building a fresh generation under an exclusive build
/// lock if the current generation is absent or corrupted.
///
/// Rebuilds publish a brand-new generation directory and atomically swap
/// `<name>/current`, never deleting an older generation while any reader holds
/// a [`TemplateLease`] on it.
pub fn acquire_template_dir_in(
    root: &std::path::Path,
    name: &str,
    build: impl FnOnce(&std::path::Path),
) -> TemplateLease {
    let entry_root = root.join(name);
    if let Some(lease) = try_acquire_current_lease(&entry_root) {
        return lease;
    }
    std::fs::create_dir_all(&entry_root)
        .unwrap_or_else(|e| panic!("create template entry root {}: {e}", entry_root.display()));
    let lock_path = root.join(format!(".lock-{name}"));
    let build_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap_or_else(|e| panic!("open template lock file {}: {e}", lock_path.display()));
    build_lock
        .lock()
        .unwrap_or_else(|e| panic!("lock template build {}: {e}", lock_path.display()));
    if let Some(lease) = try_acquire_current_lease(&entry_root) {
        return lease;
    }

    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let gen_id = format!(
        "{}-{n}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    );
    let tmp = entry_root.join(format!("{TEMPLATE_TMP_PREFIX}{gen_id}"));
    let mut tmp_cleanup = StagingCleanupGuard::new(tmp.clone());
    let staging_payload = tmp.join("payload");
    std::fs::create_dir_all(&staging_payload).unwrap_or_else(|e| {
        panic!(
            "create template staging dir {}: {e}",
            staging_payload.display()
        )
    });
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
    let manifest_path = tmp.join("manifest.txt");
    std::fs::write(&manifest_path, manifest)
        .unwrap_or_else(|e| panic!("write template manifest {}: {e}", manifest_path.display()));

    // Acquire our shared lease on this generation before publishing it so no
    // subsequent rebuild can GC it out from under this caller.
    let gen_lock_path = tmp.join(TEMPLATE_GEN_LOCK_FILE);
    let gen_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&gen_lock_path)
        .unwrap_or_else(|e| {
            panic!(
                "create template generation lock {}: {e}",
                gen_lock_path.display()
            )
        });
    gen_lock
        .lock_shared()
        .unwrap_or_else(|e| panic!("lock template generation {}: {e}", gen_lock_path.display()));

    let gen_name = format!("{TEMPLATE_GEN_PREFIX}{gen_id}");
    let gen_dir = entry_root.join(&gen_name);
    std::fs::rename(&tmp, &gen_dir).unwrap_or_else(|e| {
        panic!(
            "publish template generation {} -> {}: {e}",
            tmp.display(),
            gen_dir.display()
        )
    });
    tmp_cleanup.disarm();

    let tmp_ptr = entry_root.join(format!("{TEMPLATE_TMP_PREFIX}ptr-{gen_id}"));
    let mut ptr_cleanup = StagingCleanupGuard::new(tmp_ptr.clone());
    std::fs::write(&tmp_ptr, format!("{gen_name}\n"))
        .unwrap_or_else(|e| panic!("write template pointer {}: {e}", tmp_ptr.display()));
    let current_path = entry_root.join(TEMPLATE_CURRENT_FILE);
    std::fs::rename(&tmp_ptr, &current_path).unwrap_or_else(|e| {
        panic!(
            "publish template pointer {} -> {}: {e}",
            tmp_ptr.display(),
            current_path.display()
        )
    });
    ptr_cleanup.disarm();

    gc_stale_generations(&entry_root, &gen_name);
    drop(build_lock);

    TemplateLease {
        payload: gen_dir.join("payload"),
        _lock: gen_lock,
    }
}

/// Acquire a shared [`TemplateLease`] on an immutable, manifest-verified
/// on-disk template directory, building it once atomically across parallel
/// test processes. Keep the returned lease alive while copying or reading from
/// the template.
pub fn acquire_template_dir(name: &str, build: impl FnOnce(&std::path::Path)) -> TemplateLease {
    let root = templates_root();
    acquire_template_dir_in(&root, name, build)
}

/// Build or reuse a manifest-verified immutable template under `root/<name>`,
/// returning its payload directory path. Prefer [`acquire_template_dir_in`]
/// when copying from the template under concurrent rebuilds.
pub fn ensure_template_dir_in(
    root: &std::path::Path,
    name: &str,
    build: impl FnOnce(&std::path::Path),
) -> PathBuf {
    acquire_template_dir_in(root, name, build).into_path()
}

/// Return an immutable, manifest-verified on-disk template directory, building
/// it once atomically across parallel test processes. Prefer
/// [`acquire_template_dir`] when copying from the template.
pub fn ensure_template_dir(name: &str, build: impl FnOnce(&std::path::Path)) -> PathBuf {
    acquire_template_dir(name, build).into_path()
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
    static TEMPLATE: std::sync::OnceLock<TemplateLease> = std::sync::OnceLock::new();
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
            acquire_template_dir(&name, |staging| {
                let db = staging.join("brot.db");
                drop(
                    bitrot_sanitation::sqlite::SqliteStore::open(&db)
                        .expect("build empty migrated db template"),
                );
            })
        })
        .join("brot.db")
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
pub const SESSION_ENV: [&str; 21] = [
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "BORG1_SESSION_ID",
    "PI_SESSION_ID",
    "DSH_SESSION_ID",
    "AGENT_SESSION_ID",
    "CURSOR_CONVERSATION_ID",
    "COPILOT_AGENT_SESSION_ID",
    "GROK_SESSION_ID",
    "KIMI_CODE_SESSION_ID",
    "QWEN_CODE_SESSION_ID",
    "HERMES_SESSION_ID",
    "KIRO_SESSION_ID",
    "AMP_CURRENT_THREAD_ID",
    "FACTORY_SESSION_ID",
    "PROGRAM_LINEAGE_APP",
    "PROGRAM_LINEAGE_ID",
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
