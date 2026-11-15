//! Two `brot` processes at once, through the real binary: the
//! two-process lines of P05-TS15 (one `BROT_DB` under two
//! `XDG_DATA_HOME`s; the database reached through a symlink; a hook
//! process takes neither lock), the concurrent parent and child of
//! P05-TS12, the concurrent restore and purge of P05-TS05, and two first
//! captures into one quarantine area at once.
//!
//! A process is held at a checkpoint with `:wait` (it goes on when the
//! test creates the resume file) and every wait is bounded; every process
//! is killed and reaped by a drop guard.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
#[path = "support/p05.rs"]
mod p05;
mod support;

mod slow {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::p05::{self, Lab, Running};

    const BOUND: Duration = Duration::from_secs(30);

    /// `brot <args>` held at `point` until `resume` exists.
    fn held(
        lab: &Lab,
        args: &[&str],
        point: &str,
        resume: &Path,
        envs: &[(&str, &str)],
    ) -> Running {
        let at = format!("{point}:wait");
        let mut all: Vec<(&str, &str)> = vec![
            ("BROT_TEST_CHECKPOINT", &at),
            ("BROT_TEST_CHECKPOINT_RESUME", resume.to_str().unwrap()),
        ];
        all.extend(envs);
        lab.spawn(args, &all)
    }

    /// `brot <args>` with `envs` must exit 0.
    fn ok_env(lab: &Lab, args: &[&str], envs: &[(&str, &str)]) {
        let o = lab.run_env(args, envs);
        assert_eq!(o.code, Some(0), "brot {args:?}\n{}", o.text());
    }

    fn central(lab: &Lab) -> PathBuf {
        lab.sb.db.parent().unwrap().join("quarantine")
    }

    /// P05-TS15: two processes with the same `BROT_DB` and different
    /// `XDG_DATA_HOME` take the same lock file `<db-dir>/locks/obj_<id>.lock`
    /// (the second is refused with `BROT508` while the first holds it) and
    /// use the same central quarantine area.
    #[test]
    #[ignore = "slow: two processes"]
    fn ts15_one_database_under_two_data_homes_shares_locks_and_area() {
        let lab = Lab::new("tp-xdg");
        let f = lab.file("f", "f");
        let id = lab.register_path(&f, "file");
        let x1 = lab.sb.dir.join("xdg-one");
        let x2 = lab.sb.dir.join("xdg-two");
        let resume = lab.sb.dir.join("resume");
        let first = held(
            &lab,
            &["object", "clean", &id],
            "after-claim",
            &resume,
            &[("XDG_DATA_HOME", x1.to_str().unwrap())],
        );
        p05::wait_until(BOUND, "the first process claims", || {
            lab.lock_path(&id).exists() && lab.lock_held(&id)
        });
        let o = lab.run_env(
            &["object", "restore", &id],
            &[("XDG_DATA_HOME", x2.to_str().unwrap())],
        );
        o.assert_code(5, "BROT508");
        assert!(o.stderr.contains("locked"), "{}", o.text());
        std::fs::write(&resume, b"").unwrap();
        let done = first.wait(BOUND);
        assert_eq!(done.code, Some(0), "{}", done.text());
        let item = lab.q(&id, "quarantine_path").unwrap();
        assert!(
            Path::new(&item).starts_with(central(&lab)),
            "{item} is in <db-dir>/quarantine"
        );
        // The second data home restores it from the same area.
        ok_env(
            &lab,
            &["object", "restore", &id],
            &[("XDG_DATA_HOME", x2.to_str().unwrap())],
        );
        assert_eq!(std::fs::read(&f).unwrap(), b"f");
        for x in [&x1, &x2] {
            assert!(
                !x.join("brot/locks").exists() && !x.join("brot/quarantine").exists(),
                "nothing under {}",
                x.display()
            );
        }
    }

    /// P05-TS15: the database opened through a symlink and by its real
    /// path uses one lock directory and one central quarantine area.
    #[test]
    #[ignore = "slow: two processes"]
    fn ts15_a_database_through_a_symlink_is_one_registry() {
        let lab = Lab::new("tp-link");
        let f = lab.file("f", "f");
        let id = lab.register_path(&f, "file");
        let links = lab.sb.dir.join("links");
        std::fs::create_dir_all(&links).unwrap();
        let link = links.join("other-name.db");
        std::os::unix::fs::symlink(&lab.sb.db, &link).unwrap();
        let link_s = link.to_str().unwrap().to_owned();
        let resume = lab.sb.dir.join("resume");
        let first = held(
            &lab,
            &["object", "clean", &id],
            "after-claim",
            &resume,
            &[("BROT_DB", &link_s)],
        );
        p05::wait_until(BOUND, "the clean through the link claims", || {
            lab.lock_path(&id).exists() && lab.lock_held(&id)
        });
        // By the real path: the same lock.
        lab.run(&["object", "restore", &id])
            .assert_code(5, "BROT508");
        std::fs::write(&resume, b"").unwrap();
        let done = first.wait(BOUND);
        assert_eq!(done.code, Some(0), "{}", done.text());
        let item = lab.q(&id, "quarantine_path").unwrap();
        assert!(Path::new(&item).starts_with(central(&lab)), "{item}");
        assert!(!links.join("locks").exists() && !links.join("quarantine").exists());
        ok_env(&lab, &["object", "restore", &id], &[("BROT_DB", &link_s)]);
        assert_eq!(std::fs::read(&f).unwrap(), b"f");
    }

    /// P05-TS15: a `brot hook` process takes neither `areas.lock` nor an
    /// object lock: with both held exclusively by another process (this
    /// test), a hook registration still records its object at once, and
    /// creates no lock file.
    #[test]
    #[ignore = "slow: two processes"]
    fn ts15_a_hook_takes_neither_lock() {
        let lab = Lab::new("tp-hook");
        let out = OutsideRepo::new("hook");
        let f = out.0.join("f");
        std::fs::write(&f, b"f").unwrap();
        let id = lab.register_path(&f, "file");
        lab.ok(&["object", "clean", &id]);
        lab.ok(&["object", "restore", &id]);
        let locks = lab.sb.db.parent().unwrap().join("locks");
        let hold = |p: PathBuf| {
            let h = std::fs::File::options().write(true).open(p).unwrap();
            h.try_lock().unwrap();
            h
        };
        let _areas = hold(locks.join("areas.lock"));
        let _obj = hold(lab.lock_path(&id));
        let before = p05::tree(&locks, &lab.sb.db);
        let mut names: Vec<_> = std::fs::read_dir(&locks)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        for file in [f.clone(), out.0.join("g")] {
            std::fs::write(&file, b"w").unwrap();
            let payload = serde_json::json!({
                "session_id": "s-hook",
                "cwd": out.0,
                "tool_name": "Write",
                "tool_input": {"file_path": file},
                "tool_response": {"type": "create"},
            });
            let o = lab
                .sb
                .cmd(&["hook", "claude-code", "post-tool-use"])
                .timeout(Duration::from_secs(10))
                .write_stdin(payload.to_string())
                .output()
                .unwrap();
            assert_eq!(o.status.code(), Some(0), "{o:?}");
        }
        assert_eq!(
            lab.count("SELECT count(*) FROM hook_events WHERE outcome = 'ok'"),
            2,
            "{}",
            std::fs::read_to_string(lab.sb.dir.join("state/brot/hook.log")).unwrap_or_default()
        );
        assert_eq!(lab.count("SELECT count(*) FROM objects"), 2);
        let mut after: Vec<_> = std::fs::read_dir(&locks)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        after.sort();
        assert_eq!(after, names, "the hook created no lock file");
        assert_eq!(p05::tree(&locks, &lab.sb.db), before);
    }

    /// P05-TS12: two concurrent cleans of a parent and its child let
    /// exactly one claim through; the other refuses with `BROT508`.
    ///
    /// Round 1, a true race: the parent's clean passes step 6e while the
    /// child is not yet registered and is held after taking its lock; the
    /// child is registered and its clean held the same way; both are let
    /// go at once. Whichever claims first, the parent cannot: its step-10a
    /// re-read finds an object registered under its roots since step 6e,
    /// or the child `cleaning` inside them. Round 2: the child is
    /// `cleaning` (held after its claim) when the parent's clean starts:
    /// step 6e refuses with `BROT508`.
    #[test]
    #[ignore = "slow: two processes"]
    fn ts12_concurrent_parent_and_child_cleans_let_one_claim_through() {
        for round in 0..3 {
            let lab = Lab::new("tp-nest");
            let parent = lab.dir("job");
            let pid = lab.register_path(&parent, "directory");
            let resume = lab.sb.dir.join("resume");
            let a = held(&lab, &["object", "clean", &pid], "after-lock", &resume, &[]);
            p05::wait_until(BOUND, "the parent holds its lock", || {
                lab.lock_path(&pid).exists() && lab.lock_held(&pid)
            });
            let child = lab.file("job/out.csv", "c");
            let cid = lab.register_path(&child, "file");
            let b = held(&lab, &["object", "clean", &cid], "after-lock", &resume, &[]);
            p05::wait_until(BOUND, "the child holds its lock", || {
                lab.lock_path(&cid).exists() && lab.lock_held(&cid)
            });
            std::fs::write(&resume, b"").unwrap();
            let (oa, ob) = (a.wait(BOUND), b.wait(BOUND));
            assert!(
                oa.code == Some(5) && oa.stderr.contains("BROT508"),
                "round {round}: the parent\n{}",
                oa.text()
            );
            assert_eq!(ob.code, Some(0), "round {round}: the child\n{}", ob.text());
            assert_eq!(lab.count("SELECT count(*) FROM clean_claims"), 0);
            assert_eq!(lab.status(&pid), "active");
            assert_eq!(lab.status(&cid), "quarantined");
            assert!(parent.join("a").is_file());
        }
        let lab = Lab::new("tp-nest2");
        let parent = lab.dir("job");
        let child = lab.file("job/out.csv", "c");
        let pid = lab.register_path(&parent, "directory");
        let cid = lab.register_path(&child, "file");
        let resume = lab.sb.dir.join("resume");
        let b = held(
            &lab,
            &["object", "clean", &cid],
            "after-claim",
            &resume,
            &[],
        );
        p05::wait_until(BOUND, "the child claims", || lab.status(&cid) == "cleaning");
        let before = lab.snapshot();
        lab.run(&["object", "clean", &pid])
            .assert_code(5, "BROT508");
        lab.snapshot()
            .assert_same(&before, "the parent's refused clean");
        std::fs::write(&resume, b"").unwrap();
        assert_eq!(b.wait(BOUND).code, Some(0));
        assert_eq!(lab.status(&cid), "quarantined");
    }

    /// P05-TS05: a restore and a purge of one object at once: while one
    /// holds the object's lock, the other refuses (`BROT508`) and changes
    /// nothing; the first then finishes. Both orders.
    #[test]
    #[ignore = "slow: two processes"]
    fn ts05_concurrent_restore_and_purge() {
        let lab = Lab::new("tp-rp");
        let a = lab.file("a", "a");
        let ida = lab.register_path(&a, "file");
        let b = lab.file("b", "b");
        let idb = lab.register_path(&b, "file");
        lab.ok(&["object", "clean", &ida, &idb]);

        let r1 = lab.sb.dir.join("r1");
        let restore = held(
            &lab,
            &["object", "restore", &ida],
            "after-restore-started",
            &r1,
            &[],
        );
        p05::wait_until(BOUND, "the restore marker", || {
            lab.q(&ida, "restore_started_at").is_some()
        });
        let before = lab.snapshot();
        lab.run(&["quarantine", "purge", "--yes", &ida])
            .assert_code(5, "BROT508");
        lab.snapshot()
            .assert_same(&before, "the purge while restoring");
        std::fs::write(&r1, b"").unwrap();
        assert_eq!(restore.wait(BOUND).code, Some(0));
        assert_eq!(lab.status(&ida), "active");
        assert_eq!(std::fs::read(&a).unwrap(), b"a");

        let r2 = lab.sb.dir.join("r2");
        let purge = held(
            &lab,
            &["quarantine", "purge", "--yes", &idb],
            "after-destroy-started",
            &r2,
            &[],
        );
        p05::wait_until(BOUND, "the purge marker", || {
            lab.q(&idb, "destroy_started_at").is_some()
        });
        let before = lab.snapshot();
        lab.run(&["object", "restore", &idb])
            .assert_code(5, "BROT508");
        lab.snapshot()
            .assert_same(&before, "the restore while purging");
        std::fs::write(&r2, b"").unwrap();
        assert_eq!(purge.wait(BOUND).code, Some(0));
        assert_eq!(lab.status(&idb), "cleaned");
        assert!(!b.exists());
    }

    /// Two first captures into one area at once (a fresh registry, no
    /// quarantine area yet), both let go at the same moment after step
    /// 10b: both succeed, and both rows record the one area ID that the
    /// one `area.json` holds.
    #[test]
    #[ignore = "slow: two processes"]
    fn two_first_captures_into_one_area_share_its_marker() {
        for round in 0..3 {
            let lab = Lab::new("tp-area");
            let a = lab.file("a", "a");
            let b = lab.file("b", "b");
            let ida = lab.register_path(&a, "file");
            let idb = lab.register_path(&b, "file");
            assert!(!central(&lab).exists() || p05::tree(&central(&lab), &lab.sb.db).is_empty());
            let resume = lab.sb.dir.join("resume");
            let pa = held(
                &lab,
                &["object", "clean", &ida],
                "after-reverify",
                &resume,
                &[],
            );
            let pb = held(
                &lab,
                &["object", "clean", &idb],
                "after-reverify",
                &resume,
                &[],
            );
            p05::wait_until(BOUND, "both passed step 10b", || {
                lab.count("SELECT count(*) FROM clean_claims") == 2
                    && lab.lock_held(&ida)
                    && lab.lock_held(&idb)
            });
            std::fs::write(&resume, b"").unwrap();
            let (oa, ob) = (pa.wait(BOUND), pb.wait(BOUND));
            assert_eq!(
                (oa.code, ob.code),
                (Some(0), Some(0)),
                "{}\n{}",
                oa.text(),
                ob.text()
            );
            assert_eq!(lab.status(&ida), "quarantined");
            assert_eq!(lab.status(&idb), "quarantined");
            let ids: Vec<String> = lab
                .db()
                .prepare("SELECT DISTINCT area_id FROM quarantine_items")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(ids.len(), 1, "round {round}: {ids:?}");
            let markers: Vec<PathBuf> = std::fs::read_dir(central(&lab))
                .unwrap()
                .map(|e| e.unwrap().path().join("area.json"))
                .collect();
            assert_eq!(markers.len(), 1, "{markers:?}");
            let marker = std::fs::read_to_string(&markers[0]).unwrap();
            assert!(marker.contains(&ids[0]), "{marker} names {}", ids[0]);
            lab.ok(&["object", "restore", &ida]);
            lab.ok(&["object", "restore", &idb]);
        }
    }

    /// A fresh directory outside every git work tree (the hook registers
    /// nothing inside one), removed when dropped; only this directory, by
    /// its unique name.
    struct OutsideRepo(PathBuf);

    impl OutsideRepo {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "brot-p05-i-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(&dir).unwrap())
        }
    }

    impl Drop for OutsideRepo {
        fn drop(&mut self) {
            if self
                .0
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("brot-p05-i-"))
            {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
