//! Helpers for the P05 integration tests (`tests/p05/`), which run the
//! real binary end to end. Every run goes through [`Sandbox`]'s
//! environment; a process a test leaves running is a [`Running`], which
//! kills and reaps it (and any pid it was told about) when dropped.
//!
//! Declared in `tests/p05/main.rs` as `mod p05_support;` and imported in
//! P05 test modules as `use crate::p05_support as p05;`.
#![allow(dead_code, reason = "each test crate uses a different subset")]
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::support::brot::Sandbox;

pub fn has_python() -> bool {
    if let Err(e) = std::process::Command::new("python3")
        .arg("--version")
        .output()
        && e.kind() == std::io::ErrorKind::NotFound
    {
        eprintln!("skipped: python3 is not available for the pseudo-terminal");
        return false;
    }
    true
}

/// The agent session every P05 test acts as (`--force-agent` and
/// `object validate` need an `agent` or `human` caller).
pub const AGENT: &str = "p05-integration";

/// What one run of the binary returned.
#[derive(Debug, Clone)]
pub struct Out {
    /// The exit code; `None` when a signal ended the process.
    pub code: Option<i32>,
    /// The signal that ended it, if any.
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    fn from(o: &std::process::Output) -> Self {
        Self {
            code: o.status.code(),
            signal: o.status.signal(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    /// Both streams, for failure messages.
    #[must_use]
    pub fn text(&self) -> String {
        format!(
            "exit {:?} signal {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.signal, self.stdout, self.stderr
        )
    }

    /// The process ended at a `BROT_TEST_CHECKPOINT=…:abort`: it kills
    /// itself with SIGKILL, as `kill -9` would.
    pub fn assert_aborted(&self) {
        assert_eq!(self.signal, Some(libc::SIGKILL), "{}", self.text());
    }

    /// Exit `code`, and `needle` in stdout or stderr.
    pub fn assert_code(&self, code: i32, needle: &str) {
        assert_eq!(self.code, Some(code), "{}", self.text());
        assert!(
            self.stdout.contains(needle) || self.stderr.contains(needle),
            "expected {needle:?} in the output\n{}",
            self.text()
        );
    }

    /// The JSON document on stdout.
    #[must_use]
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e})\n{}", self.text()))
    }
}

/// One sandbox, a work directory `w/` in it, and the agent caller.
pub struct Lab {
    pub sb: Sandbox,
    /// `<sandbox>/w`: where the test's own files live.
    pub w: PathBuf,
}

impl Lab {
    #[must_use]
    pub fn new(label: &str) -> Self {
        let sb = Sandbox::new(label);
        let w = sb.dir.join("w");
        std::fs::create_dir_all(&w).unwrap();
        Self { sb, w }
    }

    /// `brot <args>` as the agent, with `envs` added.
    #[must_use]
    pub fn cmd(&self, args: &[&str], envs: &[(&str, &str)]) -> assert_cmd::Command {
        let mut c = self.sb.cmd(args);
        c.env("CODEX_THREAD_ID", AGENT);
        for (k, v) in envs {
            c.env(k, v);
        }
        c
    }

    /// Run `brot <args>` as the agent.
    #[must_use]
    pub fn run(&self, args: &[&str]) -> Out {
        self.run_env(args, &[])
    }

    /// Run `brot <args>` as the agent with `envs`.
    #[must_use]
    pub fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Out {
        Out::from(&self.cmd(args, envs).output().unwrap())
    }

    /// Run `brot <args>` as the agent in the directory `cwd` (the project
    /// configuration is looked up from there, design §13).
    #[must_use]
    pub fn run_in(&self, cwd: &Path, args: &[&str]) -> Out {
        Out::from(&self.cmd(args, &[]).current_dir(cwd).output().unwrap())
    }

    /// Run `brot <args>` with no session at all (an `unattributed`
    /// caller; `doctor` then works on the whole machine).
    #[must_use]
    pub fn run_plain(&self, args: &[&str]) -> Out {
        Out::from(&self.sb.cmd(args).output().unwrap())
    }

    /// `brot <args>` must exit 0; its output.
    pub fn ok(&self, args: &[&str]) -> Out {
        let o = self.run(args);
        assert_eq!(o.code, Some(0), "brot {args:?}\n{}", o.text());
        o
    }

    /// Run `brot <args>` with `BROT_TEST_CHECKPOINT=<point>:abort`; it
    /// must end there, killed by its own SIGKILL.
    pub fn crash(&self, args: &[&str], point: &str) -> Out {
        let at = format!("{point}:abort");
        let o = self.run_env(args, &[("BROT_TEST_CHECKPOINT", &at)]);
        assert_eq!(
            o.signal,
            Some(libc::SIGKILL),
            "brot {args:?} did not stop at {point}\n{}",
            o.text()
        );
        o
    }

    /// A file `w/<rel>` holding `content` (parents created).
    pub fn file(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.w.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        p
    }

    /// A directory `w/<rel>` holding one file `a`.
    pub fn dir(&self, rel: &str) -> PathBuf {
        let p = self.w.join(rel);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("a"), b"a").unwrap();
        p
    }

    /// Register `locator` as `ty` (plus `extra` flags) and validate it;
    /// returns `obj_<n>`.
    pub fn register(&self, locator: &str, ty: &str, extra: &[&str]) -> String {
        let mut args = vec!["object", "register", locator, "--type", ty, "-o", "json"];
        args.extend(extra);
        let o = self.ok(&args);
        let v = o.json();
        let id = v["object"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("no id in {v}"))
            .to_owned();
        self.ok(&["object", "validate", &id]);
        id
    }

    /// Register a path as `ty` and validate it.
    pub fn register_path(&self, p: &Path, ty: &str) -> String {
        self.register(p.to_str().unwrap(), ty, &[])
    }

    /// A read-write connection to the database (for reads, and for the
    /// few seeds no command writes).
    #[must_use]
    pub fn db(&self) -> rusqlite::Connection {
        let c = rusqlite::Connection::open(&self.sb.db).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    /// `SELECT … ` returning one value.
    #[must_use]
    pub fn one<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl rusqlite::Params) -> T {
        self.db()
            .query_row(sql, p, |r| r.get(0))
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// `SELECT count(*) …`.
    #[must_use]
    pub fn count(&self, sql: &str) -> i64 {
        self.one(sql, [])
    }

    /// The stored status of `obj_<n>`.
    #[must_use]
    pub fn status(&self, id: &str) -> String {
        self.one("SELECT status FROM objects WHERE id = ?1", [num(id)])
    }

    /// The stored `needs_validation` of `obj_<n>`.
    #[must_use]
    pub fn needs_validation(&self, id: &str) -> bool {
        self.one::<i64>(
            "SELECT needs_validation FROM objects WHERE id = ?1",
            [num(id)],
        ) != 0
    }

    /// The stored status reason of `obj_<n>`.
    #[must_use]
    pub fn reason(&self, id: &str) -> String {
        self.one("SELECT status_reason FROM objects WHERE id = ?1", [num(id)])
    }

    /// The newest quarantine row of `obj_<n>`, as a map of its columns.
    #[must_use]
    pub fn qrow(&self, id: &str) -> Option<BTreeMap<String, Option<String>>> {
        let c = self.db();
        let mut st = c
            .prepare(
                "SELECT id, state, original_path, quarantine_path, capture_started_at, \
                 verified_at, destroy_started_at, restore_started_at, moved_at, closed_at \
                 FROM quarantine_items WHERE object_id = ?1 ORDER BY id DESC LIMIT 1",
            )
            .unwrap();
        let names: Vec<String> = st.column_names().map(str::to_owned).collect();
        st.query_row([num(id)], |r| {
            let mut m = BTreeMap::new();
            for (k, name) in names.iter().enumerate() {
                let v: rusqlite::types::Value = r.get(k)?;
                let s = match v {
                    rusqlite::types::Value::Null => None,
                    rusqlite::types::Value::Integer(i) => Some(i.to_string()),
                    rusqlite::types::Value::Text(t) => Some(t),
                    other => Some(format!("{other:?}")),
                };
                m.insert(name.clone(), s);
            }
            Ok(m)
        })
        .ok()
    }

    /// A column of the newest quarantine row (`None` for no row or NULL).
    #[must_use]
    pub fn q(&self, id: &str, col: &str) -> Option<String> {
        self.qrow(id).and_then(|m| m.get(col).cloned().flatten())
    }

    /// The number of claim rows of `obj_<n>`.
    #[must_use]
    pub fn claims(&self, id: &str) -> i64 {
        self.one(
            "SELECT count(*) FROM clean_claims WHERE object_id = ?1",
            [num(id)],
        )
    }

    /// The `detail` JSON of every `kind` action, oldest first.
    #[must_use]
    pub fn actions(&self, kind: &str) -> Vec<Value> {
        let c = self.db();
        let mut st = c
            .prepare("SELECT detail FROM action_log WHERE action = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
            .collect()
    }

    /// Set a stored status directly (a seed no command produces).
    pub fn set_status(&self, id: &str, status: &str) {
        self.db()
            .execute(
                "UPDATE objects SET status = ?1, status_reason = 'seeded by the test' \
                 WHERE id = ?2",
                rusqlite::params![status, num(id)],
            )
            .unwrap();
    }

    /// `<db-dir>/locks/obj_<n>.lock`.
    #[must_use]
    pub fn lock_path(&self, id: &str) -> PathBuf {
        self.sb
            .db
            .parent()
            .unwrap()
            .join("locks")
            .join(format!("{id}.lock"))
    }

    /// Whether some process holds the object's lock (a `try_lock` that is
    /// dropped at once). The lock file must exist.
    #[must_use]
    pub fn lock_held(&self, id: &str) -> bool {
        let Ok(f) = std::fs::File::options()
            .write(true)
            .open(self.lock_path(id))
        else {
            return false;
        };
        f.try_lock().is_err()
    }

    /// The whole state a refusal must leave alone: every table of the
    /// database (matching `brot db export`, minus `exported_at`, read
    /// in-process to avoid spawning `brot db export` twice per refusal) and
    /// every path under the sandbox with its kind and size, except the
    /// database files themselves and the lock files.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let tables = if self.sb.db.exists() {
            snapshot_tables(&self.db())
        } else {
            serde_json::json!({})
        };
        Snapshot {
            tables,
            tree: tree(&self.sb.dir, &self.sb.db),
        }
    }

    /// The environment of [`Sandbox::cmd_in`] on a plain
    /// `std::process::Command` (for a process the test keeps running).
    #[must_use]
    pub fn std_cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_brot"));
        c.args(args)
            .env("HOME", &self.sb.dir)
            .env("XDG_CONFIG_HOME", self.sb.dir.join("config"))
            .env("XDG_CONFIG_DIRS", self.sb.dir.join("config-dirs"))
            .env("XDG_DATA_HOME", self.sb.dir.join("xdg-data"))
            .env("XDG_STATE_HOME", self.sb.dir.join("state"))
            .env("XDG_CACHE_HOME", self.sb.dir.join("cache"))
            .env("BROT_DB", &self.sb.db)
            .env("CODEX_THREAD_ID", AGENT)
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT")
            .current_dir(crate::support::isolated_cwd())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in crate::support::SESSION_ENV
            .into_iter()
            .chain(crate::support::HARNESS_CONFIG_ENV)
        {
            if key != "XDG_DATA_HOME" && key != "CODEX_THREAD_ID" {
                c.env_remove(key);
            }
        }
        c
    }

    /// Start `brot <args>` with `envs` and keep it running.
    #[must_use]
    pub fn spawn(&self, args: &[&str], envs: &[(&str, &str)]) -> Running {
        let mut c = self.std_cmd(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        Running {
            child: Some(c.spawn().expect("start brot")),
            also: Vec::new(),
        }
    }
}

/// Read every table of the database in-process with the exact same JSON shape
/// as `brot db export`'s `tables` object (see `src/dbio.rs::snapshot`).
fn snapshot_tables(conn: &rusqlite::Connection) -> Value {
    use bitrot_sanitation_core::dbio::{PRUNE_IN_PROGRESS, TABLES};
    use rusqlite::types::ValueRef;

    let mut schema_stmt = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    let schema_tables: Vec<String> = schema_stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for extra in &schema_tables {
        assert!(
            TABLES.contains(&extra.as_str()),
            "table {extra} is not covered by snapshot_tables"
        );
    }

    let mut tables = serde_json::Map::new();
    for table in TABLES {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
            .unwrap();
        let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let mut rows = stmt.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            let mut row = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                let v = match r.get_ref(i).unwrap() {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(i) => Value::from(i),
                    ValueRef::Real(f) => {
                        serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
                    }
                    ValueRef::Text(t) => Value::String(std::str::from_utf8(t).unwrap().to_owned()),
                    ValueRef::Blob(_) => panic!("unexpected blob in {table}.{name}"),
                };
                row.insert(name.clone(), v);
            }
            if table == "meta" && row.get("key").and_then(Value::as_str) == Some(PRUNE_IN_PROGRESS)
            {
                continue;
            }
            out.push(Value::Object(row));
        }
        tables.insert((*table).to_owned(), Value::Array(out));
    }
    Value::Object(tables)
}

/// The number of `obj_<n>`.
#[must_use]
pub fn num(id: &str) -> i64 {
    id.trim_start_matches("obj_").parse().unwrap()
}

/// The state [`Lab::snapshot`] records.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub tables: Value,
    pub tree: Vec<String>,
}

impl Snapshot {
    /// Panic with the differing tables and paths when `self != after`.
    pub fn assert_same(&self, after: &Self, what: &str) {
        if self == after {
            return;
        }
        let mut msg = format!("{what}: the state changed\n");
        if let (Some(a), Some(b)) = (self.tables.as_object(), after.tables.as_object()) {
            for (k, va) in a {
                let vb = b.get(k);
                if vb == Some(va) {
                    continue;
                }
                let rows = |v: Option<&Value>| -> Vec<Value> {
                    v.and_then(Value::as_array).cloned().unwrap_or_default()
                };
                let (ra, rb) = (rows(Some(va)), rows(vb));
                for r in &ra {
                    if !rb.contains(r) {
                        msg.push_str(&format!("table {k}, before only: {r}\n"));
                    }
                }
                for r in &rb {
                    if !ra.contains(r) {
                        msg.push_str(&format!("table {k}, after only:  {r}\n"));
                    }
                }
            }
        }
        for p in &self.tree {
            if !after.tree.contains(p) {
                msg.push_str(&format!("path gone: {p}\n"));
            }
        }
        for p in &after.tree {
            if !self.tree.contains(p) {
                msg.push_str(&format!("path new: {p}\n"));
            }
        }
        panic!("{msg}");
    }
}

/// Every path under `dir` with its kind and size, sorted; the database
/// files and the lock directory are left out.
#[must_use]
pub fn tree(dir: &Path, db: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, skip: &[PathBuf], out: &mut Vec<String>) {
        let Ok(it) = std::fs::read_dir(dir) else {
            return;
        };
        for e in it.flatten() {
            let p = e.path();
            // macOS writes these on a freshly attached volume, on its own
            // schedule.
            let os_owned = [".fseventsd", ".Spotlight-V100", ".Trashes"];
            if skip.iter().any(|s| s == &p)
                || os_owned
                    .iter()
                    .any(|n| e.file_name() == std::ffi::OsStr::new(n))
            {
                continue;
            }
            let Ok(m) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            let kind = if m.is_symlink() {
                "l"
            } else if m.is_dir() {
                "d"
            } else {
                "f"
            };
            let size = if m.is_dir() { 0 } else { m.len() };
            out.push(format!(
                "{kind} {} {size}",
                p.strip_prefix(base).unwrap().display()
            ));
            if m.is_dir() {
                walk(base, &p, skip, out);
            }
        }
    }
    let name = db.file_name().unwrap().to_string_lossy().into_owned();
    let parent = db.parent().unwrap();
    let skip = vec![
        db.to_path_buf(),
        parent.join(format!("{name}-wal")),
        parent.join(format!("{name}-shm")),
        parent.join(format!("{name}-journal")),
        parent.join("locks"),
        parent.join("migrate.lock"),
    ];
    let mut out = Vec::new();
    walk(dir, dir, &skip, &mut out);
    out.sort();
    out
}

/// A process the test keeps running. Dropping it sends SIGKILL to it and
/// to every pid in `also`, and reaps it, so a failing test leaves no
/// process behind.
pub struct Running {
    child: Option<Child>,
    /// Further pids to kill on drop (a git child in its own group).
    pub also: Vec<i32>,
}

impl Running {
    /// The process ID.
    #[must_use]
    pub fn pid(&self) -> i32 {
        i32::try_from(self.child.as_ref().unwrap().id()).unwrap()
    }

    /// Send `sig` to the process.
    pub fn signal(&self, sig: rustix::process::Signal) {
        let pid = rustix::process::Pid::from_raw(self.pid()).unwrap();
        rustix::process::kill_process(pid, sig).unwrap();
    }

    /// SIGKILL, then reap; returns what it printed.
    pub fn kill(mut self) -> Out {
        let mut child = self.child.take().unwrap();
        let _ = child.kill();
        Out::from(&child.wait_with_output().unwrap())
    }

    /// Wait (at most `bound`) for the process to exit on its own.
    pub fn wait(mut self, bound: Duration) -> Out {
        let mut child = self.child.take().unwrap();
        let start = Instant::now();
        loop {
            if child.try_wait().unwrap().is_some() {
                return Out::from(&child.wait_with_output().unwrap());
            }
            if start.elapsed() > bound {
                let _ = child.kill();
                let o = Out::from(&child.wait_with_output().unwrap());
                panic!("brot did not exit within {bound:?}\n{}", o.text());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether the process has exited (it is then reaped on drop).
    pub fn exited(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| c.try_wait().unwrap().is_some())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        for pid in &self.also {
            if let Some(p) = rustix::process::Pid::from_raw(*pid) {
                let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
            }
        }
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Wait at most `bound` for `cond`; panic with `what` at the bound.
pub fn wait_until(bound: Duration, what: &str, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < bound, "timed out after {bound:?}: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `tests/fixtures/bin`: the stub `git` and `gh`.
#[must_use]
pub fn stub_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bin")
}

/// A directory containing ONLY the stub `gh` (no `git` wrapper), so tests
/// that stub `gh` without asserting on `STUB_GIT_LOG` run real `git` directly.
/// Keyed by a content fingerprint of `tests/fixtures/bin/gh` so edits to the
/// fixture immediately invalidate any cached copy.
#[must_use]
pub fn gh_stub_bin() -> PathBuf {
    static LEASE: std::sync::OnceLock<crate::support::TemplateLease> = std::sync::OnceLock::new();
    LEASE
        .get_or_init(|| {
            let src = stub_bin().join("gh");
            let bytes = std::fs::read(&src).expect("read stub gh for fingerprint");
            let hash = crate::support::fnv1a_64(&bytes);
            let key = format!("gh-stub-bin-{hash:016x}");
            crate::support::acquire_template_dir(&key, |staging| {
                let dst = staging.join("gh");
                std::fs::write(&dst, &bytes).expect("write stub gh");
                #[cfg(unix)]
                {
                    let perms = std::fs::metadata(&src).expect("stat stub gh").permissions();
                    std::fs::set_permissions(&dst, perms).expect("chmod stub gh");
                }
            })
        })
        .path()
        .to_path_buf()
}

/// The real `git` on `PATH` (for `STUB_GIT_REAL`), resolved once per process.
#[must_use]
pub fn real_git() -> String {
    static REAL_GIT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    REAL_GIT
        .get_or_init(|| {
            let out = Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .unwrap();
            let real = String::from_utf8(out.stdout).unwrap().trim().to_owned();
            assert!(!real.is_empty(), "no git on PATH");
            real
        })
        .clone()
}

/// `PATH` with `dir` first.
#[must_use]
pub fn path_with(dir: &Path) -> std::ffi::OsString {
    let mut path = std::ffi::OsString::from(dir);
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    path
}

/// One call a stub logged: its arguments and environment.
#[derive(Debug, Clone)]
pub struct StubCall {
    pub args: Vec<String>,
    pub env: Vec<String>,
}

impl StubCall {
    /// The arguments after the leading `-c k=v`, `-C dir` and
    /// `--git-dir=…` options.
    #[must_use]
    pub fn command(&self) -> Vec<&str> {
        let mut a: &[String] = &self.args;
        loop {
            match a.first().map(String::as_str) {
                Some("-c" | "-C") => a = &a[2.min(a.len())..],
                Some(s) if s.starts_with("--git-dir=") => a = &a[1..],
                _ => break,
            }
        }
        a.iter().map(String::as_str).collect()
    }

    /// The value of the variable `key` in the call's environment.
    #[must_use]
    pub fn var(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .find_map(|kv| kv.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
    }
}

/// The calls in a `STUB_GIT_LOG` or `STUB_GH_LOG` file (none when absent).
#[must_use]
pub fn stub_calls(log: &Path) -> Vec<StubCall> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut calls = Vec::new();
    let mut cur: Option<StubCall> = None;
    for line in text.lines() {
        if line == "call" {
            cur = Some(StubCall {
                args: Vec::new(),
                env: Vec::new(),
            });
        } else if line == "end" {
            calls.extend(cur.take());
        } else if let Some(c) = cur.as_mut() {
            if let Some(a) = line.strip_prefix("arg ") {
                c.args.push(a.to_owned());
            } else if let Some(e) = line.strip_prefix("env ") {
                c.env.push(e.to_owned());
            }
        }
    }
    calls
}

/// A file of pids (one per line, written by a wrapper script); dropping
/// it sends SIGKILL to each, so a child that outlives brot (a git child
/// runs in its own process group) never outlives the test.
pub struct Pids(pub PathBuf);

impl Pids {
    /// The pids written so far.
    #[must_use]
    pub fn read(&self) -> Vec<i32> {
        std::fs::read_to_string(&self.0)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }

    /// Whether any of them is still running.
    #[must_use]
    pub fn any_alive(&self) -> bool {
        self.read().into_iter().any(|p| {
            rustix::process::Pid::from_raw(p)
                .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
        })
    }
}

impl Drop for Pids {
    fn drop(&mut self) {
        for p in self.read() {
            if let Some(pid) = rustix::process::Pid::from_raw(p) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
    }
}
