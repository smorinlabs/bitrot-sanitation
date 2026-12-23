//! `assert_fs_contract`: the behaviors every handle-relative filesystem
//! adapter must show (design §9.1 step 6a, §9.5; plan risk 2), run against
//! [`FakeFs`](crate::fakes::FakeFs) here and against the real adapter in
//! the facade's `tests/fs_contract.rs`, on both CI platforms.
//!
//! A fidelity bug in the fake is fixed by adding its case here first.
//! Lane B owns this file after the foundation.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::clean::WalkDiff;
use crate::clean::walk::{MountTable, diff, walk};
use crate::ports::{FileKind, FsMutPort, OpenDir, UF_APPEND, UF_IMMUTABLE};

/// Sets up a case's tree outside the port under test.
pub trait FsFixture: Send + Sync {
    /// Create a directory and its missing parents.
    fn dir(&self, path: &Path);
    /// Create a file holding `bytes`.
    fn file(&self, path: &Path, bytes: &[u8]);
    /// Create a symlink.
    fn symlink(&self, link: &Path, target: &Path);
    /// Set the permission bits.
    fn set_mode(&self, path: &Path, mode: u32);
    /// Set `st_flags` (`UF_IMMUTABLE`, `UF_APPEND`); `false` where the
    /// platform has no user flags.
    fn set_user_flags(&self, path: &Path, flags: u32) -> bool;
    /// Whether anything is at `path` (no symlink followed).
    fn exists(&self, path: &Path) -> bool;
    /// Change a file's content and times, as another program would.
    fn modify(&self, path: &Path, bytes: &[u8]);
}

/// One case's world: the port, its fixture, an empty scratch directory,
/// and what the platform supports.
pub struct FsUnderTest {
    /// The adapter under test.
    pub fs: Arc<dyn FsMutPort>,
    /// Sets up the tree.
    pub fixture: Arc<dyn FsFixture>,
    /// An empty, `realpath`-resolved directory for the case.
    pub root: PathBuf,
    /// Whether `UF_IMMUTABLE`/`UF_APPEND` exist (macOS).
    pub user_flags: bool,
    /// Whether `stat_at` reports a mount ID (Linux `statx`).
    pub mount_ids: bool,
}

/// Run every case against worlds made by `make` (one per case).
///
/// # Panics
/// On the first behavior the adapter does not show.
pub fn assert_fs_contract(make: impl Fn() -> FsUnderTest) {
    open_list_and_stat(&make());
    nothing_follows_a_symlink(&make());
    a_handle_survives_a_rename_of_its_directory(&make());
    the_exclusive_rename_never_replaces(&make());
    creation_is_exclusive(&make());
    unlink_and_rmdir_report_their_kinds(&make());
    fchmod_lets_a_0500_directory_be_emptied(&make());
    user_flags_block_and_clear(&make());
    directories_flush(&make());
    the_walk_is_stable_and_sees_every_change(&make());
    file_digest_is_content_bound_and_rejects_non_regular_files(&make());
}

fn n(s: &str) -> &OsStr {
    OsStr::new(s)
}

fn open<'a>(w: &'a FsUnderTest, path: &Path) -> OpenDir<'a> {
    OpenDir::open(w.fs.as_ref(), path).expect("open_dir")
}

fn kind_of(e: &std::io::Error) -> ErrorKind {
    e.kind()
}

fn open_list_and_stat(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("b.txt"), b"hello");
    w.fixture.dir(&r.join("a"));
    w.fixture.symlink(&r.join("c"), Path::new("b.txt"));
    let d = open(w, r);
    let fs = w.fs.as_ref();
    assert_eq!(fs.list(d.id()).expect("list"), ["a", "b.txt", "c"]);
    let root = fs.stat_dir(d.id()).expect("stat_dir");
    assert_eq!(root.kind, FileKind::Dir);
    let f = fs
        .stat_at(d.id(), n("b.txt"))
        .expect("stat")
        .expect("present");
    assert_eq!((f.kind, f.size, f.nlink), (FileKind::File, 5, 1));
    assert_eq!(f.id.dev, root.id.dev);
    assert_eq!(f.mount_id.is_some(), w.mount_ids, "mount ID reporting");
    assert_eq!(f.mount_id, root.mount_id);
    assert!(fs.stat_at(d.id(), n("missing")).expect("stat").is_none());
    assert_eq!(
        fs.read_file_at(d.id(), n("b.txt"), 64).expect("read"),
        b"hello"
    );
    let big = fs
        .read_file_at(d.id(), n("b.txt"), 4)
        .expect_err("over max");
    assert_eq!(kind_of(&big), ErrorKind::InvalidData);
    let a = fs.stat_at(d.id(), n("a")).expect("stat").expect("present");
    assert_eq!(a.kind, FileKind::Dir);
    let sub = d.open_at(n("a")).expect("open_dir_at");
    assert!(fs.list(sub.id()).expect("list").is_empty());
    let missing = d.open_at(n("missing")).expect_err("missing");
    assert_eq!(kind_of(&missing), ErrorKind::NotFound);
}

fn nothing_follows_a_symlink(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.dir(&r.join("real"));
    w.fixture.file(&r.join("real/f"), b"x");
    w.fixture.symlink(&r.join("to-dir"), &r.join("real"));
    w.fixture.symlink(&r.join("to-file"), &r.join("real/f"));
    w.fixture.symlink(&r.join("dangling"), &r.join("nowhere"));
    let d = open(w, r);
    let fs = w.fs.as_ref();
    for link in ["to-dir", "to-file", "dangling"] {
        let st = fs.stat_at(d.id(), n(link)).expect("stat").expect("present");
        assert_eq!(st.kind, FileKind::Symlink, "{link}");
    }
    assert_eq!(
        fs.read_link_at(d.id(), n("to-dir")).expect("readlink"),
        r.join("real").into_os_string()
    );
    let e = fs.read_link_at(d.id(), n("real")).expect_err("not a link");
    assert_eq!(kind_of(&e), ErrorKind::InvalidInput);
    for link in ["to-dir", "to-file"] {
        let e = d.open_at(n(link)).expect_err("a symlink is not opened");
        assert_eq!(kind_of(&e), ErrorKind::NotADirectory, "{link}");
    }
    let e = fs.open_dir(&r.join("to-dir")).expect_err("final symlink");
    assert_eq!(kind_of(&e), ErrorKind::NotADirectory);
    let e = fs
        .read_file_at(d.id(), n("to-file"), 64)
        .expect_err("a symlink is not read");
    assert_eq!(kind_of(&e), ErrorKind::InvalidData);
}

fn a_handle_survives_a_rename_of_its_directory(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("d/inner"), b"1");
    let parent = open(w, r);
    let fs = w.fs.as_ref();
    let d = parent.open_at(n("d")).expect("open d");
    let before = fs.stat_dir(d.id()).expect("stat");
    fs.rename_excl(parent.id(), n("d"), parent.id(), n("e"))
        .expect("rename");
    assert_eq!(fs.stat_dir(d.id()).expect("stat").id, before.id);
    assert_eq!(fs.list(d.id()).expect("list"), ["inner"]);
    assert!(fs.stat_at(d.id(), n("inner")).expect("stat").is_some());
    assert!(!w.fixture.exists(&r.join("d")));
    assert!(w.fixture.exists(&r.join("e/inner")));
}

fn the_exclusive_rename_never_replaces(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("src"), b"payload");
    w.fixture.file(&r.join("occupied-file"), b"other");
    w.fixture.dir(&r.join("occupied-dir"));
    w.fixture
        .symlink(&r.join("occupied-link"), &r.join("nowhere"));
    w.fixture.dir(&r.join("to"));
    let d = open(w, r);
    let to = d.open_at(n("to")).expect("open to");
    let fs = w.fs.as_ref();
    let id = fs.stat_at(d.id(), n("src")).expect("stat").expect("src").id;
    for dest in ["occupied-file", "occupied-dir", "occupied-link"] {
        let e = fs
            .rename_excl(d.id(), n("src"), d.id(), n(dest))
            .expect_err("occupied");
        assert_eq!(kind_of(&e), ErrorKind::AlreadyExists, "{dest}");
        assert!(w.fixture.exists(&r.join("src")), "{dest}: the source stays");
    }
    let e = fs
        .rename_excl(d.id(), n("gone"), to.id(), n("x"))
        .expect_err("no source");
    assert_eq!(kind_of(&e), ErrorKind::NotFound);
    fs.rename_excl(d.id(), n("src"), to.id(), n("moved"))
        .expect("rename into a fresh name");
    assert!(!w.fixture.exists(&r.join("src")));
    let moved = fs
        .stat_at(to.id(), n("moved"))
        .expect("stat")
        .expect("moved");
    assert_eq!(moved.id, id, "a rename keeps the inode");
}

fn creation_is_exclusive(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.symlink(&r.join("dangling"), &r.join("nowhere"));
    let d = open(w, r);
    let fs = w.fs.as_ref();
    fs.mkdir_at(d.id(), n("m"), 0o700).expect("mkdir");
    let st = fs.stat_at(d.id(), n("m")).expect("stat").expect("m");
    assert_eq!((st.kind, st.mode & 0o700), (FileKind::Dir, 0o700));
    let e = fs.mkdir_at(d.id(), n("m"), 0o700).expect_err("exists");
    assert_eq!(kind_of(&e), ErrorKind::AlreadyExists);
    fs.create_file_at(d.id(), n("record.json"), b"{}")
        .expect("create");
    assert_eq!(
        fs.read_file_at(d.id(), n("record.json"), 16).expect("read"),
        b"{}"
    );
    for taken in ["record.json", "m", "dangling"] {
        let e = fs
            .create_file_at(d.id(), n(taken), b"x")
            .expect_err("exists");
        assert_eq!(kind_of(&e), ErrorKind::AlreadyExists, "{taken}");
    }
    assert!(
        !w.fixture.exists(&r.join("nowhere")),
        "no symlink was followed"
    );
}

fn unlink_and_rmdir_report_their_kinds(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("f"), b"");
    w.fixture.file(&r.join("full/x"), b"");
    w.fixture.dir(&r.join("empty"));
    let d = open(w, r);
    let fs = w.fs.as_ref();
    let e = fs.unlink_at(d.id(), n("empty")).expect_err("a directory");
    assert_eq!(kind_of(&e), ErrorKind::IsADirectory);
    let e = fs.unlink_at(d.id(), n("missing")).expect_err("missing");
    assert_eq!(kind_of(&e), ErrorKind::NotFound);
    let e = fs.rmdir_at(d.id(), n("full")).expect_err("not empty");
    assert_eq!(kind_of(&e), ErrorKind::DirectoryNotEmpty);
    let e = fs.rmdir_at(d.id(), n("f")).expect_err("a file");
    assert_eq!(kind_of(&e), ErrorKind::NotADirectory);
    fs.unlink_at(d.id(), n("f")).expect("unlink");
    fs.rmdir_at(d.id(), n("empty")).expect("rmdir");
    assert!(!w.fixture.exists(&r.join("f")) && !w.fixture.exists(&r.join("empty")));
}

fn fchmod_lets_a_0500_directory_be_emptied(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("ro/f"), b"");
    w.fixture.set_mode(&r.join("ro"), 0o500);
    let d = open(w, r);
    let fs = w.fs.as_ref();
    let ro = d.open_at(n("ro")).expect("open a 0500 directory");
    let e = fs.unlink_at(ro.id(), n("f")).expect_err("no owner write");
    assert_eq!(kind_of(&e), ErrorKind::PermissionDenied);
    fs.add_owner_write_search(ro.id()).expect("fchmod");
    assert_eq!(fs.stat_dir(ro.id()).expect("stat").mode & 0o700, 0o700);
    fs.unlink_at(ro.id(), n("f")).expect("unlink after fchmod");
}

fn user_flags_block_and_clear(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("f"), b"");
    w.fixture.file(&r.join("d/g"), b"");
    w.fixture.symlink(&r.join("l"), &r.join("f"));
    let d = open(w, r);
    let fs = w.fs.as_ref();
    if !w.user_flags {
        let e = fs
            .clear_user_flags_at(d.id(), n("f"))
            .expect_err("no flags");
        assert_eq!(kind_of(&e), ErrorKind::Unsupported);
        return;
    }
    assert!(w.fixture.set_user_flags(&r.join("f"), UF_IMMUTABLE));
    assert!(w.fixture.set_user_flags(&r.join("d"), UF_APPEND));
    let st = fs.stat_at(d.id(), n("f")).expect("stat").expect("f");
    assert_eq!(st.flags & UF_IMMUTABLE, UF_IMMUTABLE);
    let e = fs.unlink_at(d.id(), n("f")).expect_err("uchg");
    assert_eq!(kind_of(&e), ErrorKind::PermissionDenied);
    let sub = d.open_at(n("d")).expect("open d");
    let e = fs
        .unlink_at(sub.id(), n("g"))
        .expect_err("uappnd directory");
    assert_eq!(kind_of(&e), ErrorKind::PermissionDenied);
    let e = fs
        .clear_user_flags_at(d.id(), n("l"))
        .expect_err("a symlink");
    assert_eq!(kind_of(&e), ErrorKind::InvalidInput);
    fs.clear_user_flags_at(d.id(), n("f")).expect("clear f");
    fs.clear_user_flags_at(d.id(), n("d")).expect("clear d");
    assert_eq!(
        fs.stat_at(d.id(), n("f")).expect("stat").expect("f").flags & (UF_IMMUTABLE | UF_APPEND),
        0
    );
    fs.unlink_at(d.id(), n("f")).expect("unlink after clearing");
    fs.unlink_at(sub.id(), n("g"))
        .expect("unlink inside after clearing");
}

fn directories_flush(w: &FsUnderTest) {
    w.fixture.dir(&w.root.join("item"));
    let d = open(w, &w.root);
    let item = d.open_at(n("item")).expect("open item");
    w.fs.sync_dir(d.id()).expect("flush the parent");
    w.fs.sync_dir(item.id()).expect("flush item/");
}

fn the_walk_is_stable_and_sees_every_change(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("job/a.txt"), b"a");
    w.fixture.file(&r.join("job/sub/b.txt"), b"b");
    w.fixture
        .symlink(&r.join("job/link"), Path::new("../outside"));
    let fs = w.fs.as_ref();
    let mounts = MountTable::new(Vec::new(), w.mount_ids);
    let parent = open(w, r);
    let job = r.join("job");
    let first = walk(fs, &parent, &job, &mounts).expect("walk");
    let rels: Vec<&Path> = first.entries.iter().map(|e| e.rel.as_path()).collect();
    assert_eq!(
        rels,
        [
            Path::new(""),
            Path::new("a.txt"),
            Path::new("link"),
            Path::new("sub"),
            Path::new("sub/b.txt"),
        ]
    );
    assert_eq!(
        first
            .get(Path::new("link"))
            .and_then(|e| e.link_target.clone()),
        Some("../outside".into())
    );
    let again = walk(fs, &parent, &job, &mounts).expect("walk again");
    assert!(
        diff(&first, &again, false).is_empty(),
        "an unchanged tree walks alike"
    );
    w.fixture.modify(&r.join("job/sub/b.txt"), b"bb");
    w.fixture.file(&r.join("job/new"), b"");
    let changed = walk(fs, &parent, &job, &mounts).expect("walk changed");
    let d = diff(&first, &changed, false);
    assert!(d.contains(&WalkDiff::Added(PathBuf::from("new"))), "{d:?}");
    assert!(
        d.contains(&WalkDiff::Changed {
            rel: PathBuf::from("sub/b.txt"),
            field: "size"
        }),
        "{d:?}"
    );
    let unreadable = MountTable::unreadable(w.mount_ids);
    let e = walk(fs, &parent, &job, &unreadable).expect_err("no mount table");
    assert_eq!(e.code, crate::ErrorCode::DenyList);
    let single = walk(fs, &open(w, &job), &job.join("a.txt"), &unreadable)
        .expect("a single file needs no mount table");
    assert_eq!(single.entries.len(), 1);
}

fn file_digest_is_content_bound_and_rejects_non_regular_files(w: &FsUnderTest) {
    let r = &w.root;
    w.fixture.file(&r.join("a.txt"), b"alpha");
    w.fixture.file(&r.join("b.txt"), b"alpha");
    w.fixture.file(&r.join("c.txt"), b"bravo");
    w.fixture.dir(&r.join("sub"));
    w.fixture.symlink(&r.join("link"), &r.join("a.txt"));
    let d = open(w, r);
    let fs = w.fs.as_ref();
    let da = fs.file_digest(d.id(), n("a.txt")).expect("digest a");
    let db = fs.file_digest(d.id(), n("b.txt")).expect("digest b");
    let dc = fs.file_digest(d.id(), n("c.txt")).expect("digest c");
    assert_eq!(da, db, "identical content yields identical digest");
    assert_ne!(
        da, dc,
        "different content of equal length yields distinct digest"
    );
    w.fixture.modify(&r.join("a.txt"), b"alphb");
    let da2 = fs
        .file_digest(d.id(), n("a.txt"))
        .expect("digest modified a");
    assert_ne!(da, da2, "in-place same-length edit changes digest");
    let e = fs
        .file_digest(d.id(), n("link"))
        .expect_err("symlink refused");
    assert_eq!(kind_of(&e), ErrorKind::InvalidData);
    let e = fs.file_digest(d.id(), n("sub")).expect_err("dir refused");
    assert_eq!(kind_of(&e), ErrorKind::InvalidData);
    let e = fs
        .file_digest(d.id(), n("missing"))
        .expect_err("missing refused");
    assert_eq!(kind_of(&e), ErrorKind::NotFound);
    w.fixture.file(&r.join("secret.txt"), b"hidden");
    w.fixture.set_mode(&r.join("secret.txt"), 0o000);
    let e = fs
        .file_digest(d.id(), n("secret.txt"))
        .expect_err("unreadable file refused");
    assert_eq!(kind_of(&e), ErrorKind::PermissionDenied);
    w.fixture.set_mode(&r.join("secret.txt"), 0o644);
}
