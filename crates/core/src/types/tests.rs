use std::path::{Path, PathBuf};

use proptest::prelude::*;

use super::*;
use crate::fakes::{FakeFs, FakeGit, FakeRepo};
use crate::ports::FsPort;

fn world() -> (FakeFs, FakeGit) {
    world_on(FakeFs::new())
}

/// [`world`] on a case-insensitive, case-preserving filesystem.
fn ci_world() -> (FakeFs, FakeGit) {
    world_on(FakeFs::case_insensitive())
}

fn world_on(fs: FakeFs) -> (FakeFs, FakeGit) {
    fs.dir("/w/real")
        .file("/w/real/f.txt")
        .symlink("/w/link", "/w/real")
        .symlink("/w/flink", "/w/real/f.txt")
        .dir("/r/x/.git")
        .dir("/r/x/src")
        .dir("/r/x-fix/sub")
        .symlink("/w/wt", "/r/x-fix");
    let git = FakeGit::new();
    git.repo(FakeRepo {
        common_dir: "/r/x/.git".into(),
        worktrees: vec!["/r/x".into(), "/r/x-fix".into()],
        remotes: [
            ("origin".to_owned(), "https://github.com/o/x.git".to_owned()),
            (
                "tok".to_owned(),
                "https://user:ghp_SECRET@github.com/o/x.git".to_owned(),
            ),
        ]
        .into(),
        refs: [
            "refs/heads/fix".to_owned(),
            "refs/remotes/origin/fix".to_owned(),
        ]
        .into(),
    });
    (fs, git)
}

fn canon(key: &str, raw: &RawLocator) -> Result<Locator, BrotError> {
    canon_in(world, key, raw)
}

fn canon_ci(key: &str, raw: &RawLocator) -> Result<Locator, BrotError> {
    canon_in(ci_world, key, raw)
}

fn canon_in(
    make: fn() -> (FakeFs, FakeGit),
    key: &str,
    raw: &RawLocator,
) -> Result<Locator, BrotError> {
    let (fs, git) = make();
    let ports = Ports { fs: &fs, git: &git };
    builtin_registry().get(key)?.canonicalize(raw, &ports)
}

fn field(loc: &Locator, k: &str) -> String {
    loc.fields.get(k).cloned().unwrap_or_default()
}

/// Feed a canonical locator back in as raw input.
fn reraw(loc: &Locator) -> RawLocator {
    let mut raw = RawLocator::new("", "/");
    match loc.type_key {
        "file" | "directory" | "worktree" => raw.input = field(loc, "path"),
        "branch" => {
            raw.input = field(loc, "ref");
            raw.repo = Some(PathBuf::from(field(loc, "repo")));
            raw.remote = loc.fields.get("remote").cloned();
        }
        "pr" => raw.input = field(loc, "url"),
        "custom" => {
            raw.input = field(loc, "value");
            raw.subtype = loc.subtype.clone();
        }
        _ => raw.input = loc.display().to_owned(),
    }
    raw
}

/// Contract C1: deterministic and idempotent.
fn assert_idempotent(key: &str, raw: &RawLocator) -> Result<(), TestCaseError> {
    assert_idempotent_in(world, key, raw)
}

fn assert_idempotent_in(
    make: fn() -> (FakeFs, FakeGit),
    key: &str,
    raw: &RawLocator,
) -> Result<(), TestCaseError> {
    let canon = |key: &str, raw: &RawLocator| canon_in(make, key, raw);
    let Ok(first) = canon(key, raw) else {
        return Ok(());
    };
    prop_assert_eq!(&canon(key, raw).expect("deterministic"), &first);
    let again = canon(key, &reraw(&first));
    prop_assert_eq!(again.as_ref().ok(), Some(&first), "raw: {:?}", raw);
    let prefix = format!("{key}:");
    prop_assert!(first.key.starts_with(&prefix));
    Ok(())
}

fn segment() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("w".to_owned()),
        Just("real".to_owned()),
        Just("link".to_owned()),
        Just("flink".to_owned()),
        Just("f.txt".to_owned()),
        Just("new".to_owned()),
        Just("..".to_owned()),
        Just(".".to_owned()),
        Just("r".to_owned()),
        Just("x".to_owned()),
        Just("x-fix".to_owned()),
        Just("wt".to_owned()),
        Just("sub".to_owned()),
        Just("F.TXT".to_owned()),
        Just("Real".to_owned()),
        Just("LINK".to_owned()),
        "[a-z é]{1,6}",
    ]
}

fn path_input() -> impl Strategy<Value = String> {
    (
        any::<bool>(),
        prop::collection::vec(segment(), 1..7),
        any::<bool>(),
    )
        .prop_map(|(abs, segs, trailing)| {
            let mut s = segs.join("/");
            if abs {
                s.insert(0, '/');
            }
            if trailing {
                s.push('/');
            }
            s
        })
}

proptest! {
    /// P02-TS02 (contract C1) for `file` and `directory`.
    #[test]
    fn path_types_are_idempotent(input in path_input(), dir in any::<bool>()) {
        let key = if dir { "directory" } else { "file" };
        assert_idempotent(key, &RawLocator::new(input, "/w"))?;
    }

    /// P02-TS02 (contract C1) for `file` and `directory` on a
    /// case-insensitive volume, and FR-OBJ-8: a case variant of an existing
    /// path canonicalizes to the same locator as its stored spelling.
    #[test]
    fn path_types_fold_case_on_case_insensitive_volumes(
        input in path_input(),
        dir in any::<bool>(),
        flips in any::<u64>(),
    ) {
        let key = if dir { "directory" } else { "file" };
        let raw = RawLocator::new(input.clone(), "/w");
        assert_idempotent_in(ci_world, key, &raw)?;
        let Ok(first) = canon_ci(key, &raw) else {
            return Ok(());
        };
        let (fs, _) = ci_world();
        if fs.lstat(Path::new(&field(&first, "path"))).ok().flatten().is_none() {
            return Ok(());
        }
        let flipped: String = input
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if flips >> (i % 64) & 1 == 1 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        let variant = canon_ci(key, &RawLocator::new(flipped.clone(), "/w"));
        prop_assert_eq!(variant.ok(), Some(first), "{} vs {}", input, flipped);
    }

    /// P02-TS02 (contract C1) for `worktree`.
    #[test]
    fn worktrees_are_idempotent(input in path_input()) {
        assert_idempotent("worktree", &RawLocator::new(input, "/r"))?;
    }

    /// P02-TS02 (contract C1) for `branch`, local and remote.
    #[test]
    fn branches_are_idempotent(
        name in "(refs/heads/)?[a-z][a-z0-9/_.-]{0,12}",
        repo in prop_oneof![Just("/r/x"), Just("/r/x/src"), Just("x-fix/sub"), Just("/w/wt"), Just("/nope")],
        remote in prop::option::of(prop_oneof![Just("origin"), Just("tok"), Just("gone")]),
    ) {
        let mut raw = RawLocator::new(name, "/r");
        raw.repo = Some(repo.into());
        raw.remote = remote.map(str::to_owned);
        assert_idempotent("branch", &raw)?;
    }

    /// Stripping credentials is idempotent and removes the userinfo, token
    /// included, from a scheme URL; an scp-like URL is left as it is.
    #[test]
    fn credential_stripping_is_idempotent(
        scheme in "(https?|ssh|git)://",
        user in prop::option::of("[a-z%0-9]{1,6}"),
        token in prop::option::of("[a-zA-Z%0-9_@]{0,8}"),
        host in "([a-z0-9.-]{1,8}|\\[[0-9a-f:]{2,8}\\])(:[0-9]{1,4})?",
        path in "(/[a-z0-9@._-]{0,6}){0,3}",
        scp in any::<bool>(),
    ) {
        let url = if scp {
            let login = user.map(|u| format!("{u}@")).unwrap_or_default();
            format!("{login}{host}:{}", path.trim_start_matches('/'))
        } else {
            let userinfo = match (user, token) {
                (None, None) => String::new(),
                (u, None) => format!("{}@", u.unwrap_or_default()),
                (u, Some(t)) => format!("{}:SECRET{t}@", u.unwrap_or_default()),
            };
            format!("{scheme}{userinfo}{host}{path}")
        };
        let once = git::strip_credentials(&url);
        prop_assert_eq!(git::strip_credentials(&once), once.clone());
        if scp {
            prop_assert_eq!(&once, &url);
        } else {
            prop_assert!(!once.contains("SECRET"), "{url} -> {once}");
            let authority = once.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
            prop_assert!(!authority.contains('@'), "{url} -> {once}");
        }
    }

    /// P02-TS02 (contract C1) for `pr`.
    #[test]
    fn prs_are_idempotent(
        scheme in "(h|H)(t|T)(t|T)(p|P)(s|S)?://",
        host in "[A-Za-z][A-Za-z0-9.-]{0,10}",
        owner in "[A-Za-z0-9_-]{1,8}",
        repo in "[A-Za-z0-9_.-]{1,8}",
        n in "0{0,2}[1-9][0-9]{0,4}",
        tail in "(/files|/commits/[a-f0-9]{4})?/?(\\?[a-z=&]{0,6})?(#[a-z-]{0,6})?",
    ) {
        let input = format!("{scheme}{host}/{owner}/{repo}/pull/{n}{tail}");
        let loc = canon("pr", &RawLocator::new(input.clone(), "/")).expect("valid PR URL");
        prop_assert!(!loc.key.contains(['?', '#']));
        assert_idempotent("pr", &RawLocator::new(input, "/"))?;
    }

    /// P02-TS02 (contract C1) for `cloud`.
    #[test]
    fn clouds_are_idempotent(
        parts in prop::collection::vec("[a-z0-9.-]{1,8}", 4),
        id in "[a-zA-Z0-9_/-]{1,12}",
    ) {
        let input = format!("{}/{id}", parts.join("/"));
        assert_idempotent("cloud", &RawLocator::new(input, "/"))?;
    }

    /// P02-TS02 (contract C1) for `custom`.
    #[test]
    fn customs_are_idempotent(subtype in "[a-z-]{1,8}", value in ".{1,20}") {
        let mut raw = RawLocator::new(value, "/");
        raw.subtype = Some(subtype);
        assert_idempotent("custom", &raw)?;
    }
}

#[test]
fn path_keeps_a_final_symlink_and_resolves_parents() {
    let key = |input: &str| canon("file", &RawLocator::new(input, "/w")).unwrap().key;
    assert_eq!(key("/w/flink"), "file:/w/flink");
    assert_eq!(key("link/f.txt"), "file:/w/real/f.txt");
    assert_eq!(key("/w/link/../real/./f.txt"), "file:/w/real/f.txt");
    assert_eq!(key("new/deeper/out.csv"), "file:/w/new/deeper/out.csv");
    assert_eq!(key("/w/link/new/../out.csv"), "file:/w/real/out.csv");
    assert_eq!(key("missing/../link/r"), "file:/w/real/r");
    assert_eq!(
        canon("directory", &RawLocator::new("/w/real/", "/"))
            .unwrap()
            .key,
        "directory:/w/real"
    );
    assert_eq!(
        canon("file", &RawLocator::new("", "/w")).unwrap_err().code,
        ErrorCode::Usage
    );
}

#[test]
fn final_component_takes_its_stored_case() {
    let key = |k: &str, input: &str| canon_ci(k, &RawLocator::new(input, "/w")).unwrap().key;
    assert_eq!(key("file", "real/F.TXT"), "file:/w/real/f.txt");
    assert_eq!(key("file", "/W/REAL/F.Txt"), "file:/w/real/f.txt");
    assert_eq!(key("file", "/w/FLINK"), "file:/w/flink");
    assert_eq!(key("file", "LINK/F.TXT"), "file:/w/real/f.txt");
    assert_eq!(key("directory", "/w/REAL/"), "directory:/w/real");
    assert_eq!(key("file", "/w/REAL/New.txt"), "file:/w/real/New.txt");

    // Case-sensitive: `F.TXT` is another, missing file and keeps its case.
    assert_eq!(
        canon("file", &RawLocator::new("/w/real/F.TXT", "/"))
            .unwrap()
            .key,
        "file:/w/real/F.TXT"
    );

    // The entry is found by identity, so the volume's own folding rules
    // apply, not `to_lowercase`: `ß` folds to `ss`, and NFD matches NFC.
    let fs = FakeFs::case_insensitive();
    fs.file("/d/straße.txt")
        .file("/d/caf\u{e9}.txt")
        .file("/d/a.txt")
        .hard_link("/d/b.txt", "/d/a.txt");
    let git = FakeGit::new();
    let ports = Ports { fs: &fs, git: &git };
    let reg = builtin_registry();
    let file = |input: &str| {
        reg.get("file")
            .unwrap()
            .canonicalize(&RawLocator::new(input, "/"), &ports)
            .unwrap()
            .key
    };
    assert_eq!(file("/d/STRASSE.TXT"), "file:/d/straße.txt");
    assert_eq!(file("/d/cafe\u{301}.txt"), "file:/d/caf\u{e9}.txt");
    // Hard links: two entries share the inode, so the typed name is kept.
    assert_eq!(file("/d/A.TXT"), "file:/d/A.TXT");
    assert_eq!(file("/d/a.txt"), "file:/d/a.txt");
    assert_eq!(file("/d/b.txt"), "file:/d/b.txt");
}

#[test]
fn case_insensitive_fake_keeps_one_entry_per_name() {
    let fs = FakeFs::case_insensitive();
    fs.file("/d/a.txt").file("/D/A.TXT");
    let names: Vec<_> = fs
        .dir_entries(Path::new("/d"))
        .unwrap()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(names, ["a.txt"]);
    assert_eq!(
        fs.file_id(Path::new("/d/A.TXT")).unwrap(),
        fs.file_id(Path::new("/d/a.txt")).unwrap()
    );
    fs.remove("/D/A.Txt");
    assert_eq!(fs.lstat(Path::new("/d/a.txt")).unwrap(), None);
}

#[test]
fn unsearchable_parent_keeps_the_typed_name() {
    let (fs, git) = ci_world();
    fs.unsearchable("/w/real");
    let ports = Ports { fs: &fs, git: &git };
    let reg = builtin_registry();
    let file = reg.get("file").unwrap();
    for input in ["/w/real/F.TXT", "/w/real/f.txt"] {
        let loc = file
            .canonicalize(&RawLocator::new(input, "/"), &ports)
            .unwrap();
        assert_eq!(loc.key, format!("file:{input}"));
    }
}

#[test]
fn unreadable_parent_keeps_the_typed_name() {
    let (fs, git) = ci_world();
    fs.unreadable("/w/real");
    let ports = Ports { fs: &fs, git: &git };
    let loc = builtin_registry()
        .get("file")
        .unwrap()
        .canonicalize(&RawLocator::new("/w/real/F.TXT", "/"), &ports)
        .unwrap();
    assert_eq!(loc.key, "file:/w/real/F.TXT");
}

#[test]
fn only_relative_paths_need_the_cwd() {
    let raw = |input: &str| RawLocator::with_cwd(input, None);
    for (key, input) in [("file", "f.txt"), ("directory", "."), ("worktree", "sub")] {
        let e = canon(key, &raw(input)).unwrap_err();
        assert_eq!(e.code, ErrorCode::Io, "{key}");
        assert_eq!(e.message, "the current directory cannot be read");
    }
    let mut branch = raw("fix");
    assert_eq!(canon("branch", &branch).unwrap_err().code, ErrorCode::Io);
    branch.repo = Some("x".into());
    assert_eq!(canon("branch", &branch).unwrap_err().code, ErrorCode::Io);
    branch.repo = Some("/r/x".into());
    assert_eq!(
        canon("branch", &branch).unwrap().key,
        "branch:/r/x/.git#refs/heads/fix"
    );
    assert_eq!(
        canon("file", &raw("/w/real/f.txt")).unwrap().key,
        "file:/w/real/f.txt"
    );
    assert_eq!(
        canon("worktree", &raw("/r/x-fix")).unwrap().key,
        "worktree:/r/x-fix?repo=/r/x/.git"
    );
    assert!(canon("pr", &raw("https://github.com/o/x/pull/1")).is_ok());
}

#[test]
fn worktree_and_branch_keys_match_design_section_2() {
    let wt = canon("worktree", &RawLocator::new("/w/wt/sub", "/")).unwrap();
    assert_eq!(wt.key, "worktree:/r/x-fix?repo=/r/x/.git");
    assert_eq!(wt.display(), "/r/x-fix?repo=/r/x/.git");

    let mut raw = RawLocator::new("fix", "/r/x/src");
    assert_eq!(
        canon("branch", &raw).unwrap().key,
        "branch:/r/x/.git#refs/heads/fix"
    );
    raw.remote = Some("origin".into());
    assert_eq!(
        canon("branch", &raw).unwrap().key,
        "branch:/r/x/.git#refs/heads/fix@origin=https://github.com/o/x.git"
    );
    raw.remote = Some("nope".into());
    assert_eq!(
        canon("branch", &raw).unwrap_err().code,
        ErrorCode::ExternalTool
    );
    let outside = RawLocator::new("fix", "/w");
    assert_eq!(
        canon("branch", &outside).unwrap_err().code,
        ErrorCode::ExternalTool
    );
    let missing = RawLocator::new("/nope", "/");
    assert_eq!(
        canon("worktree", &missing).unwrap_err().code,
        ErrorCode::Usage
    );
}

#[test]
fn remote_url_credentials_are_stripped() {
    for (input, want) in [
        (
            "https://user:ghp_SECRET@github.com/o/x.git",
            "https://github.com/o/x.git",
        ),
        (
            "https://ghp_SECRET@github.com/o/x.git",
            "https://github.com/o/x.git",
        ),
        (
            "http://u:p%40ss@example.com:8080/o/x.git",
            "http://example.com:8080/o/x.git",
        ),
        (
            "https://u:pw@[::1]:8443/o/x.git",
            "https://[::1]:8443/o/x.git",
        ),
        ("https://[fe80::1]/o/x.git", "https://[fe80::1]/o/x.git"),
        (
            "ssh://git@github.com:22/o/x.git",
            "ssh://github.com:22/o/x.git",
        ),
        ("git://u:tok@host/x", "git://host/x"),
        ("https://u:tok@host", "https://host"),
        ("https://u:tok@host?x=1", "https://host?x=1"),
        (
            "https://github.com/o/x@v.git",
            "https://github.com/o/x@v.git",
        ),
        ("https://github.com/o/x.git", "https://github.com/o/x.git"),
        ("file:///srv/git/x.git", "file:///srv/git/x.git"),
        ("/srv/git/x.git", "/srv/git/x.git"),
        ("../x.git", "../x.git"),
        ("/srv/a@b:c/x.git", "/srv/a@b:c/x.git"),
        ("git@github.com:o/x.git", "git@github.com:o/x.git"),
        ("github.com:o/x.git", "github.com:o/x.git"),
        ("git@github.com:o/x@v.git", "git@github.com:o/x@v.git"),
        (
            "git:SECRET@github.com:o/x.git",
            "git:SECRET@github.com:o/x.git",
        ),
        ("host:path@x", "host:path@x"),
        ("host:repo@x:y", "host:repo@x:y"),
    ] {
        assert_eq!(git::strip_credentials(input), want, "{input}");
    }
}

#[test]
fn remote_branch_key_carries_no_token() {
    let mut raw = RawLocator::new("fix", "/r/x");
    raw.remote = Some("tok".into());
    let loc = canon("branch", &raw).unwrap();
    assert_eq!(
        loc.key,
        "branch:/r/x/.git#refs/heads/fix@tok=https://github.com/o/x.git"
    );
    assert_eq!(field(&loc, "url"), "https://github.com/o/x.git");
    assert!(!format!("{loc:?}").contains("SECRET"));

    let (fs, _) = world();
    let git = FakeGit::new();
    git.repo(FakeRepo {
        common_dir: "/r/x/.git".into(),
        worktrees: vec!["/r/x".into()],
        remotes: [(
            "tok".to_owned(),
            "https://user:ghp_ROTATED@github.com/o/x.git".to_owned(),
        )]
        .into(),
        ..FakeRepo::default()
    });
    let ports = Ports { fs: &fs, git: &git };
    let rotated = builtin_registry()
        .get("branch")
        .unwrap()
        .canonicalize(&raw, &ports)
        .unwrap();
    assert_eq!(rotated.key, loc.key);
}

#[test]
fn pr_cloud_and_custom_keys() {
    let pr = |s: &str| canon("pr", &RawLocator::new(s, "/")).map(|l| l.key);
    assert_eq!(
        pr("HTTP://GitHub.com/o/x/pull/012/files?w=1#top").unwrap(),
        "pr:https://github.com/o/x/pull/12"
    );
    for bad in [
        "github.com/o/x/pull/1",
        "https://github.com/o/x/issues/1",
        "https://github.com/o/x/pull/0",
        "https://u@github.com/o/x/pull/1",
        "https://github.com/o/x/pull/",
    ] {
        assert_eq!(pr(bad).unwrap_err().code, ErrorCode::Usage, "{bad}");
    }

    let cloud = canon(
        "cloud",
        &RawLocator::new("gcp/my-proj/us-central1/run.service/api", "/"),
    )
    .unwrap();
    assert_eq!(cloud.key, "cloud:gcp/my-proj/us-central1/run.service/api");
    assert_eq!(field(&cloud, "resource_type"), "run.service");
    assert!(canon("cloud", &RawLocator::new("gcp//r/t/id", "/")).is_err());
    assert!(canon("cloud", &RawLocator::new("gcp/a/r/t", "/")).is_err());

    let mut raw = RawLocator::new("vol_123", "/");
    assert_eq!(canon("custom", &raw).unwrap_err().code, ErrorCode::Usage);
    raw.subtype = Some("fly-volume".into());
    let custom = canon("custom", &raw).unwrap();
    assert_eq!(custom.key, "custom:fly-volume/vol_123");
    assert_eq!(custom.subtype.as_deref(), Some("fly-volume"));
}

#[test]
fn locate_reports_existence() {
    let (fs, git) = world();
    let ports = Ports { fs: &fs, git: &git };
    let reg = builtin_registry();
    let loc = |key: &str, raw: RawLocator| {
        let t = reg.get(key).unwrap();
        t.locate(&t.canonicalize(&raw, &ports).unwrap(), &ports)
            .unwrap()
    };
    assert_eq!(
        loc("file", RawLocator::new("/w/flink", "/")),
        Existence::Exists
    );
    assert_eq!(loc("file", RawLocator::new("/w/new", "/")), Existence::Gone);
    assert_eq!(
        loc("worktree", RawLocator::new("/r/x-fix", "/")),
        Existence::Exists
    );
    assert_eq!(
        loc("branch", RawLocator::new("fix", "/r/x")),
        Existence::Exists
    );
    assert_eq!(
        loc("branch", RawLocator::new("other", "/r/x")),
        Existence::Gone
    );
    let mut remote = RawLocator::new("other", "/r/x");
    remote.remote = Some("origin".into());
    assert!(matches!(loc("branch", remote), Existence::Unknown(_)));
    assert!(matches!(
        loc("pr", RawLocator::new("https://github.com/o/x/pull/1", "/")),
        Existence::Unknown(_)
    ));
}

#[test]
fn deleted_repo_takes_local_branches_not_remote_ones() {
    let (fs, git) = world();
    let ports = Ports { fs: &fs, git: &git };
    let reg = builtin_registry();
    let branch = reg.get("branch").unwrap();
    let local = branch
        .canonicalize(&RawLocator::new("fix", "/r/x"), &ports)
        .unwrap();
    let mut raw = RawLocator::new("fix", "/r/x");
    raw.remote = Some("origin".into());
    let remote = branch.canonicalize(&raw, &ports).unwrap();
    assert_eq!(branch.locate(&local, &ports).unwrap(), Existence::Exists);

    fs.remove("/r/x/.git");
    assert_eq!(branch.locate(&local, &ports).unwrap(), Existence::Gone);
    // The branch may still exist on the server.
    assert_eq!(
        branch.locate(&remote, &ports).unwrap(),
        Existence::Unknown("the local clone is gone; checking the remote needs the network".into())
    );
}

#[test]
fn registry_knows_every_builtin_and_its_conditions() {
    let reg = builtin_registry();
    assert_eq!(
        reg.keys(),
        [
            "branch",
            "cloud",
            "custom",
            "directory",
            "file",
            "pr",
            "worktree"
        ]
    );
    assert_eq!(
        reg.get("nope").err().map(|e| e.code),
        Some(ErrorCode::Usage)
    );
    assert_eq!(
        reg.get("pr").unwrap().conditions(),
        [ConditionKind::PrMergedOrClosed]
    );
    assert!(reg.get("custom").unwrap().conditions().is_empty());
}
