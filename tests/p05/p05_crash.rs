//! P05-TS10 through the real binary: a clean, restore or purge is stopped
//! at a boundary of design §8.3 with `BROT_TEST_CHECKPOINT=<point>:abort`
//! (the process ends with `abort()`), or held there with `:pause` and
//! killed with SIGKILL; then `brot doctor --fix` (run with no session, so
//! its scope is the whole machine) must reach the row of the recovery
//! tables for that state, lose no data, and let a second clean work where
//! the design says so. `--assume-lost` is exercised on the states it
//! exists for. Every process a test starts is killed and reaped by a drop
//! guard.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

mod slow {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use serde_json::Value;

    use super::p05::{self, Lab, Out};
    use super::support;
    use super::support::repo::git;

    const BOUND: Duration = Duration::from_secs(30);

    /// `doctor --fix -o json` (no session); its recovery entries.
    fn fix(lab: &Lab) -> Vec<Value> {
        doctor(lab, true)
    }

    /// Report-only `doctor -o json`; its recovery entries.
    fn report(lab: &Lab) -> Vec<Value> {
        doctor(lab, false)
    }

    fn doctor(lab: &Lab, fix: bool) -> Vec<Value> {
        let args: &[&str] = if fix {
            &["doctor", "--fix", "-o", "json"]
        } else {
            &["doctor", "-o", "json"]
        };
        let o = lab.run_plain(args);
        assert_eq!(o.code, Some(0), "{}", o.text());
        o.json()["doctor"]["recovery"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// The recovery action `doctor` reported for the claim led by `id`.
    fn action(recs: &[Value], id: &str) -> String {
        recs.iter()
            .find(|r| r["leader"] == id)
            .and_then(|r| r["action"].as_str())
            .map_or_else(|| format!("no entry for {id} in {recs:?}"), str::to_owned)
    }

    /// `doctor --fix --assume-lost <id> --reason …` as the agent.
    fn assume_lost(lab: &Lab, id: &str) -> Out {
        lab.run(&[
            "doctor",
            "--fix",
            "--assume-lost",
            id,
            "--reason",
            "the test says so",
        ])
    }

    /// Every entry under the central area's `<machine_id>/` directory.
    fn area(lab: &Lab) -> Vec<String> {
        let q = lab.sb.db.parent().unwrap().join("quarantine");
        p05::tree(&q, &lab.sb.db)
    }

    /// A file `w/<name>` registered and its clean (with `extra` flags)
    /// stopped at `point`.
    fn crashed_file(lab: &Lab, name: &str, extra: &[&str], point: &str) -> (String, PathBuf) {
        let p = lab.file(name, name);
        let id = lab.register_path(&p, "file");
        let mut args = vec!["object", "clean", id.as_str()];
        args.extend(extra);
        lab.crash(&args, point);
        assert_eq!(lab.status(&id), "cleaning", "{name} at {point}");
        (id, p)
    }

    /// A directory `w/<name>` with `a`, `sub/b`, `sub/c`, registered and its
    /// clean stopped at `point`.
    fn crashed_dir(lab: &Lab, name: &str, extra: &[&str], point: &str) -> (String, PathBuf) {
        let d = lab.dir(name);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/b"), b"b").unwrap();
        std::fs::write(d.join("sub/c"), b"c").unwrap();
        let id = lab.register_path(&d, "directory");
        let mut args = vec!["object", "clean", id.as_str()];
        args.extend(extra);
        lab.crash(&args, point);
        assert_eq!(lab.status(&id), "cleaning", "{name} at {point}");
        (id, d)
    }

    /// The claim is gone and the object is `status`.
    fn ended(lab: &Lab, id: &str, status: &str) {
        assert_eq!(lab.status(id), status, "{id}");
        assert_eq!(lab.claims(id), 0, "{id}: no claim row is left");
    }

    // ---- captures (quarantine and hard) --------------------------------

    /// No `capture_started_at` (killed after the claim, and after the
    /// attempt directory and its record were written): the row is
    /// `abandoned` and the claim released, whatever is at either path; the
    /// emptied attempt directory is swept; a second clean works.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_no_capture_started_releases() {
        let lab = Lab::new("cr-nocapture");
        for point in ["after-claim", "area-opened", "after-attempt-dir"] {
            let (id, p) = crashed_file(&lab, point, &[], point);
            assert_eq!(lab.q(&id, "capture_started_at"), None, "{point}");
            let recs = fix(&lab);
            assert_eq!(action(&recs, &id), "released", "{point}");
            ended(&lab, &id, "active");
            assert_eq!(lab.q(&id, "state").as_deref(), Some("abandoned"), "{point}");
            assert_eq!(std::fs::read(&p).unwrap(), point.as_bytes(), "{point}");
            let mine = format!("/{}/", p05::num(&id));
            assert!(
                !area(&lab).iter().any(|e| {
                    // "<kind> <machine_id>/<obj-id>/…"
                    e.split_once('/')
                        .is_some_and(|(_, rest)| format!("/{rest}/").starts_with(&mine))
                }),
                "{point}: the attempt directory is swept: {:?}",
                area(&lab)
            );
            lab.ok(&["object", "clean", &id]);
            assert_eq!(
                lab.status(&id),
                "quarantined",
                "{point}: a second clean works"
            );
        }
    }

    /// `capture_started_at`, the rename not run: the item is not in the
    /// attempt directory, so nothing of it is in quarantine: `abandoned`,
    /// released.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_capture_started_not_renamed_releases() {
        let lab = Lab::new("cr-started");
        let (id, p) = crashed_file(&lab, "f", &[], "after-capture-started");
        assert!(lab.q(&id, "capture_started_at").is_some());
        assert!(p.exists());
        assert_eq!(action(&fix(&lab), &id), "released");
        ended(&lab, &id, "active");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("abandoned"));
        assert_eq!(std::fs::read(&p).unwrap(), b"f");
        lab.ok(&["object", "clean", &id]);
    }

    /// Killed after the capture rename, before `verified_at` (by `abort`,
    /// and by SIGKILL while paused there), for a file and a directory: a
    /// purge before the fix never touches the row; `doctor --fix` moves the
    /// item back and releases; a second clean works.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_after_the_capture_rename_the_item_is_moved_back() {
        let lab = Lab::new("cr-moveback");
        let (f, fp) = crashed_file(&lab, "f", &[], "after-capture-rename");
        let (d, dp) = crashed_dir(&lab, "d", &[], "after-capture-rename");
        // The same state, reached by SIGKILL while paused.
        let k = lab.dir("k");
        let kid = lab.register_path(&k, "directory");
        let paused = lab.spawn(
            &["object", "clean", &kid],
            &[("BROT_TEST_CHECKPOINT", "after-capture-rename:pause")],
        );
        p05::wait_until(BOUND, "the paused capture rename", || !k.exists());
        assert!(lab.lock_held(&kid));
        paused.kill();
        assert!(!lab.lock_held(&kid), "the OS frees the lock");
        for (id, p) in [(&f, &fp), (&d, &dp), (&kid, &k)] {
            assert!(!p.exists(), "{id} was captured");
            let item = PathBuf::from(lab.q(id, "quarantine_path").unwrap());
            assert!(item.exists(), "{id}");
            assert_eq!(lab.q(id, "verified_at"), None);
        }
        let o = lab.run(&["quarantine", "purge", "--yes", "--older-than", "0s"]);
        assert_eq!(o.code, Some(1), "pending rows are skipped: {}", o.text());
        for id in [&f, &d, &kid] {
            assert_eq!(lab.q(id, "state").as_deref(), Some("pending"), "{id}");
            assert!(PathBuf::from(lab.q(id, "quarantine_path").unwrap()).exists());
        }
        let recs = fix(&lab);
        for (id, p) in [(&f, &fp), (&d, &dp), (&kid, &k)] {
            assert_eq!(action(&recs, id), "moved-back-and-released", "{id}");
            ended(&lab, id, "active");
            assert_eq!(lab.q(id, "state").as_deref(), Some("abandoned"));
            assert!(p.exists(), "{id} is back");
        }
        assert_eq!(std::fs::read(&fp).unwrap(), b"f");
        assert_eq!(std::fs::read(dp.join("sub/c")).unwrap(), b"c");
        lab.ok(&["object", "clean", &d]);
        assert_eq!(lab.status(&d), "quarantined");
    }

    /// The same, with the file replaced after step 10b (held at
    /// `after-reverify`, replaced, then let go): the replacement is what
    /// the capture moved; its verification fails, it is moved back (never
    /// purged, never deleted) and the claim released with `BROT509`. A kill
    /// between that capture and its verification cannot be placed through
    /// the binary (one checkpoint per run); the recovery of such a row is
    /// the move back of the test above, which moves whatever the attempt
    /// directory holds.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_a_replacement_captured_after_step_10b_is_moved_back() {
        let lab = Lab::new("cr-replaced");
        let p = lab.file("f", "original");
        let id = lab.register_path(&p, "file");
        let resume = lab.sb.dir.join("resume");
        let run = lab.spawn(
            &["object", "clean", &id],
            &[
                ("BROT_TEST_CHECKPOINT", "after-reverify:wait"),
                ("BROT_TEST_CHECKPOINT_RESUME", resume.to_str().unwrap()),
            ],
        );
        p05::wait_until(BOUND, "step 10b", || {
            lab.status(&id) == "cleaning" && lab.lock_held(&id)
        });
        std::fs::remove_file(&p).unwrap();
        std::fs::write(&p, b"replacement").unwrap();
        std::fs::write(&resume, b"").unwrap();
        let o = run.wait(BOUND);
        assert_eq!(o.code, Some(5), "{}", o.text());
        assert!(o.stderr.contains("BROT509"), "{}", o.text());
        assert_eq!(std::fs::read(&p).unwrap(), b"replacement");
        ended(&lab, &id, "active");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("abandoned"));
        lab.ok(&["quarantine", "purge", "--yes", "--older-than", "0s"]);
        assert_eq!(std::fs::read(&p).unwrap(), b"replacement");
    }

    /// A move back that cannot run: the original path occupied, or its
    /// parent removed. `doctor --fix` changes nothing and reports both
    /// paths; the row stays `pending`. Ended by `object restore` once the
    /// path is usable, or by `--assume-lost`.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_a_move_back_that_cannot_run_is_reported_and_ended() {
        let lab = Lab::new("cr-blocked");
        // Occupied, then freed: object restore ends it.
        let (a, ap) = crashed_file(&lab, "a", &[], "after-capture-rename");
        std::fs::write(&ap, b"occupant").unwrap();
        let item = lab.q(&a, "quarantine_path").unwrap();
        let before = lab.snapshot();
        let recs = fix(&lab);
        assert_eq!(action(&recs, &a), "cannot-move-back");
        let notes = recs.iter().find(|r| r["leader"] == a.as_str()).unwrap()["notes"].to_string();
        assert!(
            notes.contains(&item) && notes.contains(ap.to_str().unwrap()),
            "both paths are reported: {notes}"
        );
        let after = lab.snapshot();
        let strip = |s: &p05::Snapshot| {
            let mut t = s.tables.clone();
            let log: Vec<Value> = t["action_log"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["action"] != "doctor")
                .cloned()
                .collect();
            t["action_log"] = Value::Array(log);
            t["sessions"] = Value::Null;
            t
        };
        assert_eq!(
            strip(&before),
            strip(&after),
            "nothing but the doctor action"
        );
        assert_eq!(lab.q(&a, "state").as_deref(), Some("pending"));
        assert_eq!(lab.status(&a), "cleaning");
        std::fs::remove_file(&ap).unwrap();
        lab.ok(&["object", "restore", &a]);
        assert_eq!(std::fs::read(&ap).unwrap(), b"a");
        ended(&lab, &a, "active");

        // Parent removed: a later --fix moves it back once the parent is
        // there again.
        let (b, bp) = crashed_file(&lab, "sub/b", &[], "after-capture-rename");
        std::fs::remove_dir(lab.w.join("sub")).unwrap();
        assert_eq!(action(&fix(&lab), &b), "cannot-move-back");
        assert_eq!(lab.status(&b), "cleaning");
        std::fs::create_dir(lab.w.join("sub")).unwrap();
        assert_eq!(action(&fix(&lab), &b), "moved-back-and-released");
        assert_eq!(std::fs::read(&bp).unwrap(), b"sub/b");

        // Occupied for good: --assume-lost ends it; the path is present, so
        // the object is active with needs_validation; the item stays where
        // it is, named in the output.
        let (c, cp) = crashed_file(&lab, "c", &[], "after-capture-rename");
        std::fs::write(&cp, b"occupant").unwrap();
        let item_c = PathBuf::from(lab.q(&c, "quarantine_path").unwrap());
        let o = assume_lost(&lab, &c);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert!(o.stdout.contains(item_c.to_str().unwrap()), "{}", o.text());
        ended(&lab, &c, "active");
        assert!(lab.needs_validation(&c));
        assert_eq!(lab.q(&c, "state").as_deref(), Some("abandoned"));
        assert!(item_c.exists(), "assume-lost moves nothing");
        assert_eq!(std::fs::read(&cp).unwrap(), b"occupant");
        let d = lab.actions("doctor-fix");
        assert!(
            d.iter().any(|v| v["assume_lost"] == true),
            "the action records assume_lost: {d:?}"
        );
    }

    /// `verified_at` without step 10d (at `after-verified` and at
    /// `before-finish`): the row `held`, the object `quarantined`; the
    /// item is restorable. For `hard` the deletion did not start: the item
    /// is kept.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_verified_without_the_finish_is_quarantined() {
        let lab = Lab::new("cr-verified");
        let (a, ap) = crashed_file(&lab, "a", &[], "after-verified");
        let (b, _) = crashed_dir(&lab, "b", &[], "before-finish");
        let (h, hp) = crashed_file(&lab, "h", &["--mode", "hard"], "after-verified");
        assert_eq!(lab.q(&h, "destroy_started_at"), None);
        let recs = fix(&lab);
        for id in [&a, &b, &h] {
            assert_eq!(action(&recs, id), "finished-as-quarantined", "{id}");
            ended(&lab, id, "quarantined");
            assert_eq!(lab.q(id, "state").as_deref(), Some("held"), "{id}");
            assert!(lab.q(id, "moved_at").is_some(), "{id}");
            assert!(PathBuf::from(lab.q(id, "quarantine_path").unwrap()).exists());
        }
        lab.run(&["object", "clean", &a]).assert_code(5, "BROT503");
        lab.ok(&["object", "restore", &a]);
        assert_eq!(std::fs::read(&ap).unwrap(), b"a");
        lab.ok(&["object", "restore", &h]);
        assert_eq!(std::fs::read(&hp).unwrap(), b"h");
    }

    /// `hard` killed after `destroy_started_at`, and in the middle of the
    /// deletion: the deletion is finished, the row `purged`, the object
    /// `cleaned`, also when another file was created at the original path
    /// meanwhile; that file is untouched and not revived into the object.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_hard_after_the_deletion_started_is_finished() {
        let lab = Lab::new("cr-hard");
        let (a, ap) = crashed_file(&lab, "a", &["--mode", "hard"], "after-destroy-started");
        let (b, bp) = crashed_dir(&lab, "b", &["--mode", "hard"], "mid-destroy");
        std::fs::write(&ap, b"a new file").unwrap();
        let items: Vec<PathBuf> = [&a, &b]
            .iter()
            .map(|id| PathBuf::from(lab.q(id, "quarantine_path").unwrap()))
            .collect();
        let recs = fix(&lab);
        for (id, item) in [&a, &b].iter().zip(&items) {
            assert_eq!(action(&recs, id), "deletion-finished", "{id}");
            ended(&lab, id, "cleaned");
            assert_eq!(lab.q(id, "state").as_deref(), Some("purged"), "{id}");
            assert!(!item.exists(), "{id}");
            assert!(
                !item.parent().unwrap().parent().unwrap().exists(),
                "{id}: the attempt directory is removed"
            );
        }
        assert_eq!(std::fs::read(&ap).unwrap(), b"a new file");
        assert!(!bp.exists());
        // A later doctor does not revive it.
        fix(&lab);
        assert_eq!(lab.status(&a), "cleaned");
    }

    /// A `hard` remainder whose deletion fails again (a directory in the
    /// item the owner cannot read): the claim ends `quarantined` with the
    /// row `held` and its `destroy_started_at` kept; `object restore`
    /// refuses it (`BROT509`); a plain `--fix` then reports it and changes
    /// nothing, so `--assume-lost` applies; once readable, a purge
    /// finishes it.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_a_hard_remainder_that_cannot_be_deleted() {
        let lab = Lab::new("cr-remainder");
        let (id, _) = crashed_dir(&lab, "d", &["--mode", "hard"], "after-destroy-started");
        let item = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        let sub = item.join("sub");
        let mode = |m: u32| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(0o300);
        let recs = fix(&lab);
        assert_eq!(
            action(&recs, &id),
            "deletion-failed-finished-as-quarantined",
            "{recs:?}"
        );
        ended(&lab, &id, "quarantined");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
        assert!(lab.q(&id, "destroy_started_at").is_some());
        lab.run(&["object", "restore", &id])
            .assert_code(5, "BROT509");
        assert_eq!(action(&fix(&lab), &id), "deletion-remainder");
        assert_eq!(lab.status(&id), "quarantined");
        mode(0o700);
        lab.ok(&["quarantine", "purge", "--yes"]);
        assert_eq!(lab.status(&id), "cleaned");
        assert!(!item.exists());

        // The same remainder ended by --assume-lost.
        let (id2, _) = crashed_dir(&lab, "e", &["--mode", "hard"], "after-destroy-started");
        let item2 = PathBuf::from(lab.q(&id2, "quarantine_path").unwrap());
        let sub2 = item2.join("sub");
        let mode2 = |m: u32| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sub2, std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode2(0o300);
        fix(&lab);
        assert_eq!(action(&fix(&lab), &id2), "deletion-remainder");
        let o = assume_lost(&lab, &id2);
        mode2(0o700);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert_eq!(lab.status(&id2), "gone");
        assert!(
            lab.reason(&id2).starts_with("assumed lost: "),
            "{}",
            lab.reason(&id2)
        );
        assert_eq!(lab.q(&id2, "state").as_deref(), Some("abandoned"));
        assert!(item2.exists(), "assume-lost deletes nothing");
    }

    // ---- restore and purge ---------------------------------------------

    /// Restore killed after its rename: the row `restored`, the object
    /// `active`; killed before it: the marker cleared, the row `held`.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_an_interrupted_restore() {
        let lab = Lab::new("cr-restore");
        let a = lab.file("a", "a");
        let ida = lab.register_path(&a, "file");
        let b = lab.file("b", "b");
        let idb = lab.register_path(&b, "file");
        lab.ok(&["object", "clean", &ida, &idb]);
        lab.crash(&["object", "restore", &ida], "after-restore-rename");
        lab.crash(&["object", "restore", &idb], "after-restore-started");
        assert!(a.exists() && !b.exists());
        let recs = fix(&lab);
        assert_eq!(action(&recs, &ida), "restore-completed");
        assert_eq!(action(&recs, &idb), "restore-marker-cleared");
        assert_eq!(lab.status(&ida), "active");
        assert_eq!(lab.q(&ida, "state").as_deref(), Some("restored"));
        assert_eq!(lab.status(&idb), "quarantined");
        assert_eq!(lab.q(&idb, "state").as_deref(), Some("held"));
        assert_eq!(lab.q(&idb, "restore_started_at"), None);
        lab.ok(&["object", "restore", &idb]);
        assert_eq!(std::fs::read(&b).unwrap(), b"b");
    }

    /// Purge killed mid-deletion, and after the record was removed but
    /// before its directory was: finished, row `purged`, object `cleaned`.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_an_interrupted_purge_is_finished() {
        let lab = Lab::new("cr-purge");
        let mut ids = Vec::new();
        for (name, point) in [("m", "mid-destroy"), ("r", "after-purge-record-removed")] {
            let d = lab.dir(name);
            std::fs::write(d.join("b"), b"b").unwrap();
            let id = lab.register_path(&d, "directory");
            lab.ok(&["object", "clean", &id]);
            lab.crash(&["quarantine", "purge", "--yes", &id], point);
            assert_eq!(lab.q(&id, "state").as_deref(), Some("held"), "{point}");
            assert!(lab.q(&id, "destroy_started_at").is_some(), "{point}");
            ids.push(id);
        }
        let recs = fix(&lab);
        for id in &ids {
            assert_eq!(action(&recs, id), "purge-finished", "{id}");
            assert_eq!(lab.status(id), "cleaned");
            assert_eq!(lab.q(id, "state").as_deref(), Some("purged"));
            let item = PathBuf::from(lab.q(id, "quarantine_path").unwrap());
            assert!(!item.parent().unwrap().parent().unwrap().exists(), "{id}");
        }
    }

    /// A crash after a restore committed, before its directory removals
    /// (`before-sweep`): the next `doctor --fix` removes the emptied
    /// directories.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_a_crash_before_the_sweep_is_swept_by_the_next_fix() {
        let lab = Lab::new("cr-sweep");
        let a = lab.file("a", "a");
        let id = lab.register_path(&a, "file");
        lab.ok(&["object", "clean", &id]);
        // <area>/<machine_id>/<obj-id>/<n>/item/<name>
        let item = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        let obj_dir = item.ancestors().nth(3).unwrap().to_path_buf();
        let machine_dir = item.ancestors().nth(4).unwrap().to_path_buf();
        lab.crash(&["object", "restore", &id], "before-sweep");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("restored"));
        assert!(
            obj_dir.is_dir(),
            "the crash left <obj-id>/: {:?}",
            area(&lab)
        );
        assert!(machine_dir.join("area.json").is_file());
        fix(&lab);
        assert!(!obj_dir.exists(), "swept: {:?}", area(&lab));
        assert!(
            !machine_dir.exists(),
            "a <machine_id>/ that holds only area.json is removed: {:?}",
            area(&lab)
        );
        assert!(
            lab.sb.db.parent().unwrap().join("quarantine").is_dir(),
            "the central area stays"
        );
    }

    /// A `held` row whose item is missing with no marker: reported
    /// prominently, unchanged, never made `active`; `--assume-lost` ends
    /// it (`gone`, the original path being absent).
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_a_held_item_missing_without_a_marker() {
        let lab = Lab::new("cr-missing");
        let a = lab.file("a", "a");
        let id = lab.register_path(&a, "file");
        lab.ok(&["object", "clean", &id]);
        let item = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        std::fs::remove_file(&item).unwrap();
        assert_eq!(action(&report(&lab), &id), "held-item-missing");
        assert_eq!(action(&fix(&lab), &id), "held-item-missing");
        assert_eq!(lab.status(&id), "quarantined");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
        // Callers: agent or human only (BROT402); --reason is required
        // (BROT201). Neither changes anything.
        let before = lab.snapshot();
        lab.run_plain(&["doctor", "--fix", "--assume-lost", &id, "--reason", "r"])
            .assert_code(4, "BROT402");
        lab.run(&["doctor", "--fix", "--assume-lost", &id])
            .assert_code(2, "BROT201");
        assert_eq!(
            lab.snapshot().tables["quarantine_items"],
            before.tables["quarantine_items"]
        );
        assert_eq!(lab.status(&id), "quarantined");
        let o = assume_lost(&lab, &id);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert_eq!(lab.status(&id), "gone");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("abandoned"));
    }

    /// Evidence unavailable (the area's `area.json` names another area,
    /// as when another disk is mounted at the same path): reported,
    /// unchanged; recovered once the right area is back. `--assume-lost`
    /// ends a row whose evidence never comes back.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_evidence_unavailable_is_reported_until_it_returns() {
        let lab = Lab::new("cr-evidence");
        let (id, p) = crashed_file(&lab, "a", &[], "after-capture-rename");
        let item = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        // <area>/<machine_id>/<obj>/<n>/item/<name>
        let marker = item.ancestors().nth(4).unwrap().join("area.json");
        let real = std::fs::read_to_string(&marker).unwrap();
        let v: Value = serde_json::from_str(&real).unwrap();
        let other = real.replace(
            v["area_id"].as_str().unwrap(),
            "00000000000000000000000000000000",
        );
        assert_ne!(other, real, "the marker holds the area ID: {real}");
        std::fs::write(&marker, &other).unwrap();
        assert_eq!(action(&fix(&lab), &id), "evidence-unavailable");
        assert_eq!(lab.status(&id), "cleaning");
        assert!(item.exists() && !p.exists());
        lab.run(&["object", "restore", &id])
            .assert_code(5, "BROT50");
        std::fs::write(&marker, &real).unwrap();
        assert_eq!(action(&fix(&lab), &id), "moved-back-and-released");
        assert_eq!(std::fs::read(&p).unwrap(), b"a");

        let (id2, _) = crashed_file(&lab, "b", &[], "after-capture-rename");
        std::fs::write(&marker, &other).unwrap();
        let o = assume_lost(&lab, &id2);
        std::fs::write(&marker, &real).unwrap();
        assert_eq!(o.code, Some(0), "{}", o.text());
        ended(&lab, &id2, "gone");
    }

    /// The missing-rows table: the claim row missing with the `pending`
    /// row present (the capture table applies; "release" ends `active`
    /// with `needs_validation`, reason `cleaning without a claim row`); the
    /// `pending` row missing with the claim present (reason `claim without
    /// its quarantine row`); both missing.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_missing_rows() {
        let lab = Lab::new("cr-rows");
        let (a, ap) = crashed_file(&lab, "a", &[], "after-capture-rename");
        let (b, _) = crashed_file(&lab, "b", &[], "after-claim");
        let (c, _) = crashed_file(&lab, "c", &[], "after-claim");
        let db = lab.db();
        db.execute(
            "DELETE FROM clean_claims WHERE object_id = ?1",
            [p05::num(&a)],
        )
        .unwrap();
        db.execute(
            "DELETE FROM quarantine_items WHERE object_id = ?1",
            [p05::num(&b)],
        )
        .unwrap();
        for t in ["clean_claims", "quarantine_items"] {
            db.execute(
                &format!("DELETE FROM {t} WHERE object_id = ?1"),
                [p05::num(&c)],
            )
            .unwrap();
        }
        drop(db);
        fix(&lab);
        for (id, reason) in [
            (&a, "cleaning without a claim row"),
            (&b, "claim without its quarantine row"),
            (&c, "cleaning without a claim row"),
        ] {
            ended(&lab, id, "active");
            assert!(lab.needs_validation(id), "{id}");
            assert!(lab.reason(id).contains(reason), "{id}: {}", lab.reason(id));
        }
        assert_eq!(std::fs::read(&ap).unwrap(), b"a", "moved back");
        assert_eq!(lab.q(&a, "state").as_deref(), Some("abandoned"));
        for id in [&a, &b, &c] {
            lab.ok(&["object", "validate", id]);
            lab.ok(&["object", "clean", id]);
        }

        // The `pending` row missing after the capture rename: nothing
        // records where the item went; the object ends `active` with
        // `needs_validation`, and the attempt directory that holds the item
        // is reported and kept, never deleted.
        let (e, ep) = crashed_file(&lab, "e", &[], "after-capture-rename");
        let item = PathBuf::from(lab.q(&e, "quarantine_path").unwrap());
        let attempt = item.parent().unwrap().parent().unwrap().to_path_buf();
        lab.db()
            .execute(
                "DELETE FROM quarantine_items WHERE object_id = ?1",
                [p05::num(&e)],
            )
            .unwrap();
        let recs = fix(&lab);
        let entry = recs
            .iter()
            .find(|r| r["leader"] == e.as_str())
            .unwrap_or_else(|| panic!("{recs:?}"));
        assert!(
            entry.to_string().contains(attempt.to_str().unwrap()),
            "the attempt directory is reported: {entry}"
        );
        ended(&lab, &e, "active");
        assert!(lab.needs_validation(&e));
        assert!(lab.reason(&e).contains("claim without its quarantine row"));
        assert!(item.is_file(), "the item is kept where it is");
        assert!(!ep.exists());
        fix(&lab);
        assert!(item.is_file(), "a later fix does not sweep it either");
    }

    /// On a second volume (a disk image on macOS, `/dev/shm` on Linux): a
    /// clean killed after its claim, before any quarantine area exists
    /// there, is released and leaves no area anywhere; a restore killed
    /// before its sweep leaves the beside-item area in the parent, which a
    /// clean of the parent then refuses (`BROT505`, the deny list), until
    /// the next `doctor --fix` removes the emptied area and the parent can
    /// be cleaned.
    #[test]
    #[ignore = "slow: a second volume, kills processes"]
    fn ts10_second_volume_no_area_and_the_parent_after_the_sweep() {
        use super::support::volumes::SecondVolume;
        let lab = Lab::new("cr-vol");
        let vol = SecondVolume::new(&lab.sb.dir).expect("a second volume (disk image or /dev/shm)");
        let parent = vol.root.join("job");
        std::fs::create_dir_all(&parent).unwrap();
        let f = parent.join("f");
        std::fs::write(&f, b"f").unwrap();
        let id = lab.register_path(&f, "file");
        lab.crash(&["object", "clean", &id], "after-claim");
        let areas = |dir: &Path| -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| {
                    let n = e.unwrap().file_name().to_string_lossy().into_owned();
                    n.starts_with(".brot-quarantine-").then_some(n)
                })
                .collect()
        };
        assert!(areas(&parent).is_empty() && areas(&vol.root).is_empty());
        assert_eq!(action(&fix(&lab), &id), "released");
        ended(&lab, &id, "active");
        assert!(areas(&parent).is_empty(), "no area was created");
        assert_eq!(std::fs::read(&f).unwrap(), b"f");

        lab.ok(&["object", "clean", &id]);
        let item = lab.q(&id, "quarantine_path").unwrap();
        assert!(
            item.contains("/.brot-quarantine-"),
            "beside the item: {item}"
        );
        lab.crash(&["object", "restore", &id], "before-sweep");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("restored"));
        assert_eq!(areas(&parent).len(), 1, "the crash left the area");
        // The child out of the way without a sweep: deleted by hand and
        // marked cleaned.
        std::fs::remove_file(&f).unwrap();
        lab.ok(&["object", "mark-cleaned", &id]);
        std::fs::write(parent.join("g"), b"g").unwrap();
        let pid = lab.register_path(&parent, "directory");
        let o = lab.run(&["object", "clean", &pid]);
        o.assert_code(5, "BROT505");
        assert!(o.stderr.contains(".brot-quarantine-"), "{}", o.text());
        fix(&lab);
        assert!(areas(&parent).is_empty(), "swept");
        lab.ok(&["object", "clean", &pid]);
        assert_eq!(lab.status(&pid), "quarantined");
        lab.ok(&["object", "restore", &pid]);
        drop(vol);
    }

    /// The scope of recovery (owner decision 2026-11-15, P14): claim
    /// recovery is machine-wide. A report-only `doctor` run by another
    /// session lists the crashed claim and changes nothing; a plain
    /// `doctor --fix` from that session recovers it.
    #[test]
    #[ignore = "slow: kills processes"]
    fn ts10_recovery_is_machine_wide_whatever_the_doctor_scope() {
        let lab = Lab::new("cr-scope");
        let (id, p) = crashed_file(&lab, "a", &[], "after-capture-rename");
        let item = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        let other = [("CODEX_THREAD_ID", "another-session")];
        let o = lab.run_env(&["doctor", "-o", "json"], &other);
        assert_eq!(o.code, Some(0), "{}", o.text());
        let recs = o.json()["doctor"]["recovery"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(action(&recs, &id), "moved-back-and-released");
        assert_eq!(lab.status(&id), "cleaning");
        assert_eq!(lab.claims(&id), 1);
        assert!(item.is_file() && !p.exists());
        let o = lab.run_env(&["doctor", "--fix", "-o", "json"], &other);
        assert_eq!(o.code, Some(0), "{}", o.text());
        let recs = o.json()["doctor"]["recovery"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(action(&recs, &id), "moved-back-and-released");
        ended(&lab, &id, "active");
        assert_eq!(std::fs::read(&p).unwrap(), b"a");
    }

    // ---- worktrees -------------------------------------------------------

    /// A primary repository with a bare `origin` and a linked worktree
    /// `wt` on `topic`, committed and pushed with an upstream.
    fn worktree_fixture(label: &str) -> (support::repo::Repo, PathBuf) {
        let repo = support::repo::Repo::init(label);
        repo.add_bare_remote("origin");
        repo.push("origin", "main");
        let wt = repo.add_worktree("wt", "topic");
        std::fs::write(wt.join("t.txt"), "t\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "t"]);
        git(&wt, &["push", "-q", "-u", "origin", "topic"]);
        git(
            &repo.path,
            &["merge", "-q", "--no-ff", "-m", "merge topic", "topic"],
        );
        git(&repo.path, &["push", "-q", "origin", "main"]);
        (repo, wt)
    }

    fn listed(repo: &support::repo::Repo, wt: &Path) -> bool {
        git(&repo.path, &["worktree", "list", "--porcelain"])
            .lines()
            .any(|l| l == format!("worktree {}", wt.display()))
    }

    /// A `git` wrapper in `dir`: on `worktree remove` it appends its pid to
    /// `pids` (killed by the guard), creates `reached`, waits for `go`, then either
    /// exits 1 (when `fail`) or runs the real git.
    fn waiting_git(dir: &Path, fail: bool) -> (PathBuf, PathBuf, p05::Pids) {
        let bin = dir.join("wrap-bin");
        std::fs::create_dir_all(&bin).unwrap();
        let reached = dir.join("reached");
        let go = dir.join("go");
        let pids = dir.join("pids");
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in\n  *' worktree remove '*)\n    echo $$ >> '{pids}'\n    : > '{reached}'\n    while [ ! -e '{go}' ]; do sleep 0.05; done\n    {fail}\n    ;;\nesac\nexec '{real}' \"$@\"\n",
            pids = pids.display(),
            reached = reached.display(),
            go = go.display(),
            fail = if fail {
                "echo 'fatal: refused by the test' >&2; exit 1"
            } else {
                ":"
            },
            real = p05::real_git(),
        );
        let path = bin.join("git");
        std::fs::write(&path, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (reached, go, p05::Pids(pids))
    }

    /// Worktree killed before `effect_started_at`: released; killed after
    /// it once git finished: `cleaned`.
    #[test]
    #[ignore = "slow: kills processes, real git"]
    fn ts10_worktree_before_and_after_the_removal() {
        let lab = Lab::new("cr-wt");
        let (repo, wt) = worktree_fixture("cr-wt-repo");
        let id = lab.register_path(&wt, "worktree");
        lab.crash(&["object", "clean", &id], "after-claim");
        assert_eq!(action(&fix(&lab), &id), "released");
        ended(&lab, &id, "active");
        assert!(listed(&repo, &wt));
        lab.crash(&["object", "clean", &id], "after-effect");
        assert!(!listed(&repo, &wt), "git removed it before the kill");
        assert_eq!(action(&fix(&lab), &id), "finished-as-quarantined");
        ended(&lab, &id, "quarantined");
    }

    /// Worktree killed after `effect_started_at` while the `git worktree
    /// remove` child is paused (a wrapper `git` that waits), the child
    /// outliving brot: not released, guarded writes refuse with `BROT508`;
    /// after the child finishes, the next `--fix` ends it `cleaned`.
    #[test]
    #[ignore = "slow: kills processes, real git"]
    fn ts10_worktree_with_the_git_child_outliving_brot() {
        let lab = Lab::new("cr-wt-child");
        let (repo, wt) = worktree_fixture("cr-wt-child-repo");
        let id = lab.register_path(&wt, "worktree");
        let scratch = support::temp_dir("cr-wt-child-bin");
        let (reached, go, pids) = waiting_git(&scratch, false);
        let path = p05::path_with(&scratch.join("wrap-bin"));
        let run = lab.spawn(
            &["object", "clean", &id],
            &[("PATH", path.to_str().unwrap())],
        );
        p05::wait_until(BOUND, "git worktree remove starts", || reached.exists());
        assert!(
            lab.one::<Option<String>>(
                "SELECT effect_started_at FROM clean_claims WHERE object_id = ?1",
                [p05::num(&id)]
            )
            .is_some()
        );
        run.kill();
        assert!(pids.any_alive(), "the git child outlives brot");
        let recs = fix(&lab);
        assert_eq!(action(&recs, &id), "worktree-still-listed");
        assert_eq!(lab.status(&id), "cleaning");
        assert_eq!(lab.claims(&id), 1);
        lab.run(&["blocker", "add", &id, "--text", "x"])
            .assert_code(5, "BROT508");
        lab.run(&["object", "validate", &id, "--keep"])
            .assert_code(5, "BROT508");
        lab.run(&["object", "clean", &id]).assert_code(5, "BROT508");
        std::fs::write(&go, b"").unwrap();
        p05::wait_until(BOUND, "the git child finishes", || !pids.any_alive());
        assert!(!listed(&repo, &wt));
        assert_eq!(action(&fix(&lab), &id), "finished-as-quarantined");
        ended(&lab, &id, "quarantined");
    }

    /// Worktree killed after `effect_started_at` when git refused (it still
    /// lists the worktree): stays `cleaning` and reported, until
    /// `--assume-lost` (the worktree is present: `active` with
    /// `needs_validation`).
    #[test]
    #[ignore = "slow: kills processes, real git"]
    fn ts10_worktree_git_refused_then_assume_lost() {
        let lab = Lab::new("cr-wt-refused");
        let (repo, wt) = worktree_fixture("cr-wt-refused-repo");
        let id = lab.register_path(&wt, "worktree");
        let scratch = support::temp_dir("cr-wt-refused-bin");
        let (_, go, _pids) = waiting_git(&scratch, true);
        std::fs::write(&go, b"").unwrap();
        let path = p05::path_with(&scratch.join("wrap-bin"));
        let o = lab.run_env(
            &["object", "clean", &id],
            &[
                ("PATH", path.to_str().unwrap()),
                ("BROT_TEST_CHECKPOINT", "after-effect:abort"),
            ],
        );
        o.assert_aborted();
        assert!(listed(&repo, &wt));
        for _ in 0..2 {
            assert_eq!(action(&fix(&lab), &id), "worktree-still-listed");
            assert_eq!(lab.status(&id), "cleaning");
        }
        let o = assume_lost(&lab, &id);
        assert_eq!(o.code, Some(0), "{}", o.text());
        ended(&lab, &id, "active");
        assert!(lab.needs_validation(&id));
        assert!(wt.is_dir(), "assume-lost removes nothing");
    }

    /// A local-branch claim and a worktree claim with `effect_started_at`
    /// whose repository directory is missing: reported, unchanged;
    /// recovered once it returns, or ended by `--assume-lost`. A worktree
    /// claim without the marker is released even then.
    #[test]
    #[ignore = "slow: kills processes, real git"]
    fn ts10_a_repository_that_cannot_be_read() {
        let lab = Lab::new("cr-norepo");
        let (repo, wt) = worktree_fixture("cr-norepo-repo");
        repo.git(&["branch", "gone-later"]);
        repo.git(&["push", "-q", "origin", "gone-later"]);
        let br = lab.register(
            "gone-later",
            "branch",
            &["--repo", repo.path.to_str().unwrap()],
        );
        lab.crash(&["object", "clean", &br], "after-claim");
        let wid = lab.register_path(&wt, "worktree");
        lab.crash(&["object", "clean", &wid], "after-effect-started");
        let aside = repo.root.join("repo-aside");
        std::fs::rename(&repo.path, &aside).unwrap();
        let recs = fix(&lab);
        assert_eq!(action(&recs, &br), "repository-unreadable");
        assert_eq!(action(&recs, &wid), "repository-unreadable");
        assert_eq!(lab.status(&br), "cleaning");
        assert_eq!(lab.status(&wid), "cleaning");
        std::fs::rename(&aside, &repo.path).unwrap();
        let recs = fix(&lab);
        assert_eq!(action(&recs, &br), "released", "no backup ref was written");
        ended(&lab, &br, "active");
        assert_eq!(action(&recs, &wid), "worktree-still-listed");
        std::fs::rename(&repo.path, &aside).unwrap();
        let o = assume_lost(&lab, &wid);
        assert_eq!(o.code, Some(0), "{}", o.text());
        ended(&lab, &wid, "active");
        std::fs::rename(&aside, &repo.path).unwrap();

        // Without the marker: released although the repository is away.
        let (repo2, wt2) = worktree_fixture("cr-norepo-repo2");
        let w2 = lab.register_path(&wt2, "worktree");
        lab.crash(&["object", "clean", &w2], "after-claim");
        let aside2 = repo2.root.join("repo-aside");
        std::fs::rename(&repo2.path, &aside2).unwrap();
        assert_eq!(action(&fix(&lab), &w2), "released");
        std::fs::rename(&aside2, &repo2.path).unwrap();
        assert_eq!(lab.claims(&w2), 0);
    }

    /// Local branch: killed after the ref transaction (the backup ref
    /// exists): `cleaned`, also when the branch name was created again;
    /// killed before it (no backup ref): released.
    #[test]
    #[ignore = "slow: kills processes, real git"]
    fn ts10_local_branch() {
        let lab = Lab::new("cr-branch");
        let repo = support::repo::Repo::init("cr-branch-repo");
        repo.add_bare_remote("origin");
        repo.push("origin", "main");
        for b in ["one", "two"] {
            repo.git(&["branch", b]);
            repo.push("origin", b);
        }
        let one = lab.register("one", "branch", &["--repo", repo.path.to_str().unwrap()]);
        let two = lab.register("two", "branch", &["--repo", repo.path.to_str().unwrap()]);
        lab.crash(&["object", "clean", &one], "after-ref-transaction");
        lab.crash(&["object", "clean", &two], "after-claim");
        let refs = repo.git(&["for-each-ref", "--format=%(refname)"]);
        assert!(!refs.contains("refs/heads/one\n") && refs.contains("refs/brot/backup/"));
        // The name is created again before the fix.
        repo.git(&["branch", "one"]);
        let recs = fix(&lab);
        assert_eq!(action(&recs, &one), "finished-as-cleaned");
        ended(&lab, &one, "cleaned");
        assert_eq!(action(&recs, &two), "released");
        ended(&lab, &two, "active");
        assert!(
            repo.git(&["for-each-ref", "refs/heads/two"])
                .contains("two")
        );
        lab.ok(&["object", "clean", &two]);
        assert_eq!(lab.status(&two), "cleaned");
    }

    // ---- trash (macOS) -----------------------------------------------------

    /// `trash`, on a disk image so nothing reaches the user's Trash: no
    /// marker, released; marker and path gone, `cleaned`; marker and path
    /// present, `active` with `needs_validation` (reason `trash was
    /// started`).
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "slow: kills processes, attaches a disk image"]
    fn ts10_trash() {
        use super::support::volumes::SecondVolume;
        let lab = Lab::new("cr-trash");
        let vol = SecondVolume::new(&lab.sb.dir).expect("a disk image on macOS");
        let mk = |name: &str| {
            let p = vol.root.join(name);
            std::fs::write(&p, name).unwrap();
            lab.register_path(&p, "file")
        };
        let (a, b, c) = (mk("a"), mk("b"), mk("c"));
        let trash = ["--mode", "trash"];
        let crash = |id: &str, point: &str| {
            let mut args = vec!["object", "clean", id];
            args.extend(trash);
            lab.crash(&args, point);
        };
        crash(&a, "after-claim");
        crash(&b, "after-effect");
        crash(&c, "after-effect-started");
        assert!(!vol.root.join("b").exists(), "b went to the Trash");
        let recs = fix(&lab);
        assert_eq!(action(&recs, &a), "released");
        ended(&lab, &a, "active");
        assert_eq!(action(&recs, &b), "finished-as-cleaned");
        ended(&lab, &b, "cleaned");
        assert_eq!(action(&recs, &c), "ended-needing-validation");
        ended(&lab, &c, "active");
        assert!(lab.needs_validation(&c));
        assert!(
            lab.reason(&c).contains("trash was started"),
            "{}",
            lab.reason(&c)
        );
        drop(vol);
    }
}
