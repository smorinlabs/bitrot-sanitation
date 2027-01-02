//! P04-TS05: the hook latency benchmark (design §10.1 budgets, §18 V1),
//! `slow` class (`just test-slow`).
//!
//! Each case runs the built `brot` binary 200 times as a harness would (a
//! fresh process, the payload on stdin) against a temporary database, and
//! reports p50, p95 and max. Budgets: `post-tool-use` p95 < 100 ms
//! (FR-HOOK-7), `session-end` and `session-start` < 1 s (FR-HOOK-6), every
//! run. The file-write case registers a new file in a directory that holds
//! 10,000 entries: canonicalizing an existing final path component reads
//! its parent directory (since v0.2.1). The worktree case runs the one
//! combined `git rev-parse` V1 names.
//!
//! The numbers are printed (`--no-capture`) and written to
//! `$CARGO_TARGET_TMPDIR/hook-bench.txt`.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

mod slow {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use rusqlite::Connection;

    use super::support;

    const RUNS: usize = 200;
    const ENTRIES: usize = 10_000;

    struct Bench {
        bin: PathBuf,
        dir: PathBuf,
        db: PathBuf,
    }

    impl Bench {
        fn cmd(&self, args: &[&str]) -> Command {
            let mut c = Command::new(&self.bin);
            c.args(args)
                .current_dir(support::isolated_cwd())
                .env("BROT_DB", &self.db)
                .env("HOME", self.dir.join("home"))
                .env("XDG_STATE_HOME", self.dir.join("state"))
                .env("XDG_DATA_HOME", self.dir.join("data"))
                .envs(support::config_env())
                .env_remove("BROT_CONFIG")
                .env_remove("BROT_OUTPUT")
                .env_remove("BROT_LOG_LEVEL")
                .env_remove("OPENCODE_DB")
                .env_remove("BROT_HOOK_TEST_PANIC")
                .env_remove("MUSE_PLUGIN_ROOT")
                .env_remove("CLAUDE_PLUGIN_ROOT")
                .env_remove("PLUGIN_ROOT");
            for key in support::SESSION_ENV {
                c.env_remove(key);
            }
            c
        }

        /// One hook run; its wall time, from spawn to exit.
        fn hook(&self, event: &str, payload: &str) -> Duration {
            self.hook_with_config(event, payload, None)
        }

        /// One hook run with an optional `BROT_CONFIG` override.
        fn hook_with_config(&self, event: &str, payload: &str, config: Option<&Path>) -> Duration {
            let t = Instant::now();
            let mut cmd = self.cmd(&["hook", "claude-code", event]);
            if let Some(cfg) = config {
                cmd.env("BROT_CONFIG", cfg);
            }
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            let status = child.wait().unwrap();
            let took = t.elapsed();
            assert!(status.success());
            took
        }
    }

    /// A directory outside any git work tree and outside the FR-OBJ-9a
    /// exclusions (`/tmp/claude-*`), so a file write there registers.
    fn outside_dir(label: &str) -> PathBuf {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let excluded = base.starts_with("/private/tmp/claude-") || base.starts_with("/tmp/claude-");
        let base = if excluded {
            PathBuf::from("/private/tmp")
        } else {
            base
        };
        let dir = base.join(format!(
            "brot-bench-{label}-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = dir.as_path();
        while let Some(parent) = p.parent() {
            assert!(
                !p.join(".git").exists(),
                "{} is in a work tree",
                dir.display()
            );
            p = parent;
        }
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=b", "-c", "user.email=b@example.invalid"])
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    #[derive(Debug)]
    struct Stats {
        p50: Duration,
        p95: Duration,
        max: Duration,
    }

    fn stats(mut v: Vec<Duration>) -> Stats {
        v.sort();
        let at = |q: f64| {
            let i = ((q * v.len() as f64).ceil() as usize).saturating_sub(1);
            v[i.min(v.len() - 1)]
        };
        Stats {
            p50: at(0.50),
            p95: at(0.95),
            max: *v.last().unwrap(),
        }
    }

    fn ms(d: Duration) -> String {
        format!("{:.1} ms", d.as_secs_f64() * 1000.0)
    }

    fn count(db: &Path, sql: &str) -> i64 {
        Connection::open(db)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn hook_latency_is_within_budget() {
        let bin = std::env::var_os("BROT_BENCH_BIN")
            .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brot")), PathBuf::from);
        let build = if bin.components().any(|c| c.as_os_str() == "release") {
            "release"
        } else {
            "debug"
        };
        let work = outside_dir("work");
        let b = Bench {
            bin,
            db: work.join("data/brot/brot.db"),
            dir: work.clone(),
        };
        std::fs::create_dir_all(work.join("home")).unwrap();
        assert!(b.cmd(&["db", "init"]).output().unwrap().status.success());

        // A directory of 10,000 entries outside any repository.
        let big = work.join("big");
        std::fs::create_dir(&big).unwrap();
        for i in 0..ENTRIES {
            std::fs::write(big.join(format!("e{i:05}")), b"").unwrap();
        }
        // A repository with a linked worktree.
        let repo = work.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&repo, &["worktree", "add", "-q", "-b", "x-fix", "wt/x-fix"]);

        b.hook(
            "session-start",
            &format!(
                r#"{{"session_id":"s-0","source":"startup","cwd":"{}"}}"#,
                work.display()
            ),
        );

        let mut report = vec![format!(
            "brot hook latency, {build} build, {RUNS} runs per case, {}",
            std::env::consts::OS
        )];
        let mut run = |name: &str, payload: &dyn Fn(usize) -> String, event: &str| -> Stats {
            let times: Vec<Duration> = (0..RUNS).map(|i| b.hook(event, &payload(i))).collect();
            let s = stats(times);
            report.push(format!(
                "{name:<44} p50 {:>9}  p95 {:>9}  max {:>9}",
                ms(s.p50),
                ms(s.p95),
                ms(s.max)
            ));
            s
        };

        let write = run(
            "post-tool-use Write (new file, 10,000-entry dir)",
            &|i| {
                let path = big.join(format!("new-{i:03}.txt"));
                std::fs::write(&path, b"x").unwrap();
                serde_json::json!({
                    "session_id": "s-0", "cwd": work, "tool_name": "Write",
                    "tool_input": {"file_path": path},
                    "tool_response": {"type": "create"},
                })
                .to_string()
            },
            "post-tool-use",
        );
        let worktree = run(
            "post-tool-use Bash git worktree add -b",
            &|_| {
                serde_json::json!({
                    "session_id": "s-0", "cwd": repo, "tool_name": "Bash",
                    "tool_input": {"command": "git worktree add wt/x-fix -b x-fix"},
                    "tool_response": {"stdout": ""},
                })
                .to_string()
            },
            "post-tool-use",
        );
        let plain = run(
            "post-tool-use Bash ls (no candidate)",
            &|_| {
                serde_json::json!({
                    "session_id": "s-0", "cwd": repo, "tool_name": "Bash",
                    "tool_input": {"command": "ls"}, "tool_response": {"stdout": ""},
                })
                .to_string()
            },
            "post-tool-use",
        );
        let start = run(
            "session-start",
            &|i| {
                format!(
                    r#"{{"session_id":"t-{i}","source":"startup","cwd":"{}"}}"#,
                    work.display()
                )
            },
            "session-start",
        );
        let end = run(
            "session-end",
            &|i| format!(r#"{{"session_id":"t-{i}","reason":"other"}}"#),
            "session-end",
        );

        // P54: the default, with the guard off.
        let pre_off = run(
            "pre-tool Bash ls (guard=off)",
            &|_| {
                serde_json::json!({
                    "session_id": "s-0",
                    "cwd": repo,
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Bash",
                    "tool_input": {"command": "ls -la"},
                })
                .to_string()
            },
            "pre-tool",
        );

        // P24-TS04: pre-tool raw-delete guard latency (benign fast path and
        // guarded destructive commands in `block` mode, p95 < 100 ms).
        let guard_cfg = work.join("guard-block.toml");
        std::fs::write(&guard_cfg, "[guard]\nmode = \"block\"\n").unwrap();
        let mut run_cfg = |name: &str, payload: &dyn Fn(usize) -> String, event: &str| -> Stats {
            let times: Vec<Duration> = (0..RUNS)
                .map(|i| b.hook_with_config(event, &payload(i), Some(&guard_cfg)))
                .collect();
            let s = stats(times);
            report.push(format!(
                "{name:<44} p50 {:>9}  p95 {:>9}  max {:>9}",
                ms(s.p50),
                ms(s.p95),
                ms(s.max)
            ));
            s
        };
        let pre_benign = run_cfg(
            "pre-tool Bash ls (benign, guard=block)",
            &|_| {
                serde_json::json!({
                    "session_id": "s-0",
                    "cwd": repo,
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Bash",
                    "tool_input": {"command": "ls -la"},
                })
                .to_string()
            },
            "pre-tool",
        );
        let tracked_wt = repo.join("wt/x-fix");
        let rm_cmd = format!("rm -rf {}", tracked_wt.display());
        // Verify once with captured stdout that the destructive command is
        // actually denied by the guard (so the benchmark is not measuring a no-op).
        {
            let mut verify = b.cmd(&["hook", "claude-code", "pre-tool"]);
            verify
                .env("BROT_CONFIG", &guard_cfg)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = verify.spawn().unwrap();
            let payload = serde_json::json!({
                "session_id": "s-0",
                "cwd": repo,
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": rm_cmd},
            })
            .to_string();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
                panic!(
                    "expected block JSON from pre-tool guard ({e}): {:?}",
                    String::from_utf8_lossy(&out.stdout)
                )
            });
            assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
        }
        let pre_rm = run_cfg(
            "pre-tool Bash rm -rf tracked (guard=block)",
            &|_| {
                serde_json::json!({
                    "session_id": "s-0",
                    "cwd": repo,
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Bash",
                    "tool_input": {"command": rm_cmd},
                })
                .to_string()
            },
            "pre-tool",
        );
        let pre_branch = run_cfg(
            "pre-tool Bash git branch -D (guard=block)",
            &|_| {
                serde_json::json!({
                    "session_id": "s-0",
                    "cwd": repo,
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Bash",
                    "tool_input": {"command": "git branch -D x-fix"},
                })
                .to_string()
            },
            "pre-tool",
        );
        let text = report.join("\n");
        eprintln!("{text}");
        std::fs::write(
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("hook-bench.txt"),
            format!("{text}\n"),
        )
        .unwrap();

        // The cases did what they claim.
        assert_eq!(
            count(&b.db, "SELECT count(*) FROM objects WHERE type = 'file'"),
            i64::try_from(RUNS).unwrap(),
            "every new file registered"
        );
        assert_eq!(
            count(
                &b.db,
                "SELECT count(*) FROM objects WHERE type IN ('worktree', 'branch')"
            ),
            2
        );
        assert_eq!(
            count(
                &b.db,
                "SELECT count(*) FROM hook_events WHERE outcome <> 'ok' \
                 AND NOT (event = 'pre-tool' AND outcome = 'ignored')"
            ),
            0
        );
        assert_eq!(
            count(
                &b.db,
                "SELECT count(*) FROM hook_events WHERE outcome = 'ignored' \
                 AND event = 'pre-tool' AND session_id IS NOT NULL"
            ),
            i64::try_from(RUNS).unwrap(),
            "every guard-off event names its session"
        );
        let _ = std::fs::remove_dir_all(&work);

        let budget = Duration::from_millis(100);
        for (name, s) in [
            ("write", &write),
            ("worktree", &worktree),
            ("plain", &plain),
            ("pre-tool off", &pre_off),
            ("pre-tool benign", &pre_benign),
            ("pre-tool rm", &pre_rm),
            ("pre-tool branch", &pre_branch),
        ] {
            assert!(s.p95 < budget, "tool hook {name}: {s:?}\n{text}");
        }
        for (name, s) in [("session-end", &end), ("session-start", &start)] {
            assert!(s.max < Duration::from_secs(1), "{name}: {s:?}\n{text}");
        }
    }
}
