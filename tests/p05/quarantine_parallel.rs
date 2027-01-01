//! `object clean --mode hard` through the binary: a signal before the
//! point of no return (review R2-N3), and several brot processes cleaning
//! different directories into one central area at once (review R2-N1,
//! `slow`). Every run goes through a `support::brot::Sandbox`.
use crate::p05_support as p05;

use p05::Lab;

/// R2-N3: SIGTERM at `after-verified` stops a `hard` clean before
/// `destroy_started_at`: exit 143, the row `held` without the marker, the
/// object `quarantined`, and `object restore` brings the directory back.
#[test]
fn ts14_sigterm_after_verified_keeps_a_hard_clean_restorable() {
    let lab = Lab::new("q-sigterm-hard");
    let dir = lab.dir("job");
    let id = lab.register_path(&dir, "directory");
    let out = lab.run_env(
        &["object", "clean", &id, "--yes", "--mode", "hard"],
        &[("BROT_TEST_CHECKPOINT", "after-verified:sigterm")],
    );
    assert_eq!(out.code, Some(143), "{}", out.text());
    let held = lab.q(&id, "quarantine_path").expect("held item");
    assert!(
        out.stdout
            .contains(&format!("Quarantine path for any remaining data: {held}")),
        "{}",
        out.text()
    );
    assert!(!out.stdout.contains("no backup or restore"));
    assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
    assert_eq!(lab.q(&id, "destroy_started_at"), None);
    assert_eq!(lab.status(&id), "quarantined");
    assert!(!dir.exists());
    lab.ok(&["object", "restore", &id]);
    assert_eq!(std::fs::read(dir.join("a")).expect("restored"), b"a");
}

#[test]
fn interrupted_hard_deletion_never_promises_an_intact_capture() {
    let lab = Lab::new("q-partial-hard");
    let dir = lab.dir("job");
    lab.file("job/b", "b");
    let id = lab.register_path(&dir, "directory");
    let out = lab.run_env(
        &["object", "clean", &id, "--yes", "--mode", "hard"],
        &[("BROT_TEST_CHECKPOINT", "mid-destroy:sigterm")],
    );
    assert_eq!(out.code, Some(143), "{}", out.text());
    let held = lab.q(&id, "quarantine_path").expect("held row");
    assert_eq!(std::fs::read_dir(&held).expect("remainder").count(), 1);
    assert!(
        out.stdout
            .contains(&format!("Quarantine path for any remaining data: {held}")),
        "{}",
        out.text()
    );
    assert!(!out.stdout.contains("brot object restore"));
}

mod slow {
    use super::p05::Lab;

    /// R2-N1: four brot processes, each cleaning eight directories with
    /// `--mode hard` into one central area, refuse nothing and leave
    /// nothing at the original paths.
    #[test]
    #[ignore = "slow: 32 cleans in 4 processes at once"]
    fn r2n1_parallel_hard_cleans_into_one_area_never_refuse() {
        const WORKERS: usize = 4;
        const EACH: usize = 8;
        let lab = Lab::new("q-parallel");
        let ids: Vec<Vec<(String, std::path::PathBuf)>> = (0..WORKERS)
            .map(|w| {
                (0..EACH)
                    .map(|k| {
                        let d = lab.dir(&format!("d{w}-{k}"));
                        (lab.register_path(&d, "directory"), d)
                    })
                    .collect()
            })
            .collect();
        let failures: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = ids
                .iter()
                .map(|batch| {
                    let lab = &lab;
                    s.spawn(move || {
                        batch
                            .iter()
                            .filter_map(|(id, _)| {
                                let o =
                                    lab.run(&["object", "clean", id, "--yes", "--mode", "hard"]);
                                (o.code != Some(0)).then(|| format!("{id}: {}", o.text()))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("worker"))
                .collect()
        });
        assert!(
            failures.is_empty(),
            "{} refusals:\n{}",
            failures.len(),
            failures.join("\n")
        );
        for (id, d) in ids.iter().flatten() {
            assert!(!d.exists(), "{id} left {}", d.display());
            assert_eq!(lab.status(id), "cleaned");
        }
    }
}
