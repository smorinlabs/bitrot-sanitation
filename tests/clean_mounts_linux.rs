//! Plan spike S6 (design §9.1 step 6c, open verification V12, P05-TS03
//! Linux fixture): inside `unshare -Urm`, a same-device bind mount of a
//! directory and of a single file is caught twice over, by
//! `/proc/self/mountinfo` and by the `statx` mount ID, while `st_dev`
//! alone misses it.
//!
//! The test re-executes its own binary under `unshare -Urm` with
//! `BROT_S6_CHILD` set; the child makes the bind mounts and asserts. If
//! `unshare` itself is refused (unprivileged user namespaces restricted),
//! the test fails with a message that says so: it never passes silently.
#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    reason = "the child's helpers panic on setup failure"
)]

mod support;

mod slow {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use bitrot_sanitation::fs::SystemFsAt;
    use bitrot_sanitation::mounts::SystemMounts;
    use bitrot_sanitation_core::clean::mounts::MountTable;
    use bitrot_sanitation_core::clean::walk::walk;
    use bitrot_sanitation_core::error::ErrorCode;
    use bitrot_sanitation_core::ports::{FsAtPort, MountPort, OpenDir};

    const CHILD: &str = "BROT_S6_CHILD";
    const NAME: &str = "slow::s6_same_device_bind_mounts_are_detected";
    const DONE: &str = "S6-CHILD-ASSERTIONS-PASSED";

    #[test]
    #[ignore = "slow: needs unshare -Urm (Linux user and mount namespaces)"]
    fn s6_same_device_bind_mounts_are_detected() {
        if std::env::var_os(CHILD).is_some() {
            child();
            println!("{DONE}");
            return;
        }
        let probe = Command::new("unshare").args(["-Urm", "true"]).output();
        match probe {
            Ok(out) if out.status.success() => {}
            Ok(out) => panic!(
                "S6 NOT RUN: `unshare -Urm true` was refused ({}): {}. \
                 Unprivileged user namespaces are restricted on this machine \
                 (on Ubuntu 24.04: sysctl kernel.apparmor_restrict_unprivileged_userns=1).",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => panic!("S6 NOT RUN: `unshare` could not start: {e}"),
        }
        let exe = std::env::current_exe().unwrap();
        let out = Command::new("unshare")
            .arg("-Urm")
            .arg(&exe)
            .args([
                "--exact",
                NAME,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains(DONE),
            "the S6 child failed ({}):\n--- stdout\n{stdout}\n--- stderr\n{stderr}",
            out.status
        );
    }

    fn bind(src: &Path, dst: &Path) {
        let out = Command::new("mount")
            .arg("--bind")
            .arg(src)
            .arg(dst)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mount --bind {} {}: {}",
            src.display(),
            dst.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Runs inside the new user and mount namespaces.
    fn child() {
        let base = crate::support::temp_dir("s6-bind");
        let src = base.join("src");
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::write(src.join("d/inner"), b"inner").unwrap();
        std::fs::write(src.join("f"), b"src").unwrap();
        // One tree holds a bound directory, the other a bound file.
        let tree_d = base.join("tree-d");
        let tree_f = base.join("tree-f");
        std::fs::create_dir_all(tree_d.join("d")).unwrap();
        std::fs::create_dir_all(&tree_f).unwrap();
        std::fs::write(tree_f.join("f"), b"dst").unwrap();
        bind(&src.join("d"), &tree_d.join("d"));
        bind(&src.join("f"), &tree_f.join("f"));

        let points = SystemMounts.mount_points().expect("mountinfo reads");
        for p in [tree_d.join("d"), tree_f.join("f")] {
            assert!(points.contains(&p), "{} not in {points:?}", p.display());
        }

        let fs = SystemFsAt::new();
        for (tree, name) in [(&tree_d, "d"), (&tree_f, "f")] {
            let dir = OpenDir::open(&fs, tree).unwrap();
            let top = fs.stat_dir(dir.id()).unwrap();
            let bound = fs.stat_at(dir.id(), OsStr::new(name)).unwrap().unwrap();
            assert_eq!(bound.id.dev, top.id.dev, "{name}: a same-device bind mount");
            assert!(top.mount_id.is_some() && bound.mount_id.is_some(), "{name}");
            assert_ne!(bound.mount_id, top.mount_id, "{name}: the mount ID differs");
        }

        let parent = OpenDir::open(&fs, &base).unwrap();
        let real = MountTable::read(&SystemMounts);
        // The table alone, and the mount ID alone (an empty table), each
        // refuse the walk of both trees.
        let blind = MountTable::new(Vec::<PathBuf>::new(), true);
        for tree in [&tree_d, &tree_f] {
            for (label, table, why) in [
                ("table", &real, "it is a mount point"),
                ("mount ID", &blind, "it is on another mount"),
            ] {
                let e = walk(&fs, &parent, tree, table).unwrap_err();
                assert_eq!(e.code, ErrorCode::DenyList, "{label}: {e:?}");
                assert!(e.message.contains(why), "{label}: {e:?}");
            }
        }
        // A root that is itself a bind-mount point refuses too.
        let top = OpenDir::open(&fs, &tree_d).unwrap();
        let e = walk(&fs, &top, &tree_d.join("d"), &real).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(e.message.contains("it is a mount point"), "{e:?}");
    }
}
