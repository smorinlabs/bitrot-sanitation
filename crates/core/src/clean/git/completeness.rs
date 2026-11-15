//! The `partial-clone` refusal: the repository holds the complete history
//! of the commits the backup refs will hold (design §6.2 "Partial clones
//! and other repositories that do not hold their own complete history").
//! Lane C1.
//!
//! In order, each a refusal of the one key `partial-clone` whose message
//! names the test:
//! 1. the early refusal: `extensions.partialclone` is set, or a remote has
//!    `promisor = true`;
//! 2. a symbolic link at `objects`, `objects/pack` or a fan-out directory
//!    `objects/00` … `objects/ff` of the common git directory (`fstatat`
//!    without following links);
//! 3. borrowing objects: `GIT_ALTERNATE_OBJECT_DIRECTORIES` is set for
//!    brot, or `objects/info/alternates` lists an object store;
//! 4. a grafts file, `info/grafts`;
//! 5. shallow: `git rev-parse --is-shallow-repository` prints `true`;
//! 6. the direct check, `-c core.commitGraph=false rev-list --objects
//!    --missing=error <sha>…`, which must exit 0.
//!
//! The git calls of 5 and 6 are of class `Completeness`: the runner removes
//! every variable `git rev-parse --local-env-vars` names and sets
//! `GIT_NO_LAZY_FETCH=1` and `GIT_NO_REPLACE_OBJECTS=1`. Any failure of
//! those two refuses, including a list that cannot be read; only a git
//! that cannot run at all (or is older than the floor) is `BROT103`.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use super::call;
use crate::clean::model::{Refusal, RefusalKey};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{DirId, FileKind, FsAtPort, GitCall, GitClass, GitEnd, GitOutput};
use crate::types::CheckPorts;

fn refuse(message: impl Into<String>) -> Option<Refusal> {
    Some(Refusal::new(RefusalKey::PartialClone, message))
}

fn io_error(what: &str, path: &Path, e: &io::Error) -> BrotError {
    BrotError::new(
        ErrorCode::Io,
        format!("reading {what} {}: {e}", path.display()),
    )
}

/// `Ok(Some(refusal))` when any test fails; the first failing test wins.
///
/// # Errors
/// `BROT103` when git cannot run at all (or is older than brot's floor);
/// `BROT101` when the common git directory cannot be read.
pub fn check(
    common_dir: &Path,
    shas: &[&str],
    ports: &CheckPorts<'_>,
) -> Result<Option<Refusal>, BrotError> {
    if let Some(bad) = shas.iter().find(|s| !call::is_object_name(s)) {
        return Err(BrotError::new(
            ErrorCode::Unexpected,
            format!("the history walk takes object names, not '{bad}'"),
        ));
    }
    if let Some(r) = configured_partial_clone(common_dir, ports)? {
        return Ok(Some(r));
    }
    if let Some(r) = files(common_dir, ports)? {
        return Ok(Some(r));
    }
    if let Some(r) = shallow(common_dir, ports)? {
        return Ok(Some(r));
    }
    walk(common_dir, shas, ports)
}

/// The early refusal: a repository configured as a partial clone.
fn configured_partial_clone(
    common_dir: &Path,
    ports: &CheckPorts<'_>,
) -> Result<Option<Refusal>, BrotError> {
    let git = ports.git;
    let get = call::plain(
        common_dir,
        GitClass::Read,
        &["config", "--get", "extensions.partialclone"],
    );
    let out = call::finished(git, &get)?;
    match out.end {
        GitEnd::Exit(0) => {
            let remote = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            return Ok(refuse(format!(
                "the repository is a partial clone (extensions.partialclone = {remote}); \
                 it does not hold its own complete history"
            )));
        }
        GitEnd::Exit(1) => {}
        _ => return Err(call::failure(&get, &out)),
    }
    let promisor = call::plain(
        common_dir,
        GitClass::Read,
        &[
            "config",
            "--type=bool",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ],
    );
    let out = call::finished(git, &promisor)?;
    match out.end {
        GitEnd::Exit(0) => {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = text.lines().find(|l| l.trim_end().ends_with(" true")) {
                let key = line.split_whitespace().next().unwrap_or(line);
                return Ok(refuse(format!(
                    "the repository is a partial clone ({key} = true); it does not hold \
                     its own complete history"
                )));
            }
            Ok(None)
        }
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&promisor, &out)),
    }
}

/// The file tests: symbolic links in the object store, alternates (the
/// file and brot's environment), and grafts.
fn files(common_dir: &Path, ports: &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError> {
    let at = ports.at;
    let root = at
        .open_dir(common_dir)
        .map_err(|e| io_error("the git directory", common_dir, &e))?;
    let result = files_in(at, root, common_dir, ports);
    at.close(root);
    result
}

fn files_in(
    at: &dyn FsAtPort,
    root: DirId,
    common_dir: &Path,
    ports: &CheckPorts<'_>,
) -> Result<Option<Refusal>, BrotError> {
    let objects_path = common_dir.join("objects");
    let link = |p: &Path| {
        refuse(format!(
            "{} is a symbolic link: git reads objects through it from a store whose \
             garbage collection does not consult this repository's refs",
            p.display()
        ))
    };
    match at
        .stat_at(root, OsStr::new("objects"))
        .map_err(|e| io_error("", &objects_path, &e))?
    {
        Some(s) if s.kind == FileKind::Symlink => return Ok(link(&objects_path)),
        Some(s) if s.kind == FileKind::Dir => {}
        Some(_) | None => {
            return Ok(refuse(format!(
                "{} is not a directory: the repository holds no object store of its own",
                objects_path.display()
            )));
        }
    }
    let objects = at
        .open_dir_at(root, OsStr::new("objects"))
        .map_err(|e| io_error("", &objects_path, &e))?;
    let inner = objects_in(at, objects, &objects_path, &link);
    at.close(objects);
    if let Some(r) = inner? {
        return Ok(Some(r));
    }
    if ports.git.alternates_env_set() {
        return Ok(refuse(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES is set: git would read objects from another \
             store, whose garbage collection does not consult this repository's refs",
        ));
    }
    match at.stat_at(root, OsStr::new("info")) {
        Ok(None) => Ok(None),
        Ok(Some(s)) if s.kind == FileKind::Dir => {
            let info_path = common_dir.join("info");
            let info = at
                .open_dir_at(root, OsStr::new("info"))
                .map_err(|e| io_error("", &info_path, &e))?;
            let grafts = at.stat_at(info, OsStr::new("grafts"));
            at.close(info);
            match grafts {
                Ok(None) => Ok(None),
                Ok(Some(_)) => Ok(refuse(format!(
                    "{} exists: a grafts file gives commits other parents, so the history \
                     walk would follow a history the commits do not record",
                    info_path.join("grafts").display()
                ))),
                Err(e) => Err(io_error("", &info_path.join("grafts"), &e)),
            }
        }
        Ok(Some(_)) => Ok(refuse(format!(
            "{} is not a directory, so brot cannot tell whether a grafts file exists",
            common_dir.join("info").display()
        ))),
        Err(e) => Err(io_error("", &common_dir.join("info"), &e)),
    }
}

/// Inside `objects`: `pack`, the fan-out directories, and
/// `info/alternates`.
fn objects_in(
    at: &dyn FsAtPort,
    objects: DirId,
    objects_path: &Path,
    link: &dyn Fn(&Path) -> Option<Refusal>,
) -> Result<Option<Refusal>, BrotError> {
    let names = at
        .list(objects)
        .map_err(|e| io_error("", objects_path, &e))?;
    for name in &names {
        let text = name.to_string_lossy();
        let fan_out = text.len() == 2 && text.bytes().all(|b| b.is_ascii_hexdigit());
        if !(fan_out || text == "pack") {
            continue;
        }
        let path = objects_path.join(name);
        match at
            .stat_at(objects, name)
            .map_err(|e| io_error("", &path, &e))?
        {
            Some(s) if s.kind == FileKind::Symlink => return Ok(link(&path)),
            _ => {}
        }
    }
    let info_path = objects_path.join("info");
    match at
        .stat_at(objects, OsStr::new("info"))
        .map_err(|e| io_error("", &info_path, &e))?
    {
        None => return Ok(None),
        Some(s) if s.kind == FileKind::Dir => {}
        Some(_) => {
            return Ok(refuse(format!(
                "{} is not a directory, so brot cannot tell whether the repository \
                 borrows objects",
                info_path.display()
            )));
        }
    }
    let info = at
        .open_dir_at(objects, OsStr::new("info"))
        .map_err(|e| io_error("", &info_path, &e))?;
    let read = at.read_file_at(info, OsStr::new("alternates"), 1 << 20);
    at.close(info);
    let alternates = info_path.join("alternates");
    match read {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(refuse(format!(
            "{} is not a plain file, so brot cannot tell which object stores it lists",
            alternates.display()
        ))),
        Err(e) => Err(io_error("", &alternates, &e)),
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let listed = text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'));
            Ok(listed.and_then(|store| {
                refuse(format!(
                    "{} lists the object store {store}: git reads objects from it, and its \
                     garbage collection does not consult this repository's refs",
                    alternates.display()
                ))
            }))
        }
    }
}

/// Run a call of class `Completeness`. `Ok(Err(refusal))` when it cannot
/// run for a reason other than a missing or too old git (the
/// `--local-env-vars` list could not be read).
fn run_completeness(
    ports: &CheckPorts<'_>,
    c: &GitCall<'_>,
    test: &str,
) -> Result<Result<GitOutput, Refusal>, BrotError> {
    match ports.git.run(c) {
        Ok(out) => Ok(Ok(out)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::Unsupported
            ) =>
        {
            Err(call::start_error(c, &e))
        }
        Err(e) => Ok(Err(Refusal::new(
            RefusalKey::PartialClone,
            format!("the {test} cannot run: {e}"),
        ))),
    }
}

/// The shallow test.
fn shallow(common_dir: &Path, ports: &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError> {
    let c = call::plain(
        common_dir,
        GitClass::Completeness,
        &["rev-parse", "--is-shallow-repository"],
    );
    let out = match run_completeness(ports, &c, "shallow test")? {
        Ok(out) => out,
        Err(r) => return Ok(Some(r)),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    match (out.end, text.trim()) {
        (GitEnd::Exit(0), "false") => Ok(None),
        (GitEnd::Exit(0), "true") => Ok(refuse(
            "the repository is shallow: its history stops at the shallow boundary, so a \
             backup ref would not hold the commits below it",
        )),
        (GitEnd::TimedOut, _) => Ok(refuse("the shallow test did not finish")),
        _ => Ok(refuse(format!(
            "the shallow test failed: {}",
            call::first_line(&out.stderr, "no answer")
        ))),
    }
}

/// The direct check: walk every object reachable from `shas`.
fn walk(
    common_dir: &Path,
    shas: &[&str],
    ports: &CheckPorts<'_>,
) -> Result<Option<Refusal>, BrotError> {
    if shas.is_empty() {
        return Ok(None);
    }
    let mut args = vec!["rev-list", "--objects", "--missing=error"];
    args.extend(shas);
    let c = GitCall {
        config: &[("core.commitGraph", "false")],
        ..call::plain(common_dir, GitClass::Completeness, &args)
    };
    let out = match run_completeness(ports, &c, "history walk")? {
        Ok(out) => out,
        Err(r) => return Ok(Some(r)),
    };
    match out.end {
        GitEnd::Exit(0) => Ok(None),
        GitEnd::TimedOut => Ok(refuse(
            "the history walk did not finish within git's time limit, so brot cannot show \
             that the repository holds the complete history",
        )),
        GitEnd::Exit(code) => Ok(refuse(format!(
            "the history walk failed (exit {code}): {}",
            call::first_line(&out.stderr, "no message")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::contract::ContractWorld;

    const COMMON: &str = "/r/.git";

    fn sha() -> String {
        "a".repeat(40)
    }

    fn fail(code: i32, stderr: &str) -> GitOutput {
        GitOutput {
            end: GitEnd::Exit(code),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// A plain object store and no partial-clone setting; the shallow test
    /// and the walk are left to the test.
    fn base() -> ContractWorld {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects/pack")
            .dir("/r/.git/objects/ab")
            .dir("/r/.git/objects/info")
            .dir("/r/.git/info");
        let g = &w.git_run;
        g.on(&["config", "--get", "extensions.partialclone"], fail(1, ""));
        g.on(&["config", "--type=bool"], fail(1, ""));
        w
    }

    /// A complete repository: also not shallow, and a walk that exits 0.
    fn world() -> ContractWorld {
        let w = base();
        w.git_run.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false\n"),
        );
        w.git_run.on(&["rev-list"], GitOutput::ok("objects\n"));
        w
    }

    fn run(w: &ContractWorld) -> Result<Option<Refusal>, BrotError> {
        let s = sha();
        check(Path::new(COMMON), &[&s], &w.check_ports())
    }

    fn refused(w: &ContractWorld) -> String {
        let r = run(w).unwrap().expect("refused");
        assert_eq!(r.key, RefusalKey::PartialClone);
        r.message
    }

    #[test]
    fn a_complete_repository_passes() {
        let w = world();
        assert_eq!(run(&w).unwrap(), None);
    }

    /// P05-TS17: the walk's exact command, and the classes of the calls.
    #[test]
    fn ts17_the_walk_is_the_exact_command_with_shas() {
        let w = world();
        run(&w).unwrap();
        let calls = w.git_run.calls();
        let walk = calls.iter().find(|c| c.args[0] == "rev-list").unwrap();
        assert_eq!(
            walk.config,
            [("core.commitGraph".to_owned(), "false".to_owned())]
        );
        assert_eq!(
            walk.args,
            ["rev-list", "--objects", "--missing=error", &sha()]
        );
        assert_eq!(walk.class, GitClass::Completeness);
        assert_eq!(walk.cwd, Path::new(COMMON));
        let shallow = calls.iter().find(|c| c.args[0] == "rev-parse").unwrap();
        assert_eq!(shallow.class, GitClass::Completeness);
        for c in calls.iter().filter(|c| c.args[0] == "config") {
            assert_eq!(c.class, GitClass::Read);
        }
        assert!(
            calls
                .iter()
                .all(|c| !["fetch", "push"].contains(&c.args[0].as_str()))
        );
    }

    #[test]
    fn ts17_only_object_names_are_walked() {
        let w = world();
        let e = check(Path::new(COMMON), &["refs/heads/topic"], &w.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unexpected);
        assert!(w.git_run.calls().is_empty());
    }

    /// P05-TS17: a configured partial clone is refused before the walk.
    #[test]
    fn ts17_a_configured_partial_clone_is_refused_early() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["config", "--get", "extensions.partialclone"],
            GitOutput::ok("origin\n"),
        );
        assert!(refused(&w).contains("extensions.partialclone"));
        assert!(w.git_run.calls().iter().all(|c| c.args[0] != "rev-list"));

        let w = ContractWorld::default();
        w.git_run
            .on(&["config", "--get", "extensions.partialclone"], fail(1, ""));
        w.git_run.on(
            &["config", "--type=bool"],
            GitOutput::ok("remote.origin.promisor false\nremote.up.promisor true\n"),
        );
        assert!(refused(&w).contains("remote.up.promisor"));
    }

    /// P05-TS17: shallow, alternates (the file and the environment) and
    /// grafts each refuse, and the message names the case.
    #[test]
    fn ts17_shallow_alternates_and_grafts_refuse() {
        let w = base();
        w.git_run.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("true\n"),
        );
        assert!(refused(&w).contains("shallow"));
        assert!(w.git_run.calls().iter().all(|c| c.args[0] != "rev-list"));

        let w = world();
        w.fs.write("/r/.git/objects/info/alternates", b"/donor/.git/objects\n");
        assert!(refused(&w).contains("/donor/.git/objects"));

        let w = world();
        w.fs.write("/r/.git/objects/info/alternates", b"# nothing\n\n");
        assert_eq!(run(&w).unwrap(), None);

        let w = world();
        w.git_run.alternates_env();
        assert!(refused(&w).contains("GIT_ALTERNATE_OBJECT_DIRECTORIES"));

        let w = world();
        w.fs.write("/r/.git/info/grafts", b"");
        assert!(refused(&w).contains("/r/.git/info/grafts"));
        assert!(w.git_run.calls().iter().all(|c| c.args[0] != "rev-list"));
    }

    /// P05-TS17: a symbolic link at `objects`, `objects/pack` or one
    /// fan-out directory refuses, and the message names the link.
    #[test]
    fn ts17_a_symbolic_link_in_the_object_store_refuses() {
        for link in ["/r/.git/objects/pack", "/r/.git/objects/7f"] {
            let w = world();
            w.fs.dir("/other/objects/pack");
            w.fs.remove(link);
            w.fs.symlink(link, "/other/objects/pack");
            let m = refused(&w);
            assert!(m.contains(link) && m.contains("symbolic link"), "{m}");
        }
        let w = ContractWorld::default();
        w.fs.dir("/r/.git").dir("/other/objects");
        w.fs.symlink("/r/.git/objects", "/other/objects");
        w.git_run
            .on(&["config", "--get", "extensions.partialclone"], fail(1, ""));
        w.git_run.on(&["config", "--type=bool"], fail(1, ""));
        assert!(refused(&w).contains("/r/.git/objects is a symbolic link"));
    }

    /// P05-TS17: a walk that is stopped at the time limit, and a walk that
    /// exits non-zero, each refuse; the message quotes git or says that
    /// the walk did not finish.
    #[test]
    fn ts17_a_failed_or_stopped_walk_refuses() {
        let not_shallow = |w: &ContractWorld| {
            w.git_run.on(
                &["rev-parse", "--is-shallow-repository"],
                GitOutput::ok("false\n"),
            );
        };
        let w = base();
        not_shallow(&w);
        w.git_run.stall(&["rev-list"]);
        assert!(refused(&w).contains("did not finish"));

        let w = base();
        not_shallow(&w);
        w.git_run.on(
            &["rev-list"],
            fail(128, "fatal: missing blob object 'abc'\n"),
        );
        assert!(refused(&w).contains("fatal: missing blob object 'abc'"));

        let w = base();
        w.git_run.stall(&["rev-parse", "--is-shallow-repository"]);
        assert!(refused(&w).contains("shallow test did not finish"));
    }

    /// A git that cannot run is `BROT103`, not a refusal.
    #[test]
    fn a_git_that_cannot_run_is_brot103() {
        let w = world();
        w.git_run.fail_to_start();
        assert_eq!(run(&w).unwrap_err().code, ErrorCode::ExternalTool);
    }
}
