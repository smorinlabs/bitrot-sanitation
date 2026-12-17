//! P05-TS05 and TS19 on a second volume (`slow`): a disk image attached
//! under the test's own directory on macOS, a folder of `/dev/shm` on
//! Linux. An item on another volume than the central area is captured
//! beside itself and stays there; nothing is copied.
use crate::support;

mod slow {
    use std::path::PathBuf;

    use bitrot_sanitation_core::clean::AreaKind;
    use bitrot_sanitation_core::config::DeleteMode;
    use bitrot_sanitation_core::model::{QuarantineState, Status};

    use super::support;
    use super::support::volumes::{Real, SecondVolume, purge, restore};

    /// P05-TS05: a beside-item capture on the second volume, then restore,
    /// purge and `hard` there; the emptied area goes and nothing ever
    /// appears in the central area.
    #[test]
    #[ignore = "slow: attaches a second volume"]
    fn ts05_an_item_on_another_volume_stays_beside_itself() {
        let base = support::temp_dir("q-vol");
        let Some(vol) = SecondVolume::new(&base) else {
            eprintln!("no second volume here; skipped");
            return;
        };
        let w = Real::new(&base);
        let dir = vol.root.join("w");
        std::fs::create_dir_all(dir.join("job/sub")).expect("test step");
        std::fs::write(dir.join("job/sub/x"), b"x").expect("test step");
        let (id, out) = w.clean(&dir.join("job"), "directory", DeleteMode::Quarantine);
        let out = out.expect("test step");
        assert_eq!(out.detail["effects"][0]["detail"]["area"], "beside-item");
        let row = w.live(id).expect("test step");
        let area = dir.join(w.env.beside_area_name());
        assert!(
            PathBuf::from(&row.quarantine_path).starts_with(&area),
            "{}",
            row.quarantine_path
        );
        assert!(!dir.join("job").exists());
        assert_eq!(
            std::fs::read_dir(w.env.central_area())
                .map(Iterator::count)
                .unwrap_or(0),
            0
        );
        let list = w.svc().quarantine_list(&w.ports()).expect("test step");
        assert_eq!(list.held[0].area, AreaKind::BesideItem);
        let r = restore(&w, id).expect("test step");
        assert_eq!(r.area, Some(AreaKind::BesideItem));
        assert_eq!(
            std::fs::read(dir.join("job/sub/x")).expect("test step"),
            b"x"
        );
        assert!(!area.exists(), "the emptied beside-item area goes");

        let (id, out) = w.clean(&dir.join("job"), "directory", DeleteMode::Quarantine);
        out.expect("test step");
        let r = purge(&w, &[id]);
        assert_eq!(r.purged.len(), 1, "{r:?}");
        assert_eq!(w.status(id), Status::Cleaned);
        assert!(!area.exists());

        std::fs::write(dir.join("f"), b"f").expect("test step");
        let (id, out) = w.clean(&dir.join("f"), "file", DeleteMode::Hard);
        out.expect("test step");
        assert!(!dir.join("f").exists());
        let row = bitrot_sanitation_core::store::read(&w.store, |r| {
            r.quarantine_items(&[QuarantineState::Purged])
        })
        .expect("test step");
        assert!(row.iter().any(|r| r.object_id == id));
        drop(vol);
    }

    /// P05-TS19 and spike S7 (macOS): `trash` of a file and of a `file`
    /// object that is a symlink, on the disk image, so the Trash used is
    /// the image's own `.Trashes`: the link itself goes, its target stays,
    /// and no dialog is needed (the `NSFileManager` method).
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "slow: attaches a second volume"]
    fn ts19_trash_moves_a_symlink_itself_to_the_trash() {
        let base = support::temp_dir("q-trash");
        let Some(vol) = SecondVolume::new(&base) else {
            eprintln!("no disk image here; skipped");
            return;
        };
        let w = Real::new(&base);
        let dir = vol.root.join("w");
        std::fs::create_dir_all(&dir).expect("test step");
        let target = dir.join("target.txt");
        std::fs::write(&target, b"keep me").expect("test step");
        std::os::unix::fs::symlink(&target, dir.join("link")).expect("test step");
        std::fs::write(dir.join("plain"), b"p").expect("test step");
        for name in ["link", "plain"] {
            let (id, out) = w.clean(&dir.join(name), "file", DeleteMode::Trash);
            out.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert!(
                std::fs::symlink_metadata(dir.join(name)).is_err(),
                "{name} is gone"
            );
            assert_eq!(w.status(id), Status::Cleaned);
        }
        assert_eq!(
            std::fs::read(&target).expect("test step"),
            b"keep me",
            "the link's target stays"
        );
        let trashes = vol.root.join(".Trashes");
        assert!(trashes.exists(), "the item went to the volume's own Trash");
        drop(vol);
    }
}
