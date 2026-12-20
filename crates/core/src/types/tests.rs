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

    /// P02-TS02 (contract C1) for `pr`, including ports, IPv6, and frozen
    /// migration v14 parity (n8).
    #[test]
    fn prs_are_idempotent(
        scheme in "(h|H)(t|T)(t|T)(p|P)(s|S)?://",
        host in prop_oneof![
            Just("www.github.com".to_owned()),
            Just("WWW.GitHub.COM".to_owned()),
            Just("[::1]".to_owned()),
            Just("[2001:DB8::1]".to_owned()),
            "[A-Za-z][A-Za-z0-9.-]{0,10}",
        ],
        port in prop_oneof![
            Just(String::new()),
            Just(":80".to_owned()),
            Just(":443".to_owned()),
            Just(":00443".to_owned()),
            (1_u16..=65535_u16).prop_map(|p| format!(":{p}")),
        ],
        owner in "[A-Za-z0-9_-]{1,8}",
        repo in "[A-Za-z0-9_.-]{1,8}",
        n in "0{0,2}[1-9][0-9]{0,4}",
        tail in "(/files|/commits/[a-f0-9]{4})?/?(\\?[a-z=&]{0,6})?(#[a-z-]{0,6})?",
    ) {
        let input = format!("{scheme}{host}{port}/{owner}/{repo}/pull/{n}{tail}");
        let loc = canon("pr", &RawLocator::new(input.clone(), "/")).expect("valid PR URL");
        prop_assert!(!loc.key.contains(['?', '#']));
        assert_idempotent("pr", &RawLocator::new(input.clone(), "/"))?;
        let live = crate::types::canonical_pr_url(&input).ok();
        let frozen = crate::dbio::canonical_pr_url_v14(&input);
        prop_assert_eq!(live, frozen);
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

/// P14-T05: a branch name must be a valid git ref name once it is a full
/// ref (`git check-ref-format` rules). Every answer below is what
/// `git check-ref-format` 2.54 says of the full ref.
#[test]
fn branch_names_follow_git_check_ref_format() {
    let in_repo = |name: &str| {
        let mut raw = RawLocator::new(name, "/r");
        raw.repo = Some("/r/x".into());
        canon("branch", &raw)
    };
    for good in [
        "topic",
        "feature/x-1",
        "a#b",
        "a@b",
        "-x",
        "@",
        "HEAD",
        "\u{fc}",
        "refs/tags/v1",
        "refs/heads/topic",
    ] {
        assert!(in_repo(good).is_ok(), "{good}");
    }
    for bad in [
        "refs/heads//r/.git#refs/heads/topic",
        "a:b",
        "refs/heads/a:b",
        ".hidden",
        "a/.b",
        "a.lock",
        "a.lock/b",
        "a.b.lock",
        "a..b",
        "a~1",
        "a^",
        "a?",
        "a*",
        "a[b",
        "a/",
        "a.",
        "a/b.",
        "a@{1}",
        "a\\b",
        "a\u{7f}b",
        "a\u{1}b",
        ".",
        "a/./b",
        "refs/",
        "refs/heads/",
    ] {
        let e = in_repo(bad).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{bad}");
        assert!(
            e.message.contains("not a valid git ref name"),
            "{bad}: {e:?}"
        );
    }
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
    // D1: absence is proven only inside an existing directory.
    for key in ["file", "directory"] {
        assert_eq!(
            loc(key, RawLocator::new("/w/unmounted/x", "/")),
            Existence::Unknown("the containing directory /w/unmounted is missing".into()),
            "{key}"
        );
    }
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
    assert_eq!(
        branch.locate(&local, &ports).unwrap(),
        Existence::Unknown("the repository /r/x/.git is missing".into()),
        "a missing repository proves nothing (D1)"
    );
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

// ---- P03: evaluate (T01), the evaluation contract (TS03), references (T07)

mod evaluate {
    use std::ffi::OsString;
    use std::io;

    use super::*;
    use crate::fakes::FakeForge;
    use crate::ports::{EvalPorts, FileKind, ForgePort, GitPort, PrState};

    const PR: &str = "https://github.com/o/x/pull/12";

    fn merge_world() -> (FakeFs, FakeGit) {
        let fs = FakeFs::new();
        fs.dir("/r/x/.git").dir("/r/x/src").file("/r/x/src/a.rs");
        let git = FakeGit::new();
        git.repo(FakeRepo {
            common_dir: "/r/x/.git".into(),
            worktrees: vec!["/r/x".into()],
            remotes: BTreeMap::new(),
            refs: [
                "refs/heads/main".to_owned(),
                "refs/heads/feat".to_owned(),
                "refs/heads/wip".to_owned(),
                "refs/remotes/origin/main".to_owned(),
            ]
            .into(),
        });
        git.merged("refs/heads/feat", "refs/heads/main");
        (fs, git)
    }

    fn eval(
        key: &str,
        kind: ConditionKind,
        reference: &str,
        fs: &dyn FsPort,
        git: &dyn GitPort,
        forge: &dyn ForgePort,
    ) -> Tri {
        let reg = builtin_registry();
        let t = reg.get(key).unwrap();
        evaluate_declared(
            t,
            &Condition { kind, reference },
            &EvalPorts {
                local: Ports { fs, git },
                forge,
            },
        )
    }

    /// A reference in the pre-tip form: no recorded tip, old evaluation.
    fn merged_ref(r: &str, base: &str) -> String {
        BranchMergedRef {
            repo: "/r/x/.git".to_owned(),
            reference: r.to_owned(),
            base: base.to_owned(),
            tip: None,
            contained_at_add: false,
        }
        .to_text()
    }

    /// A reference that recorded `tip` and whether it was contained.
    fn tipped_ref(r: &str, base: &str, tip: &str, contained: bool) -> String {
        BranchMergedRef {
            repo: "/r/x/.git".to_owned(),
            reference: r.to_owned(),
            base: base.to_owned(),
            tip: Some(tip.to_owned()),
            contained_at_add: contained,
        }
        .to_text()
    }

    #[test]
    fn path_absent_follows_lstat() {
        let (fs, git) = merge_world();
        let forge = FakeForge::new();
        for key in ["file", "directory", "worktree"] {
            let e = |p| eval(key, ConditionKind::PathAbsent, p, &fs, &git, &forge);
            assert_eq!(e("/r/x/src/a.rs"), Tri::False, "{key} present");
            assert_eq!(e("/r/x/src"), Tri::False, "{key} dir present");
            assert_eq!(e("/r/x/src/gone.rs"), Tri::True, "{key} absent");
            assert_eq!(
                e("/nowhere/at/all"),
                Tri::Unknown("the containing directory /nowhere/at is missing".into()),
                "{key} parent absent"
            );
        }
    }

    /// D1 reproduction: the directory holding the path is moved aside,
    /// then returns. Absence is not proven meanwhile.
    #[test]
    fn path_absent_is_unknown_while_the_directory_is_away() {
        let (fs, git) = merge_world();
        let forge = FakeForge::new();
        let e = || {
            eval(
                "file",
                ConditionKind::PathAbsent,
                "/r/x/src/a.rs",
                &fs,
                &git,
                &forge,
            )
        };
        assert_eq!(e(), Tri::False);
        fs.remove("/r/x/src");
        assert_eq!(
            e(),
            Tri::Unknown("the containing directory /r/x/src is missing".into())
        );
        fs.file("/r/x/src/a.rs");
        assert_eq!(e(), Tri::False, "the file came back with its directory");
        fs.remove("/r/x/src/a.rs");
        assert_eq!(e(), Tri::True);
    }

    #[test]
    fn branch_merged_uses_local_ancestry() {
        let (fs, git) = merge_world();
        let forge = FakeForge::new();
        let e = |r: &str| eval("branch", ConditionKind::BranchMerged, r, &fs, &git, &forge);
        assert_eq!(
            e(&merged_ref("refs/heads/feat", "refs/heads/main")),
            Tri::True
        );
        assert_eq!(
            e(&merged_ref("refs/heads/wip", "refs/heads/main")),
            Tri::False
        );
        assert!(matches!(
            e(&merged_ref("refs/heads/deleted", "refs/heads/main")),
            Tri::Unknown(r) if r.contains("no longer exists")
        ));
        assert!(matches!(e("garbage"), Tri::Unknown(_)));
        fs.remove("/r/x/.git");
        assert!(matches!(
            e(&merged_ref("refs/heads/feat", "refs/heads/main")),
            Tri::Unknown(r) if r.contains("/r/x/.git")
        ));
        assert!(forge.calls().is_empty(), "branch-merged is local only");
    }

    #[test]
    fn pr_merged_or_closed_asks_the_forge() {
        let (fs, git) = merge_world();
        let forge = FakeForge::new();
        let other = "https://github.com/o/x/pull/13";
        let closed = "https://github.com/o/x/pull/14";
        forge
            .pr(PR, PrState::Merged)
            .pr(other, PrState::Open)
            .pr(closed, PrState::Closed);
        let e = |r| eval("pr", ConditionKind::PrMergedOrClosed, r, &fs, &git, &forge);
        assert_eq!(e(PR), Tri::True);
        assert_eq!(e(closed), Tri::True);
        assert_eq!(e(other), Tri::False);
        assert!(matches!(
            e("https://github.com/o/x/pull/99"),
            Tri::Unknown(_)
        ));
        assert_eq!(forge.calls().len(), 4);
    }

    /// Ports that fail every call, the way a missing or broken tool does.
    struct Failing;

    fn broken() -> io::Error {
        io::Error::other("tool failed")
    }

    impl FsPort for Failing {
        fn realpath(&self, _: &Path) -> io::Result<PathBuf> {
            Err(broken())
        }
        fn lstat(&self, _: &Path) -> io::Result<Option<FileKind>> {
            Err(broken())
        }
        fn dir_entries(&self, _: &Path) -> io::Result<Vec<(OsString, u64)>> {
            Err(broken())
        }
        fn file_id(&self, _: &Path) -> io::Result<Option<crate::ports::FileId>> {
            Err(broken())
        }
    }

    impl GitPort for Failing {
        fn common_dir(&self, _: &Path) -> io::Result<PathBuf> {
            Err(broken())
        }
        fn toplevel(&self, _: &Path) -> io::Result<PathBuf> {
            Err(broken())
        }
        fn remote_url(&self, _: &Path, _: &str) -> io::Result<String> {
            Err(broken())
        }
        fn ref_exists(&self, _: &Path, _: &str) -> io::Result<bool> {
            Err(broken())
        }
        fn is_ancestor(&self, _: &Path, _: &str, _: &str) -> io::Result<bool> {
            Err(broken())
        }
        fn symbolic_ref(&self, _: &Path, _: &str) -> io::Result<Option<String>> {
            Err(broken())
        }
        fn rev_parse(&self, _: &Path, _: &str) -> io::Result<Option<String>> {
            Err(broken())
        }
        fn linked_worktrees(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            Err(broken())
        }
        fn local_branches(&self, _: &Path) -> io::Result<Vec<String>> {
            Err(broken())
        }
        fn patches_in_base(&self, _: &Path, _: &str, _: &str) -> io::Result<bool> {
            Err(broken())
        }
        fn commit_exists(&self, _: &Path, _: &str) -> io::Result<bool> {
            Err(broken())
        }
        fn first_parent_commits(&self, _: &Path, _: &str, _: &str) -> io::Result<Vec<String>> {
            Err(broken())
        }
    }

    impl ForgePort for Failing {
        fn pr_state(&self, _: &str) -> io::Result<PrState> {
            Err(broken())
        }
    }

    /// Ports that panic on any call: proof that nothing was asked.
    struct Untouchable;

    impl FsPort for Untouchable {
        fn realpath(&self, p: &Path) -> io::Result<PathBuf> {
            panic!("realpath({}) called", p.display())
        }
        fn lstat(&self, p: &Path) -> io::Result<Option<FileKind>> {
            panic!("lstat({}) called", p.display())
        }
        fn dir_entries(&self, p: &Path) -> io::Result<Vec<(OsString, u64)>> {
            panic!("dir_entries({}) called", p.display())
        }
        fn file_id(&self, p: &Path) -> io::Result<Option<crate::ports::FileId>> {
            panic!("file_id({}) called", p.display())
        }
    }

    impl GitPort for Untouchable {
        fn common_dir(&self, _: &Path) -> io::Result<PathBuf> {
            panic!("git called")
        }
        fn toplevel(&self, _: &Path) -> io::Result<PathBuf> {
            panic!("git called")
        }
        fn remote_url(&self, _: &Path, _: &str) -> io::Result<String> {
            panic!("git called")
        }
        fn ref_exists(&self, _: &Path, _: &str) -> io::Result<bool> {
            panic!("git called")
        }
        fn is_ancestor(&self, _: &Path, _: &str, _: &str) -> io::Result<bool> {
            panic!("git called")
        }
        fn symbolic_ref(&self, _: &Path, _: &str) -> io::Result<Option<String>> {
            panic!("git called")
        }
        fn rev_parse(&self, _: &Path, _: &str) -> io::Result<Option<String>> {
            panic!("git called")
        }
        fn linked_worktrees(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            panic!("git called")
        }
        fn local_branches(&self, _: &Path) -> io::Result<Vec<String>> {
            panic!("git called")
        }
        fn patches_in_base(&self, _: &Path, _: &str, _: &str) -> io::Result<bool> {
            panic!("git called")
        }
        fn commit_exists(&self, _: &Path, _: &str) -> io::Result<bool> {
            panic!("git called")
        }
        fn first_parent_commits(&self, _: &Path, _: &str, _: &str) -> io::Result<Vec<String>> {
            panic!("git called")
        }
    }

    impl ForgePort for Untouchable {
        fn pr_state(&self, url: &str) -> io::Result<PrState> {
            panic!("forge called for {url}")
        }
    }

    /// A reference each condition accepts, so only the ports decide.
    fn sample(kind: ConditionKind) -> String {
        match kind {
            ConditionKind::PathAbsent => "/r/x/src/a.rs".to_owned(),
            ConditionKind::BranchMerged => tipped_ref(
                "refs/heads/feat",
                "refs/heads/main",
                "sha-refs/heads/feat",
                false,
            ),
            ConditionKind::PrMergedOrClosed => PR.to_owned(),
            ConditionKind::ObjectCleaned => "obj_1".to_owned(),
            ConditionKind::CloudGone => "gcp/p/us-central1/run.service/api".to_owned(),
        }
    }

    /// C3: a port failure is `Unknown`, never `True` or `False`.
    #[test]
    fn c3_port_failure_is_unknown() {
        let reg = builtin_registry();
        for key in reg.keys() {
            let t = reg.get(key).unwrap();
            for &kind in t.conditions() {
                let reference = sample(kind);
                let got = t.evaluate(
                    &Condition {
                        kind,
                        reference: &reference,
                    },
                    &EvalPorts {
                        local: Ports {
                            fs: &Failing,
                            git: &Failing,
                        },
                        forge: &Failing,
                    },
                );
                assert!(matches!(got, Tri::Unknown(_)), "{key} {kind}: {got:?}");
            }
        }
        // And with working local ports but a failing git merge query.
        let (fs, git) = merge_world();
        git.fail_merge_queries();
        assert!(matches!(
            eval(
                "branch",
                ConditionKind::BranchMerged,
                &sample(ConditionKind::BranchMerged),
                &fs,
                &git,
                &Failing,
            ),
            Tri::Unknown(_)
        ));
    }

    /// C8: a type evaluates exactly the conditions it declares; any other
    /// condition is `Unknown` and touches no port, even when called
    /// directly rather than through `evaluate_declared`.
    #[test]
    fn c8_types_evaluate_only_declared_conditions() {
        let reg = builtin_registry();
        let ports = EvalPorts {
            local: Ports {
                fs: &Untouchable,
                git: &Untouchable,
            },
            forge: &Untouchable,
        };
        let (fs, git) = merge_world();
        let forge = FakeForge::new();
        forge.pr(PR, PrState::Merged);
        let live = EvalPorts {
            local: Ports { fs: &fs, git: &git },
            forge: &forge,
        };
        for key in reg.keys() {
            let t = reg.get(key).unwrap();
            for &kind in ConditionKind::ALL {
                let reference = sample(kind);
                let cond = Condition {
                    kind,
                    reference: &reference,
                };
                if t.conditions().contains(&kind) {
                    let got = evaluate_declared(t, &cond, &live);
                    assert_ne!(got, not_declared(key, kind), "{key} declares {kind}");
                } else {
                    assert_eq!(t.evaluate(&cond, &ports), not_declared(key, kind));
                    assert_eq!(evaluate_declared(t, &cond, &ports), not_declared(key, kind));
                }
            }
        }
        for &kind in ConditionKind::ALL {
            match condition_owner(kind) {
                Some(owner) => assert!(
                    reg.get(owner).unwrap().conditions().contains(&kind),
                    "{owner} owns {kind}"
                ),
                None => assert_eq!(kind, ConditionKind::ObjectCleaned),
            }
        }
    }

    #[test]
    fn branch_merged_reference_round_trips_hostile_paths() {
        for repo in [
            "/r/x/.git",
            "/r/a b#c@d/.git",
            "/r/x into y in z/.git",
            "/r/ünï:code/.git",
        ] {
            for (tip, contained_at_add) in [
                (None, false),
                (Some("0123abcd".to_owned()), false),
                (Some("0123abcd".to_owned()), true),
            ] {
                let r = BranchMergedRef {
                    repo: repo.to_owned(),
                    reference: "refs/heads/feat/x".to_owned(),
                    base: "refs/remotes/origin/main".to_owned(),
                    tip,
                    contained_at_add,
                };
                let text = r.to_text();
                assert_eq!(BranchMergedRef::parse(&text), Some(r), "{text}");
            }
        }
        assert_eq!(
            tipped_ref("refs/heads/feat", "refs/heads/main", "ab12", false),
            "refs/heads/feat at ab12 into refs/heads/main in /r/x/.git"
        );
        assert_eq!(
            tipped_ref("refs/heads/feat", "refs/heads/main", "ab12", true),
            "refs/heads/feat at ab12 (already merged) into refs/heads/main in /r/x/.git"
        );
        for bad in [
            "refs/heads/feat at into refs/heads/main in /r",
            "refs/heads/feat at ab12 extra into refs/heads/main in /r",
            "refs/heads/feat ab12 into refs/heads/main in /r",
            "refs/heads/feat at ab12 (already into refs/heads/main in /r",
        ] {
            assert_eq!(BranchMergedRef::parse(bad), None, "{bad:?}");
        }
        assert_eq!(
            merged_ref("refs/heads/feat", "refs/heads/main"),
            "refs/heads/feat into refs/heads/main in /r/x/.git"
        );
        for bad in [
            "",
            "feat",
            "refs/heads/feat into",
            "a into b",
            "a into b in ",
        ] {
            assert_eq!(BranchMergedRef::parse(bad), None, "{bad:?}");
        }
    }

    fn branch_loc(git: &FakeGit, fs: &FakeFs, input: &str) -> Locator {
        builtin_registry()
            .get("branch")
            .unwrap()
            .canonicalize(&RawLocator::new(input, "/r/x/src"), &Ports { fs, git })
            .unwrap()
    }

    #[test]
    fn branch_merged_reference_resolves_the_base_locally() {
        let (fs, git) = merge_world();
        let ports = Ports { fs: &fs, git: &git };
        let feat = branch_loc(&git, &fs, "feat");
        let r = |base| branch_merged_reference(&feat, base, &ports);
        // feat is already contained in main, but not in origin/main.
        let want = |base: &str, contained| {
            tipped_ref("refs/heads/feat", base, "sha-refs/heads/feat", contained)
        };
        assert_eq!(r(Some("main")).unwrap(), want("refs/heads/main", true));
        assert_eq!(
            r(Some("refs/heads/main")).unwrap(),
            want("refs/heads/main", true)
        );
        assert_eq!(
            r(Some("origin/main")).unwrap(),
            want("refs/remotes/origin/main", false)
        );
        for bad in ["nope", "refs/heads/nope", "", "feat", "refs/heads/feat"] {
            let e = r(Some(bad)).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "{bad:?}");
        }
        // No --base: the remote's recorded default branch, else a usage error.
        let e = r(None).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(e.message.contains("--base"), "{}", e.message);
        git.symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/main");
        assert_eq!(r(None).unwrap(), want("refs/remotes/origin/main", false));
        // A branch that does not exist has no tip to wait on.
        let never = branch_loc(&git, &fs, "never");
        let e = branch_merged_reference(&never, Some("main"), &ports).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
    }

    /// A repository whose refs point at opaque commit SHAs; relations are
    /// set per case with `merged`, `patch_equivalent` and `first_parent`.
    fn sha_world(main: &str, feat: &str) -> (FakeFs, FakeGit) {
        let fs = FakeFs::new();
        fs.dir("/r/x/.git");
        let git = FakeGit::new();
        git.repo(FakeRepo {
            common_dir: "/r/x/.git".into(),
            worktrees: vec!["/r/x".into()],
            remotes: BTreeMap::new(),
            refs: ["refs/heads/main".to_owned(), "refs/heads/feat".to_owned()].into(),
        });
        git.tip("refs/heads/main", main)
            .tip("refs/heads/feat", feat);
        (fs, git)
    }

    fn eval_feat(git: &FakeGit, fs: &FakeFs, recorded: &str, contained: bool) -> Tri {
        let r = tipped_ref("refs/heads/feat", "refs/heads/main", recorded, contained);
        eval(
            "branch",
            ConditionKind::BranchMerged,
            &r,
            fs,
            git,
            &FakeForge::new(),
        )
    }

    fn into_base_history() -> Tri {
        Tri::Unknown(
            "refs/heads/feat now points into refs/heads/main's own history; whether its \
             commits were merged cannot be told"
                .to_owned(),
        )
    }

    fn no_own_commits() -> Tri {
        Tri::FalseBecause(
            "refs/heads/feat: no commits of its own were merged into refs/heads/main".to_owned(),
        )
    }

    /// Review E1: a branch that was empty when the blocker was added (R in
    /// the base) is satisfied only by its own commits arriving in the base
    /// through a merge commit, never by moving the branch ref.
    #[test]
    fn branch_merged_fresh_branch_needs_its_own_commits_merged() {
        // Not moved: R = C = B.
        let (fs, git) = sha_world("b0", "b0");
        assert_eq!(eval_feat(&git, &fs, "b0", true), no_own_commits());
        // (a) main gained m1 and feat was forced (or pulled) to it: the
        // tip moved into main's own history, which cannot be judged
        // (review N2): unknown keeps the blocker's state.
        let (fs, git) = sha_world("m1", "m1");
        git.merged("b0", "m1");
        assert_eq!(eval_feat(&git, &fs, "b0", true), into_base_history());
        // feat was moved to a main commit that main has since moved past.
        let (fs, git) = sha_world("m2", "m1");
        git.merged("b0", "m1")
            .merged("b0", "m2")
            .merged("m1", "m2")
            .first_parent("b0", "m2", &["m2", "m1"]);
        assert_eq!(eval_feat(&git, &fs, "b0", true), into_base_history());
        // Its own commit f1, not merged yet.
        let (fs, git) = sha_world("b0", "f1");
        git.merged("b0", "f1");
        assert_eq!(eval_feat(&git, &fs, "b0", true), Tri::False);
        // f1 merged by a merge commit mg.
        let (fs, git) = sha_world("mg", "f1");
        git.merged("b0", "f1")
            .merged("f1", "mg")
            .merged("b0", "mg")
            .first_parent("b0", "mg", &["mg"]);
        assert_eq!(eval_feat(&git, &fs, "b0", true), Tri::True);
        // feat moved back to an older main commit a9 (C is an ancestor of
        // R): not its own work either.
        let (fs, git) = sha_world("b0", "a9");
        git.merged("a9", "b0");
        assert_eq!(eval_feat(&git, &fs, "b0", true), no_own_commits());
        // Known limit: f1 fast-forwarded into main cannot be told from a
        // ref moved onto main: unknown, never true.
        let (fs, git) = sha_world("f1", "f1");
        git.merged("b0", "f1").first_parent("b0", "f1", &["f1"]);
        assert_eq!(eval_feat(&git, &fs, "b0", true), into_base_history());
        // Review N2: merged by mg (true), then feat synced to main, and
        // main moved on: unknown, so the satisfied blocker stays satisfied.
        let (fs, git) = sha_world("m3", "mg");
        git.merged("f1", "mg")
            .merged("b0", "mg")
            .merged("mg", "m3")
            .first_parent("b0", "m3", &["m3", "mg"]);
        assert_eq!(eval_feat(&git, &fs, "b0", true), into_base_history());
    }

    /// Review E1: a branch with recorded work R is satisfied only when R
    /// (or a rebased copy of it) is in the base and the current tip is too.
    #[test]
    fn branch_merged_recorded_work_must_reach_the_base() {
        let missing = Tri::FalseBecause(
            "the commits recorded when the blocker was added (x1) are not in refs/heads/main: \
             they were rewritten (amend, squash, rebase with edits) or never merged; if the \
             work was merged in another form, resolve this blocker by hand (`brot blocker \
             resolve <blocker>`) or replace it with a pr-merged-or-closed blocker"
                .to_owned(),
        );
        // Unmerged work.
        let (fs, git) = sha_world("b0", "x1");
        git.merged("b0", "x1");
        assert_eq!(eval_feat(&git, &fs, "x1", false), Tri::False);
        // (b) feat forced back to main: the recorded x1 was never merged.
        let (fs, git) = sha_world("b0", "b0");
        git.merged("b0", "x1");
        assert_eq!(eval_feat(&git, &fs, "x1", false), missing);
        // A normal merge commit.
        let (fs, git) = sha_world("mg", "x1");
        git.merged("x1", "mg");
        assert_eq!(eval_feat(&git, &fs, "x1", false), Tri::True);
        // Rebased to x2, then fast-forwarded into main.
        let (fs, git) = sha_world("x2", "x2");
        git.patch_equivalent("x1", "x2");
        assert_eq!(eval_feat(&git, &fs, "x1", false), Tri::True);
        // Review N1: patch-equivalence proves nothing when the range holds
        // a merge commit.
        let (fs, git) = sha_world("b0", "b0");
        git.merged("b0", "x1")
            .patch_equivalent("x1", "b0")
            .merge_commits_in("x1", "b0");
        assert_eq!(eval_feat(&git, &fs, "x1", false), missing);
        // New unmerged commit y1 after the merge: false (reopens).
        let (fs, git) = sha_world("mg", "y1");
        git.merged("x1", "mg").merged("x1", "y1");
        assert_eq!(eval_feat(&git, &fs, "x1", false), Tri::False);
        // The base moved, the branch did not.
        let (fs, git) = sha_world("m1", "x1");
        git.merged("b0", "m1").merged("b0", "x1");
        assert_eq!(eval_feat(&git, &fs, "x1", false), Tri::False);
        // C3: missing ref or failing git is unknown.
        let (fs, git) = sha_world("mg", "x1");
        git.merged("x1", "mg");
        let gone = tipped_ref("refs/heads/gone", "refs/heads/main", "x1", false);
        assert!(matches!(
            eval(
                "branch",
                ConditionKind::BranchMerged,
                &gone,
                &fs,
                &git,
                &FakeForge::new()
            ),
            Tri::Unknown(_)
        ));
        git.fail_merge_queries();
        assert!(matches!(eval_feat(&git, &fs, "x1", false), Tri::Unknown(_)));
        assert!(matches!(eval_feat(&git, &fs, "b0", true), Tri::Unknown(_)));
    }

    /// Review E5: v0.2.1 stored the raw `--ref` text; it is recognized
    /// and explained instead of reported as malformed forever.
    #[test]
    fn a_v021_branch_merged_reference_says_how_to_replace_it() {
        let (fs, git) = merge_world();
        let got = eval(
            "branch",
            ConditionKind::BranchMerged,
            "feature",
            &fs,
            &git,
            &FakeForge::new(),
        );
        assert_eq!(
            got,
            Tri::Unknown(
                "written by an older brot; add it again with `brot blocker add <object> \
                 --condition branch-merged --ref feature --base <base>` and resolve this one"
                    .to_owned()
            )
        );
        assert!(is_legacy_branch_merged("feature"));
        assert!(is_legacy_branch_merged("refs/heads/feature"));
        assert!(
            is_legacy_branch_merged("my feature"),
            "any raw text without ` into `"
        );
        let current = tipped_ref("refs/heads/feat", "refs/heads/main", "ab12", false);
        assert!(!is_legacy_branch_merged(&current));
        assert!(!is_legacy_branch_merged(&merged_ref(
            "refs/heads/feat",
            "refs/heads/main"
        )));
        // Anything else that does not parse is still malformed, not legacy.
        assert!(!is_legacy_branch_merged("refs/heads/a into b in /r"));
    }

    /// Review N4: a recorded commit that no longer exists is unknown with
    /// a plain reason, never true, for both kinds of reference.
    #[test]
    fn a_garbage_collected_recorded_commit_is_unknown_with_advice() {
        let gone = |sha: &str| {
            Tri::Unknown(format!(
                "the commit recorded when the blocker was added ({sha}) no longer exists in \
                 /r/x/.git (rewritten, then garbage-collected); if the work was merged in \
                 another form, resolve this blocker by hand (`brot blocker resolve <blocker>`) \
                 or replace it with a pr-merged-or-closed blocker"
            ))
        };
        let (fs, git) = sha_world("x2", "x2");
        git.patch_equivalent("x1", "x2").forget("x1");
        assert_eq!(eval_feat(&git, &fs, "x1", false), gone("x1"));
        let (fs, git) = sha_world("mg", "f1");
        git.merged("f1", "mg")
            .first_parent("b0", "mg", &["mg"])
            .forget("b0");
        assert_eq!(eval_feat(&git, &fs, "b0", true), gone("b0"));
    }

    /// A reference without a recorded tip keeps the plain ancestry rule.
    #[test]
    fn branch_merged_without_a_tip_uses_ancestry() {
        let (fs, git) = merge_world();
        let forge = FakeForge::new();
        let e = |r: &str| eval("branch", ConditionKind::BranchMerged, r, &fs, &git, &forge);
        assert_eq!(
            e(&merged_ref("refs/heads/feat", "refs/heads/main")),
            Tri::True
        );
        assert_eq!(
            e(&merged_ref("refs/heads/wip", "refs/heads/main")),
            Tri::False
        );
    }

    #[test]
    fn branch_merged_reference_refuses_a_remote_branch() {
        let (fs, git) = merge_world();
        let ports = Ports { fs: &fs, git: &git };
        let mut remote = branch_loc(&git, &fs, "main");
        remote
            .fields
            .insert("remote".to_owned(), "origin".to_owned());
        let e = branch_merged_reference(&remote, Some("main"), &ports).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
    }
}

#[test]
fn canonical_pr_url_equivalence_separation_and_api_fallback() {
    // Equivalent web variants all fold to one canonical URL.
    let expected = "https://github.com/octocat/hello-world/pull/42";
    for raw in [
        "https://github.com/octocat/hello-world/pull/42",
        "HTTPS://GitHub.COM/OctoCat/Hello-World/pull/0042",
        "http://www.github.com/OctoCat/Hello-World/pull/42/files?w=1#diff-1",
        "https://www.github.com:443/OCTOCAT/HELLO-WORLD/pull/42/commits/abc123/",
        "http://github.com:80/octocat/hello-world/pull/42#issuecomment-1",
    ] {
        assert_eq!(canonical_pr_url(raw).unwrap(), expected, "raw={raw}");
        assert_eq!(
            canonical_pr_url(&canonical_pr_url(raw).unwrap()).unwrap(),
            expected,
            "idempotent raw={raw}"
        );
    }

    // Bracketed IPv6 default port stripping vs non-default port preservation.
    assert_eq!(
        canonical_pr_url("https://[::1]:443/Org/Repo/pull/7").unwrap(),
        "https://[::1]/org/repo/pull/7"
    );
    assert_eq!(
        canonical_pr_url("https://[::1]:8443/Org/Repo/pull/7").unwrap(),
        "https://[::1]:8443/org/repo/pull/7"
    );

    // Distinct ports, hosts, or PR numbers stay separate.
    let p8443 = canonical_pr_url("https://ghe.corp:8443/Org/Repo/pull/42").unwrap();
    let p443 = canonical_pr_url("https://ghe.corp:443/Org/Repo/pull/42").unwrap();
    let p80_on_https = canonical_pr_url("https://ghe.corp:80/Org/Repo/pull/42").unwrap();
    assert_eq!(p8443, "https://ghe.corp:8443/org/repo/pull/42");
    assert_eq!(p443, "https://ghe.corp/org/repo/pull/42");
    assert_eq!(p80_on_https, "https://ghe.corp:80/org/repo/pull/42");
    assert_ne!(p8443, p443);
    assert_ne!(p80_on_https, p443);
    assert_ne!(
        canonical_pr_url("https://github.com/o/r/pull/42").unwrap(),
        canonical_pr_url("https://github.com/o/r/pull/43").unwrap()
    );

    // API URLs are rejected by web-only `canonical_pr_url` and accepted by
    // explicit `canonical_pr_url_or_api`.
    let api_gh = "https://api.github.com/repos/OctoCat/Hello-World/pulls/042";
    assert!(canonical_pr_url(api_gh).is_err());
    assert_eq!(canonical_pr_url_or_api(api_gh).unwrap(), expected);

    let api_ghes = "https://GHE.Corp:8443/api/v3/repos/Org/Repo/pulls/9";
    assert!(canonical_pr_url(api_ghes).is_err());
    assert_eq!(
        canonical_pr_url_or_api(api_ghes).unwrap(),
        "https://ghe.corp:8443/org/repo/pull/9"
    );

    // Key builder agreement.
    assert_eq!(
        pr_locator_key(expected),
        "pr:https://github.com/octocat/hello-world/pull/42"
    );
    assert_eq!(
        local_branch_locator_key("/r/.git", "refs/heads/feat"),
        "branch:/r/.git#refs/heads/feat"
    );
    assert_eq!(
        remote_branch_locator_key(
            "/r/.git",
            "refs/heads/feat",
            "origin",
            "https://user:secret@github.com/o/r.git"
        ),
        "branch:/r/.git#refs/heads/feat@origin=https://github.com/o/r.git"
    );
}
