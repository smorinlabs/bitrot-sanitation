//! Backup refs and the `update-ref --stdin` transaction (design §6.2
//! "Backup refs", "Ref transactions"). Lane C1.

use std::path::Path;

use super::call;
use crate::error::{BrotError, ErrorCode};
use crate::model::ObjectId;
use crate::ports::{GitCall, GitClass, GitEnd, GitRunPort};

/// One line of an `update-ref --stdin` transaction. `option no-deref` is
/// written before every `Delete` and before a `Verify` of a branch
/// (`refs/heads/…`), and before no other line: a worktree's `verify HEAD`
/// and private-ref lines follow a symbolic ref on purpose, to check the
/// commit (design §6.2 "Ref transactions").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefUpdate {
    /// `verify <ref> <old>`.
    Verify {
        /// The full ref.
        name: String,
        /// The value it must hold.
        old: String,
    },
    /// `create <ref> <new>`: only if absent.
    Create {
        /// The full ref.
        name: String,
        /// The value.
        new: String,
    },
    /// `delete <ref> <old>`.
    Delete {
        /// The full ref.
        name: String,
        /// The value it must hold.
        old: String,
    },
}

/// `refs/brot/backup/<obj-id>/`.
fn backup_prefix(object: ObjectId) -> String {
    format!("refs/brot/backup/{}/", object.0)
}

/// The highest `<k>` among `refs/brot/backup/<obj-id>/<k>` and
/// `refs/brot/backup/<obj-id>/<k>.private/…` in a `for-each-ref` listing.
fn highest_used(listing: &str, object: ObjectId) -> u64 {
    let prefix = backup_prefix(object);
    listing
        .lines()
        .filter_map(|l| l.trim().strip_prefix(prefix.as_str()))
        .filter_map(|rest| {
            let first = rest.split('/').next().unwrap_or("");
            let k = first.strip_suffix(".private").unwrap_or(first);
            (!k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
                .then(|| k.parse::<u64>().ok())
                .flatten()
        })
        .max()
        .unwrap_or(0)
}

/// The next free `refs/brot/backup/<obj-id>/<k>`: 1 plus the highest `<k>`
/// already used, read with `git for-each-ref` in `common_dir`. A `<k>` that
/// only a `<k>.private/` directory uses counts as used.
///
/// # Errors
/// `BROT103` when git fails.
pub fn next_backup_ref(
    common_dir: &Path,
    object: ObjectId,
    git: &dyn GitRunPort,
) -> Result<String, BrotError> {
    let prefix = backup_prefix(object);
    let listing = call::read(
        git,
        common_dir,
        &["for-each-ref", "--format=%(refname)", &prefix],
    )?;
    let k = highest_used(&listing, object) + 1;
    Ok(format!("{prefix}{k}"))
}

/// The exit statuses git itself gives a refused `update-ref --stdin`:
/// `die()` exits 128, and an error return 1. Neither is a signal status
/// (128 + n, n >= 1) of the runner.
const GIT_OWN_FAILURE: [i32; 2] = [1, 128];

/// What `git update-ref --stdin` prints for a committed transaction
/// (`report_ok` in `builtin/update-ref.c`, the same from 2.27 to 2.54).
const COMMITTED: [&str; 3] = ["start: ok", "prepare: ok", "commit: ok"];

/// The stdin of one transaction (`start` … `prepare`, `commit`).
#[must_use]
pub fn transaction_text(updates: &[RefUpdate]) -> String {
    let mut text = String::from("start\n");
    for u in updates {
        match u {
            RefUpdate::Verify { name, old } => {
                if name.starts_with("refs/heads/") {
                    text.push_str("option no-deref\n");
                }
                text.push_str(&format!("verify {name} {old}\n"));
            }
            RefUpdate::Create { name, new } => text.push_str(&format!("create {name} {new}\n")),
            RefUpdate::Delete { name, old } => {
                text.push_str("option no-deref\n");
                text.push_str(&format!("delete {name} {old}\n"));
            }
        }
    }
    text.push_str("prepare\ncommit\n");
    text
}

/// Whether a line is safe to put in a transaction: a ref name and a value
/// without spaces or line breaks.
fn well_formed(updates: &[RefUpdate]) -> bool {
    let ok = |s: &str| !s.is_empty() && !s.bytes().any(|b| b.is_ascii_whitespace());
    updates.iter().all(|u| match u {
        RefUpdate::Verify { name, old } | RefUpdate::Delete { name, old } => ok(name) && ok(old),
        RefUpdate::Create { name, new } => ok(name) && ok(new),
    })
}

/// How a transaction ended, as far as git's answer shows.
#[derive(Debug)]
pub enum TxOutcome {
    /// Exit 0 with `start: ok`, `prepare: ok`, `commit: ok`.
    Committed,
    /// Proven not committed: git exited 1 or 128 (its own refusal; its
    /// transactions are atomic), or no child ran. `BROT509` when a ref could not be locked,
    /// else `BROT103`.
    Aborted(BrotError),
    /// Not known: the call failed in a way that can follow a commit (a
    /// read or write error on the pipes, a stop at the time limit, a death
    /// by signal, exit 0 without the three reports). The caller reads the repository.
    Uncertain(BrotError),
}

/// Run one atomic transaction in `dir`: the directory the git child runs
/// in (a repository, a worktree, or `<common-dir>/worktrees/<entry>`, where
/// `HEAD` and the private refs are that worktree's or that entry's), and
/// say how it ended.
#[must_use]
pub fn transaction_outcome(dir: &Path, updates: &[RefUpdate], git: &dyn GitRunPort) -> TxOutcome {
    if updates.is_empty() {
        return TxOutcome::Committed;
    }
    if !well_formed(updates) {
        return TxOutcome::Aborted(BrotError::new(
            ErrorCode::Unexpected,
            "a ref transaction line holds a space or a line break",
        ));
    }
    let text = transaction_text(updates);
    let c = GitCall {
        stdin: Some(text.as_bytes()),
        ..call::plain(dir, GitClass::Write, &["update-ref", "--stdin"])
    };
    let out = match git.run(&c) {
        Ok(out) => out,
        // The version floor refuses before any child starts.
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
            return TxOutcome::Aborted(call::start_error(&c, &e));
        }
        Err(e) => return TxOutcome::Uncertain(call::start_error(&c, &e)),
    };
    match out.end {
        GitEnd::TimedOut => TxOutcome::Uncertain(call::failure(&c, &out)),
        GitEnd::Exit(0) => {
            // Exit 0 alone proves nothing: git exits 0 and changes nothing
            // when its input ends before `commit`. Only the three reports,
            // in order, show the transaction committed.
            let text = String::from_utf8_lossy(&out.stdout);
            let reports: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if reports == COMMITTED {
                TxOutcome::Committed
            } else {
                TxOutcome::Uncertain(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!(
                        "git update-ref --stdin in {} exited 0 without reporting a commit \
                         (it printed {reports:?})",
                        dir.display()
                    ),
                ))
            }
        }
        // Only git's own failure exits prove the atomic transaction did
        // not commit: 128 (`die`) and 1. The runner reports a death by
        // signal n as 128 + n (129 and up), which can follow a commit.
        GitEnd::Exit(code) if !GIT_OWN_FAILURE.contains(&code) => {
            TxOutcome::Uncertain(BrotError::new(
                ErrorCode::ExternalTool,
                format!(
                    "git update-ref --stdin in {} ended with status {code} (a signal, or \
                     an exit git does not use for a refused transaction)",
                    dir.display()
                ),
            ))
        }
        GitEnd::Exit(_) => {
            let message = call::first_line(&out.stderr, "git update-ref failed");
            if String::from_utf8_lossy(&out.stderr).contains("cannot lock ref") {
                TxOutcome::Aborted(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!("a ref changed since it was checked; nothing was changed: {message}"),
                ))
            } else {
                TxOutcome::Aborted(call::failure(&c, &out))
            }
        }
    }
}

/// Run one atomic transaction in `dir` (see [`transaction_outcome`]).
///
/// # Errors
/// `BROT509` when a `verify`, `create` or `delete` fails its condition (git
/// says `cannot lock ref`); nothing is created then. `BROT103` for another
/// git failure, including one whose result is not known.
pub fn transaction(
    dir: &Path,
    updates: &[RefUpdate],
    git: &dyn GitRunPort,
) -> Result<(), BrotError> {
    match transaction_outcome(dir, updates, git) {
        TxOutcome::Committed => Ok(()),
        TxOutcome::Aborted(e) | TxOutcome::Uncertain(e) => Err(e),
    }
}

/// The value of the full ref `name` in `dir`: `Ok(None)` when it is proven
/// absent (the listing succeeded and does not hold it).
///
/// # Errors
/// `BROT103` when git fails.
pub fn read_ref(dir: &Path, name: &str, git: &dyn GitRunPort) -> Result<Option<String>, BrotError> {
    let listing = call::read(
        git,
        dir,
        &["for-each-ref", "--format=%(refname) %(objectname)", name],
    )?;
    Ok(listing.lines().find_map(|l| {
        l.trim()
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(' '))
            .map(str::to_owned)
    }))
}

/// List every ref matching `base` or `<base>.private/...` as `(ref_name, sha)`.
///
/// # Errors
/// `BROT103` when git fails.
pub fn list_backup_group(
    dir: &Path,
    base: &str,
    git: &dyn GitRunPort,
) -> Result<Vec<(String, String)>, BrotError> {
    let private_prefix = format!("{base}.private/");
    let listing = call::read(
        git,
        dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            base,
            &private_prefix,
        ],
    )?;
    Ok(listing
        .lines()
        .filter_map(|l| {
            let (name, sha) = l.trim().split_once(' ')?;
            if !sha.is_empty() && (name == base || name.starts_with(&private_prefix)) {
                Some((name.to_owned(), sha.to_owned()))
            } else {
                None
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeGitRun;
    use crate::ports::GitOutput;

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    #[test]
    fn next_backup_ref_is_one_above_the_highest_used() {
        let g = FakeGitRun::new();
        g.on(&["for-each-ref"], GitOutput::ok(""));
        assert_eq!(
            next_backup_ref(Path::new("/r/.git"), ObjectId(9), &g).unwrap(),
            "refs/brot/backup/9/1"
        );
        let calls = g.calls();
        assert_eq!(
            calls[0].args,
            ["for-each-ref", "--format=%(refname)", "refs/brot/backup/9/"]
        );
        assert_eq!(calls[0].class, GitClass::Read);
        assert_eq!(calls[0].cwd, Path::new("/r/.git"));

        let listing = "refs/brot/backup/9/1\nrefs/brot/backup/9/2\n\
            refs/brot/backup/9/2.private/worktree/saved\nrefs/brot/backup/9/10\n\
            refs/brot/backup/9/x\nrefs/brot/backup/90/77\n";
        assert_eq!(highest_used(listing, ObjectId(9)), 10);
        assert_eq!(
            highest_used("refs/brot/backup/9/4.private/bisect/bad\n", ObjectId(9)),
            4
        );
    }

    #[test]
    fn next_backup_ref_fails_with_git() {
        let g = FakeGitRun::new();
        g.on(
            &["for-each-ref"],
            GitOutput {
                end: crate::ports::GitEnd::Exit(128),
                stdout: Vec::new(),
                stderr: b"fatal: not a git repository".to_vec(),
            },
        );
        let e = next_backup_ref(Path::new("/r"), ObjectId(1), &g).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
    }

    /// `option no-deref` before every delete and before a branch's verify
    /// only (design §6.2 "Ref transactions").
    #[test]
    fn transaction_text_places_no_deref() {
        let updates = [
            RefUpdate::Verify {
                name: "HEAD".into(),
                old: sha('a'),
            },
            RefUpdate::Verify {
                name: "refs/worktree/saved".into(),
                old: sha('b'),
            },
            RefUpdate::Verify {
                name: "refs/heads/topic".into(),
                old: sha('a'),
            },
            RefUpdate::Create {
                name: "refs/brot/backup/9/1".into(),
                new: sha('a'),
            },
            RefUpdate::Delete {
                name: "refs/heads/topic".into(),
                old: sha('a'),
            },
        ];
        let want = format!(
            "start\nverify HEAD {a}\nverify refs/worktree/saved {b}\noption no-deref\n\
             verify refs/heads/topic {a}\ncreate refs/brot/backup/9/1 {a}\n\
             option no-deref\ndelete refs/heads/topic {a}\nprepare\ncommit\n",
            a = sha('a'),
            b = sha('b')
        );
        assert_eq!(transaction_text(&updates), want);
    }

    #[test]
    fn a_transaction_applies_atomically_and_a_moved_ref_is_brot509() {
        let g = FakeGitRun::new();
        g.repo("/r", &[("refs/heads/topic", &sha('a'))]);
        let ok = [
            RefUpdate::Create {
                name: "refs/brot/backup/1/1".into(),
                new: sha('a'),
            },
            RefUpdate::Delete {
                name: "refs/heads/topic".into(),
                old: sha('a'),
            },
        ];
        transaction(Path::new("/r"), &ok, &g).unwrap();
        let refs = g.refs("/r");
        assert_eq!(refs.get("refs/brot/backup/1/1"), Some(&sha('a')));
        assert!(!refs.contains_key("refs/heads/topic"));
        let c = &g.calls()[0];
        assert_eq!(c.args, ["update-ref", "--stdin"]);
        assert_eq!(c.class, GitClass::Write);

        // The branch moved to B: nothing is created, nothing deleted.
        g.repo("/r", &[("refs/heads/topic", &sha('b'))]);
        let moved = [
            RefUpdate::Create {
                name: "refs/brot/backup/1/2".into(),
                new: sha('a'),
            },
            RefUpdate::Delete {
                name: "refs/heads/topic".into(),
                old: sha('a'),
            },
        ];
        let e = transaction(Path::new("/r"), &moved, &g).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged);
        assert_eq!(g.refs("/r").len(), 1);

        // The backup ref exists already: create-only refuses.
        g.repo("/r", &[("refs/brot/backup/1/1", &sha('a'))]);
        let again = [RefUpdate::Create {
            name: "refs/brot/backup/1/1".into(),
            new: sha('b'),
        }];
        let e = transaction(Path::new("/r"), &again, &g).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged);
    }

    #[test]
    fn bad_lines_never_reach_git_and_an_empty_transaction_runs_nothing() {
        let g = FakeGitRun::new();
        let bad = [RefUpdate::Create {
            name: "refs/x\ndelete refs/heads/main".into(),
            new: sha('a'),
        }];
        assert!(transaction(Path::new("/r"), &bad, &g).is_err());
        assert!(transaction(Path::new("/r"), &[], &g).is_ok());
        assert!(g.calls().is_empty());
    }

    /// Exit 0 without `commit: ok` is not a commit: `BROT103`.
    #[test]
    fn exit_zero_without_the_commit_report_is_brot103() {
        let g = FakeGitRun::new();
        g.repo("/r", &[("refs/heads/topic", &sha('a'))]);
        // A transaction cut short before `commit` (as git sees a stdin
        // that ends early): the fake, like git, exits 0 and changes
        // nothing.
        let cut = b"start\ncreate refs/brot/backup/1/1 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nprepare\n";
        let out = g
            .run(&crate::ports::GitCall {
                stdin: Some(cut),
                ..call::plain(Path::new("/r"), GitClass::Write, &["update-ref", "--stdin"])
            })
            .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout, b"start: ok\nprepare: ok\n");
        assert_eq!(g.refs("/r").len(), 1);

        let one = [RefUpdate::Create {
            name: "refs/brot/backup/1/1".into(),
            new: sha('a'),
        }];
        let e = transaction(Path::new("/r"), &one, &ShortReport).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(
            e.message.contains("without reporting a commit"),
            "{}",
            e.message
        );
    }

    /// A git that answers every transaction with exit 0 and no `commit:
    /// ok` line.
    struct ShortReport;

    impl crate::ports::GitRunPort for ShortReport {
        fn run(&self, _call: &crate::ports::GitCall<'_>) -> std::io::Result<GitOutput> {
            Ok(GitOutput::ok("start: ok\nprepare: ok\n"))
        }

        fn alternates_env_set(&self) -> bool {
            false
        }
    }
}
