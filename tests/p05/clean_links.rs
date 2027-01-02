//! Cleaning a worktree or a directory that holds links pointing outside
//! it, with no override: the links go (or move, or come back) as links and
//! what they point to keeps its content and metadata. Real files and git,
//! all inside the sandbox.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

use crate::p05_support::Lab;
use crate::wts::{Repo, commit_all, git, write};

const OVERRIDE: [&str; 5] = [
    "--force-agent",
    "--override",
    "BROT506:escaping-symlink",
    "--reason",
    "reviewed",
];

/// Everything about one path that following a link to it could change.
/// Access time is left out: the snapshot itself reads the files.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    id: (u64, u64),
    mode: u32,
    nlink: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    flags: u32,
    /// A link's target, or a readable file's bytes.
    content: Option<Vec<u8>>,
}

#[cfg(target_os = "macos")]
fn flags(m: &std::fs::Metadata) -> u32 {
    std::os::macos::fs::MetadataExt::st_flags(m)
}

#[cfg(not(target_os = "macos"))]
fn flags(_m: &std::fs::Metadata) -> u32 {
    0
}

/// Every path at and below `root`, no link followed.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Seen> {
    let mut out = BTreeMap::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(p) = todo.pop() {
        let m = std::fs::symlink_metadata(&p).unwrap();
        let content = if m.is_symlink() {
            Some(
                std::fs::read_link(&p)
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes(),
            )
        } else if m.is_dir() {
            todo.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            None
        } else {
            std::fs::read(&p).ok()
        };
        out.insert(
            p,
            Seen {
                id: (m.dev(), m.ino()),
                mode: m.mode(),
                nlink: m.nlink(),
                size: m.size(),
                mtime: (m.mtime(), m.mtime_nsec()),
                ctime: (m.ctime(), m.ctime_nsec()),
                flags: flags(&m),
                content,
            },
        );
    }
    out
}

/// Every link below `root`, by relative path, with its exact target text.
fn links(root: &Path) -> BTreeMap<PathBuf, OsString> {
    snapshot(root)
        .into_keys()
        .filter_map(|p| {
            let target = std::fs::read_link(&p).ok()?;
            Some((
                p.strip_prefix(root).unwrap().to_path_buf(),
                target.into_os_string(),
            ))
        })
        .collect()
}

/// `to` as seen from the directory `from`; both absolute.
fn relative(from: &Path, to: &Path) -> PathBuf {
    let (a, b): (Vec<Component<'_>>, Vec<Component<'_>>) =
        (from.components().collect(), to.components().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    std::iter::repeat_n(Component::ParentDir, a.len() - same)
        .chain(b[same..].iter().copied())
        .collect()
}

/// What the links point to: `<sandbox>/outside` and the sandbox home's
/// `.ssh`, which is on the built-in deny list.
struct Targets {
    outside: PathBuf,
    denied: PathBuf,
    before: [BTreeMap<PathBuf, Seen>; 2],
}

/// The links [`Targets::plant`] makes.
const PLANTED: usize = 8;

impl Targets {
    fn new(lab: &Lab) -> Self {
        let outside = lab.sb.dir.join("outside");
        let denied = lab.sb.dir.join(".ssh");
        write(&outside, "file", "keep me");
        write(&outside, "dir/inner/deep", "deep");
        write(&outside, "dir/top", "top");
        write(&outside, "sealed", "never read");
        write(&denied, "id", "synthetic");
        // Reading through a link to this one fails.
        std::fs::set_permissions(
            outside.join("sealed"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        symlink("file", outside.join("hop")).unwrap();
        let before = [snapshot(&outside), snapshot(&denied)];
        Self {
            outside,
            denied,
            before,
        }
    }

    /// Links of every kind in `tree`, at its top and in `tree/sub`.
    fn plant(&self, tree: &Path) -> BTreeMap<PathBuf, OsString> {
        let sub = tree.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("own"), b"own").unwrap();
        let o = &self.outside;
        for (target, link) in [
            (o.join("file"), tree.join("to-file")),
            (o.join("dir"), tree.join("to-dir")),
            (o.join("gone"), tree.join("dangling")),
            (relative(&sub, &o.join("file")), sub.join("relative")),
            (o.join("sealed"), sub.join("to-sealed")),
            (self.denied.clone(), sub.join("to-denied")),
            // A chain: through a link in the tree, then one outside it.
            (o.join("hop"), sub.join("chain-2")),
            (PathBuf::from("chain-2"), sub.join("chain-1")),
        ] {
            symlink(target, link).unwrap();
        }
        let made = links(tree);
        assert_eq!(made.len(), PLANTED);
        made
    }

    #[track_caller]
    fn assert_untouched(&self, when: &str) {
        assert_eq!(snapshot(&self.outside), self.before[0], "{when}: outside");
        assert_eq!(snapshot(&self.denied), self.before[1], "{when}: denied");
    }
}

/// A merged, pushed worktree whose branch tracks every planted link.
fn linked_worktree(repo: &Repo, name: &str, t: &Targets) -> (PathBuf, BTreeMap<PathBuf, OsString>) {
    let wt = repo.worktree(name);
    let made = t.plant(&wt);
    commit_all(&wt, "links");
    git(&wt, &["push", "-q"]);
    git(
        &repo.main,
        &["merge", "-q", "--no-ff", "-m", "merge links", name],
    );
    git(&repo.main, &["push", "-q", "origin", "main"]);
    (wt, made)
}

/// The dry run lists every link without refusing.
fn assert_listed(lab: &Lab, id: &str, tree: &Path, made: &BTreeMap<PathBuf, OsString>) {
    let v = lab
        .ok(&["object", "clean", id, "--dry-run", "-o", "json"])
        .json();
    let plan = &v["clean"]["objects"][0]["plan"];
    assert_eq!(plan["risk_class"], "low", "{plan}");
    assert!(plan.get("refusals").is_none(), "{plan}");
    let notes = plan["notes"].to_string();
    assert!(
        notes.contains(&format!("{PLANTED} escaping symlinks")),
        "{notes}"
    );
    for (rel, target) in made {
        let line = format!(
            "{} -> {}",
            tree.join(rel).display(),
            Path::new(target).display()
        );
        assert!(notes.contains(&line), "{line}: {notes}");
    }
}

#[test]
fn a_directory_is_quarantined_restored_and_purged_without_touching_link_targets() {
    let lab = Lab::new("links-dir");
    let t = Targets::new(&lab);
    let d = lab.dir("d");
    let made = t.plant(&d);
    let id = lab.register_path(&d, "directory");
    assert_listed(&lab, &id, &d, &made);

    lab.ok(&["object", "clean", &id]);
    assert!(!d.exists());
    assert_eq!(lab.status(&id), "quarantined");
    let held = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
    assert_eq!(links(&held), made, "the held item keeps links as links");
    t.assert_untouched("quarantine");

    lab.ok(&["object", "restore", &id]);
    assert_eq!(links(&d), made, "the links come back as links");
    t.assert_untouched("restore");

    lab.ok(&["object", "clean", &id]);
    lab.ok(&["quarantine", "purge", &id, "--yes"]);
    assert_eq!(lab.status(&id), "cleaned");
    assert!(!held.exists() && !d.exists());
    t.assert_untouched("purge");
}

#[test]
fn a_directory_is_hard_deleted_without_touching_link_targets() {
    let lab = Lab::new("links-hard");
    let t = Targets::new(&lab);
    let d = lab.dir("d");
    t.plant(&d);
    let id = lab.register_path(&d, "directory");
    lab.ok(&["object", "clean", &id, "--mode", "hard"]);
    assert!(!d.exists());
    assert_eq!(lab.status(&id), "cleaned");
    t.assert_untouched("hard");
}

#[test]
fn a_worktree_is_archived_restored_and_purged_without_touching_link_targets() {
    let lab = Lab::new("links-wt");
    let repo = Repo::new("links-wt");
    let t = Targets::new(&lab);
    let (wt, made) = linked_worktree(&repo, "fix", &t);
    let id = lab.register_path(&wt, "worktree");
    assert_listed(&lab, &id, &wt, &made);

    lab.ok(&["object", "clean", &id]);
    assert!(!wt.exists());
    assert_eq!(lab.status(&id), "quarantined");
    t.assert_untouched("archive");

    lab.ok(&["object", "restore", &id]);
    assert_eq!(links(&wt), made, "the links come back as links");
    t.assert_untouched("restore");

    lab.ok(&["object", "clean", &id]);
    lab.ok(&["quarantine", "purge", &id, "--yes"]);
    assert!(!wt.exists());
    t.assert_untouched("purge");
}

#[test]
fn a_worktree_is_removed_in_the_other_modes_without_touching_link_targets() {
    let lab = Lab::new("links-wt-modes");
    let t = Targets::new(&lab);
    for mode in ["backup-ref", "hard"] {
        let repo = Repo::new("links-wt-modes");
        let (wt, _) = linked_worktree(&repo, mode, &t);
        let id = lab.register_path(&wt, "worktree");
        lab.ok(&["object", "clean", &id, "--mode", mode]);
        assert!(!wt.exists(), "{mode}");
        t.assert_untouched(mode);
    }
}

/// Untracked links still make the tree dirty. Once that is overridden, the
/// archive bundle stores and restores them as links.
#[test]
fn untracked_links_still_need_the_dirty_tree_override_and_restore_as_links() {
    let lab = Lab::new("links-dirty");
    let repo = Repo::new("links-dirty");
    let t = Targets::new(&lab);
    let wt = repo.worktree("fix");
    let made = t.plant(&wt);
    let id = lab.register_path(&wt, "worktree");
    let o = lab.run(&["object", "clean", &id]);
    o.assert_code(5, "BROT504:dirty-tree");
    assert!(!o.text().contains("BROT506"), "{}", o.text());
    assert_eq!(links(&wt), made);

    lab.ok(&[
        "object",
        "clean",
        &id,
        "--force-agent",
        "--override",
        "BROT504:dirty-tree",
        "--reason",
        "links",
    ]);
    assert!(!wt.exists());
    t.assert_untouched("archive");
    lab.ok(&["object", "restore", &id]);
    assert_eq!(links(&wt), made);
    t.assert_untouched("restore");
}

/// Command lines written for the old refusal keep working; the override is
/// reported as unused and no `override` action is recorded.
#[test]
fn the_retired_override_is_still_accepted() {
    let lab = Lab::new("links-override");
    let t = Targets::new(&lab);
    let d = lab.dir("d");
    t.plant(&d);
    let id = lab.register_path(&d, "directory");
    let mut args = vec!["object", "clean", &id, "-o", "json"];
    args.extend(OVERRIDE);
    let v = lab.ok(&args).json();
    assert_eq!(
        v["clean"]["objects"][0]["plan"]["unused_overrides"],
        serde_json::json!(["BROT506:escaping-symlink"]),
        "{v}"
    );
    assert!(lab.actions("override").is_empty());
    assert!(!d.exists());
    t.assert_untouched("override");
}

/// Outside links do not weaken another check: a nested repository and a
/// root reached through a link into a denied area still refuse. An object
/// registered at a link's target is not part of the tree and stays active.
#[test]
fn other_protections_still_refuse_beside_links() {
    let lab = Lab::new("links-others");
    let t = Targets::new(&lab);

    let nested = lab.dir("nested");
    let made = t.plant(&nested);
    git(&nested, &["init", "-q", "repo"]);
    let id = lab.register_path(&nested, "directory");
    lab.run(&["object", "clean", &id])
        .assert_code(5, "BROT506:nested-repository");
    assert_eq!(links(&nested), made);

    let through = lab.w.join("through");
    symlink(&t.denied, &through).unwrap();
    let id = lab.register_path(&through.join("id"), "file");
    lab.run(&["object", "clean", &id]).assert_code(5, "BROT505");
    t.assert_untouched("denied root");

    let d = lab.dir("d");
    t.plant(&d);
    let target = lab.register_path(&t.outside.join("dir"), "directory");
    let id = lab.register_path(&d, "directory");
    lab.ok(&["object", "clean", &id]);
    assert_eq!(lab.status(&target), "active");
    t.assert_untouched("registered target");
}

#[test]
fn sweep_cleans_a_directory_with_links_and_names_them_in_k303() {
    let lab = Lab::new("links-sweep");
    let t = Targets::new(&lab);
    let d = lab.dir("d");
    t.plant(&d);
    let id = lab.register_path(&d, "directory");
    let v = lab.ok(&["status", "--explain", &id, "-o", "json"]).json();
    let text = v.to_string();
    assert!(
        text.contains(&format!("{PLANTED} escaping symlinks")),
        "{v}"
    );
    assert!(text.contains("to-denied -> "), "{v}");
    assert!(!text.contains("no escaping symlinks"), "{v}");

    lab.ok(&["sweep", "--yes"]);
    assert!(!d.exists());
    assert_eq!(lab.status(&id), "quarantined");
    t.assert_untouched("sweep");
}

mod slow {
    use super::{Lab, Targets, links};
    use crate::support::volumes::SecondVolume;

    /// On another volume nothing is copied: the item is renamed into an
    /// area beside itself, so its links are never read through.
    #[test]
    #[ignore = "slow: attaches a second volume"]
    fn another_volume_keeps_links_as_links_and_their_targets_untouched() {
        let lab = Lab::new("q-links-vol");
        let Some(vol) = SecondVolume::new(&lab.sb.dir) else {
            eprintln!("no second volume here; skipped");
            return;
        };
        let t = Targets::new(&lab);
        let d = vol.root.join("w/d");
        let made = t.plant(&d);
        let id = lab.register_path(&d, "directory");
        lab.ok(&["object", "clean", &id]);
        let held = lab.q(&id, "quarantine_path").unwrap();
        assert!(held.starts_with(vol.root.to_str().unwrap()), "{held}");
        assert_eq!(links(held.as_ref()), made);
        lab.ok(&["object", "restore", &id]);
        assert_eq!(links(&d), made);
        t.assert_untouched("restore");
        lab.ok(&["object", "clean", &id]);
        lab.ok(&["quarantine", "purge", &id, "--yes"]);
        t.assert_untouched("purge");

        t.plant(&d);
        let id = lab.register_path(&d, "directory");
        lab.ok(&["object", "clean", &id, "--mode", "hard"]);
        assert!(!d.exists());
        t.assert_untouched("hard");
    }

    /// On the disk image, so the Trash used is the image's own `.Trashes`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "slow: attaches a second volume"]
    fn trash_moves_a_directory_with_its_links_and_not_their_targets() {
        let lab = Lab::new("q-links-trash");
        let vol = SecondVolume::new(&lab.sb.dir).expect("a disk image");
        let t = Targets::new(&lab);
        let d = vol.root.join("w/d");
        t.plant(&d);
        let id = lab.register_path(&d, "directory");
        lab.ok(&["object", "clean", &id, "--mode", "trash"]);
        assert!(!d.exists());
        assert!(vol.root.join(".Trashes").exists());
        t.assert_untouched("trash");
    }
}
