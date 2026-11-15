//! `FakeGitRun`: a recording, scripted [`GitRunPort`] (design §6.3: each
//! fake logs every call and panics on any call not in the test's script).
//! Lane C1 owns it after the foundation.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::ports::{GitCall, GitClass, GitEnd, GitOutput, GitRunPort};

/// One recorded git child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCall {
    /// Its working directory.
    pub cwd: PathBuf,
    /// Its `GIT_DIR`.
    pub git_dir: Option<PathBuf>,
    /// Its `-c` options.
    pub config: Vec<(String, String)>,
    /// Its arguments.
    pub args: Vec<String>,
    /// Its stdin.
    pub stdin: Option<Vec<u8>>,
    /// Its class.
    pub class: GitClass,
}

enum Script {
    Answer(GitOutput),
    /// One answer per matching call, in order; the last one repeats.
    Sequence(Vec<GitOutput>, usize),
    Stall,
}

/// What a test runs after a matching call was answered.
type Hook = Arc<dyn Fn() + Send + Sync>;

/// A scripted git: answers by argument prefix, applies `update-ref
/// --stdin` transactions to an in-memory ref set, and panics on anything
/// else.
#[derive(Default)]
pub struct FakeGitRun {
    scripts: Mutex<Vec<(Vec<String>, Script)>>,
    hooks: Mutex<Vec<(Vec<String>, Hook)>>,
    calls: Mutex<Vec<RecordedCall>>,
    refs: Mutex<BTreeMap<PathBuf, BTreeMap<String, String>>>,
    alternates: Mutex<bool>,
    fail_start: Mutex<bool>,
}

impl std::fmt::Debug for FakeGitRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeGitRun").finish_non_exhaustive()
    }
}

impl FakeGitRun {
    /// No script, no refs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer every call whose arguments start with `prefix` with `out`
    /// (the first matching script wins).
    pub fn on(&self, prefix: &[&str], out: GitOutput) -> &Self {
        self.scripts.lock().expect("fake git run lock").push((
            prefix.iter().map(|s| (*s).to_owned()).collect(),
            Script::Answer(out),
        ));
        self
    }

    /// Answer the calls whose arguments start with `prefix` with `outs` in
    /// order, one per call; the last answer repeats. For a command whose
    /// answer changes during the test (`worktree list` before and after a
    /// removal).
    ///
    /// # Panics
    /// When `outs` is empty.
    pub fn on_seq(&self, prefix: &[&str], outs: Vec<GitOutput>) -> &Self {
        assert!(!outs.is_empty(), "FakeGitRun::on_seq needs an answer");
        self.scripts.lock().expect("fake git run lock").push((
            prefix.iter().map(|s| (*s).to_owned()).collect(),
            Script::Sequence(outs, 0),
        ));
        self
    }

    /// Run `f` after every answered call whose arguments start with
    /// `prefix`: what the real command does besides answering (a `worktree
    /// remove` that deletes the directory in the test's file system). It
    /// runs with no lock of the fake held, so it may script further answers.
    pub fn then(&self, prefix: &[&str], f: impl Fn() + Send + Sync + 'static) -> &Self {
        self.hooks.lock().expect("fake git run lock").push((
            prefix.iter().map(|s| (*s).to_owned()).collect(),
            Arc::new(f),
        ));
        self
    }

    /// Make every call whose arguments start with `prefix` reach its time
    /// limit.
    pub fn stall(&self, prefix: &[&str]) -> &Self {
        self.scripts.lock().expect("fake git run lock").push((
            prefix.iter().map(|s| (*s).to_owned()).collect(),
            Script::Stall,
        ));
        self
    }

    /// The refs of the repository whose calls run in `cwd`, for `update-ref
    /// --stdin` and [`FakeGitRun::refs`].
    pub fn repo(&self, cwd: impl AsRef<Path>, refs: &[(&str, &str)]) -> &Self {
        self.refs.lock().expect("fake git run lock").insert(
            cwd.as_ref().to_path_buf(),
            refs.iter()
                .map(|(r, s)| ((*r).to_owned(), (*s).to_owned()))
                .collect(),
        );
        self
    }

    /// Report `GIT_ALTERNATE_OBJECT_DIRECTORIES` as set for brot itself.
    pub fn alternates_env(&self) -> &Self {
        *self.alternates.lock().expect("fake git run lock") = true;
        self
    }

    /// Make every call fail to start.
    pub fn fail_to_start(&self) -> &Self {
        *self.fail_start.lock().expect("fake git run lock") = true;
        self
    }

    /// Every call, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("fake git run lock").clone()
    }

    /// The current refs of the repository at `cwd`.
    #[must_use]
    pub fn refs(&self, cwd: impl AsRef<Path>) -> BTreeMap<String, String> {
        self.refs
            .lock()
            .expect("fake git run lock")
            .get(cwd.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    /// Apply one `update-ref --stdin` transaction atomically: `option
    /// no-deref`, `start`, `prepare`, `commit`, `verify <ref> <old>`,
    /// `create <ref> <new>` and `delete <ref> <old>`. Two updates of one
    /// ref fail the whole transaction, as in real git. As git: after
    /// `start`, updates apply only at `commit`; `start`, `prepare` and
    /// `commit` print `<verb>: ok`; input that ends before `commit` exits 0
    /// and changes nothing; without `start`, the updates apply at the end.
    fn update_refs(&self, cwd: &Path, stdin: &[u8]) -> GitOutput {
        #[derive(PartialEq)]
        enum Phase {
            /// No `start` yet: git applies every update at end of input.
            Plain,
            /// After `start`.
            Open,
            /// After `prepare`.
            Prepared,
            /// After `commit`.
            Committed,
        }
        let mut stdout = String::new();
        let fail = |msg: String, stdout: &str| GitOutput {
            end: GitEnd::Exit(128),
            stdout: stdout.as_bytes().to_vec(),
            stderr: msg.into_bytes(),
        };
        let mut all = self.refs.lock().expect("fake git run lock");
        let mut refs = all.get(cwd).cloned().unwrap_or_default();
        let text = String::from_utf8_lossy(stdin);
        // Real git refuses a transaction that updates one ref twice
        // ("multiple updates for ref … not allowed"), a `verify` included.
        let mut seen: Vec<String> = Vec::new();
        let mut phase = Phase::Plain;
        let mut started = false;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let words: Vec<&str> = line.split_whitespace().collect();
            let update = matches!(words.first(), Some(&("verify" | "create" | "delete")));
            if phase == Phase::Committed || (update && phase == Phase::Prepared) {
                return fail(
                    format!("fatal: unexpected command after the transaction: {line}"),
                    &stdout,
                );
            }
            if let ["verify" | "create" | "delete", name, ..] = words.as_slice() {
                if seen.iter().any(|n| n == name) {
                    return fail(
                        format!("fatal: prepare: multiple updates for ref '{name}' not allowed"),
                        &stdout,
                    );
                }
                seen.push((*name).to_owned());
            }
            match words.as_slice() {
                ["option", "no-deref"] => {}
                ["start"] if phase == Phase::Plain && !started && seen.is_empty() => {
                    started = true;
                    phase = Phase::Open;
                    stdout.push_str("start: ok\n");
                }
                ["prepare"] if phase == Phase::Open => {
                    phase = Phase::Prepared;
                    stdout.push_str("prepare: ok\n");
                }
                ["commit"] if matches!(phase, Phase::Open | Phase::Prepared) => {
                    phase = Phase::Committed;
                    stdout.push_str("commit: ok\n");
                }
                ["start" | "prepare" | "commit"] => {
                    return fail(format!("fatal: {line}: out of order"), &stdout);
                }
                ["verify", name, old] => {
                    if refs.get(*name).map(String::as_str) != Some(*old) {
                        return fail(
                            format!("fatal: cannot lock ref '{name}': is not {old}"),
                            &stdout,
                        );
                    }
                }
                ["create", name, new] => {
                    if refs.contains_key(*name) {
                        return fail(
                            format!("fatal: cannot lock ref '{name}': reference already exists"),
                            &stdout,
                        );
                    }
                    refs.insert((*name).to_owned(), (*new).to_owned());
                }
                ["delete", name, old] => {
                    if refs.get(*name).map(String::as_str) != Some(*old) {
                        return fail(
                            format!("fatal: cannot lock ref '{name}': is not {old}"),
                            &stdout,
                        );
                    }
                    refs.remove(*name);
                }
                _ => return fail(format!("fatal: unknown command: {line}"), &stdout),
            }
        }
        // As git: a started transaction that input ends before `commit` is
        // aborted, with exit 0 and nothing changed.
        if matches!(phase, Phase::Plain | Phase::Committed) {
            all.insert(cwd.to_path_buf(), refs);
        }
        GitOutput::ok(stdout.into_bytes())
    }
}

impl GitRunPort for FakeGitRun {
    fn run(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        let args: Vec<String> = call.args.iter().map(|s| (*s).to_owned()).collect();
        self.calls
            .lock()
            .expect("fake git run lock")
            .push(RecordedCall {
                cwd: call.cwd.to_path_buf(),
                git_dir: call.git_dir.map(Path::to_path_buf),
                config: call
                    .config
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
                args: args.clone(),
                stdin: call.stdin.map(<[u8]>::to_vec),
                class: call.class,
            });
        if *self.fail_start.lock().expect("fake git run lock") {
            return Err(io::Error::new(io::ErrorKind::NotFound, "git: not found"));
        }
        let starts =
            |prefix: &[String]| args.len() >= prefix.len() && args[..prefix.len()] == prefix[..];
        let out = if args.first().map(String::as_str) == Some("update-ref")
            && args.iter().any(|a| a == "--stdin")
        {
            self.update_refs(call.cwd, call.stdin.unwrap_or_default())
        } else {
            let mut scripts = self.scripts.lock().expect("fake git run lock");
            match scripts.iter_mut().find(|(prefix, _)| starts(prefix)) {
                Some((_, Script::Answer(out))) => out.clone(),
                Some((_, Script::Sequence(outs, next))) => {
                    let out = outs[(*next).min(outs.len() - 1)].clone();
                    *next += 1;
                    out
                }
                Some((_, Script::Stall)) => GitOutput {
                    end: GitEnd::TimedOut,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                },
                None => panic!(
                    "FakeGitRun: unscripted git call {args:?} in {}",
                    call.cwd.display()
                ),
            }
        };
        let hooks: Vec<Hook> = self
            .hooks
            .lock()
            .expect("fake git run lock")
            .iter()
            .filter(|(prefix, _)| starts(prefix))
            .map(|(_, f)| Arc::clone(f))
            .collect();
        for f in hooks {
            f();
        }
        Ok(out)
    }

    fn alternates_env_set(&self) -> bool {
        *self.alternates.lock().expect("fake git run lock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call<'a>(args: &'a [&'a str], stdin: Option<&'a [u8]>) -> GitCall<'a> {
        GitCall {
            cwd: Path::new("/r"),
            git_dir: None,
            config: &[],
            args,
            stdin,
            class: GitClass::Write,
        }
    }

    #[test]
    fn update_ref_transactions_are_atomic() {
        let g = FakeGitRun::new();
        g.repo("/r", &[("refs/heads/b", "s1"), ("HEAD", "s1")]);
        let tx = b"start\nverify HEAD s1\ncreate refs/brot/backup/1/1 s1\noption no-deref\ndelete refs/heads/b s1\nprepare\ncommit\n";
        assert!(
            g.run(&call(&["update-ref", "--stdin"], Some(tx)))
                .unwrap()
                .success()
        );
        assert_eq!(
            g.refs("/r").into_iter().collect::<Vec<_>>(),
            [
                ("HEAD".to_owned(), "s1".to_owned()),
                ("refs/brot/backup/1/1".to_owned(), "s1".to_owned())
            ]
        );
        // The backup ref exists now: create-only refuses, and nothing changes.
        g.repo(
            "/r",
            &[("refs/brot/backup/1/1", "s1"), ("refs/heads/c", "s2")],
        );
        let tx = b"create refs/brot/backup/1/1 s2\ndelete refs/heads/c s2\n";
        let out = g.run(&call(&["update-ref", "--stdin"], Some(tx))).unwrap();
        assert!(!out.success());
        assert!(g.refs("/r").contains_key("refs/heads/c"));
    }

    /// As real git: a started transaction applies only at `commit` and
    /// reports each verb; one cut short before `commit` exits 0 and
    /// changes nothing; verbs out of order fail.
    #[test]
    fn transactions_follow_gits_phases() {
        let g = FakeGitRun::new();
        g.repo("/r", &[("refs/heads/b", "s1")]);
        let run = |tx: &[u8]| g.run(&call(&["update-ref", "--stdin"], Some(tx))).unwrap();
        let out = run(b"start\ndelete refs/heads/b s1\nprepare\n");
        assert!(out.success());
        assert_eq!(out.stdout, b"start: ok\nprepare: ok\n");
        assert!(g.refs("/r").contains_key("refs/heads/b"), "aborted");
        let out = run(b"start\ndelete refs/heads/b s1\nprepare\ncommit\n");
        assert_eq!(out.stdout, b"start: ok\nprepare: ok\ncommit: ok\n");
        assert!(g.refs("/r").is_empty());
        g.repo("/r", &[("refs/heads/b", "s1")]);
        assert!(!run(b"start\nprepare\ndelete refs/heads/b s1\ncommit\n").success());
        assert!(!run(b"prepare\nstart\n").success());
        assert!(g.refs("/r").contains_key("refs/heads/b"));
    }

    /// As real git: one ref updated twice (`verify` and `delete` of the
    /// same branch) fails the transaction, and nothing changes.
    #[test]
    fn two_updates_of_one_ref_fail_the_transaction() {
        let g = FakeGitRun::new();
        g.repo("/r", &[("refs/heads/b", "s1")]);
        let tx = b"start\ncreate refs/brot/backup/1/1 s1\noption no-deref\nverify refs/heads/b s1\noption no-deref\ndelete refs/heads/b s1\nprepare\ncommit\n";
        let out = g.run(&call(&["update-ref", "--stdin"], Some(tx))).unwrap();
        assert!(!out.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("multiple updates"));
        assert_eq!(g.refs("/r").len(), 1);
    }

    /// A sequence answers call by call and repeats its last answer; a hook
    /// runs after each answered call and may script further answers.
    #[test]
    fn sequences_and_hooks() {
        let g = Arc::new(FakeGitRun::new());
        g.on_seq(
            &["worktree", "list"],
            vec![GitOutput::ok("listed"), GitOutput::ok("")],
        );
        g.on(&["worktree", "remove"], GitOutput::ok(""));
        let seen = Arc::new(Mutex::new(0_u32));
        let (n, again) = (Arc::clone(&seen), Arc::clone(&g));
        g.then(&["worktree", "remove"], move || {
            *n.lock().unwrap() += 1;
            again.on(&["status"], GitOutput::ok("after"));
        });
        let list = |g: &FakeGitRun| g.run(&call(&["worktree", "list"], None)).unwrap().stdout;
        assert_eq!(list(&g), b"listed");
        assert!(
            g.run(&call(&["worktree", "remove", "/w"], None))
                .unwrap()
                .success()
        );
        assert_eq!(*seen.lock().unwrap(), 1);
        assert_eq!(list(&g), b"");
        assert_eq!(list(&g), b"", "the last answer repeats");
        assert_eq!(g.run(&call(&["status"], None)).unwrap().stdout, b"after");
    }

    #[test]
    #[should_panic(expected = "unscripted git call")]
    fn an_unscripted_call_panics() {
        let _ = FakeGitRun::new().run(&call(&["fetch"], None));
    }

    #[test]
    fn scripts_answer_by_prefix_and_calls_are_recorded() {
        let g = FakeGitRun::new();
        g.on(&["status"], GitOutput::ok("x"));
        g.stall(&["worktree", "remove"]);
        assert_eq!(
            g.run(&call(&["status", "--porcelain=v2"], None))
                .unwrap()
                .stdout,
            b"x"
        );
        assert_eq!(
            g.run(&call(&["worktree", "remove", "/w"], None))
                .unwrap()
                .end,
            GitEnd::TimedOut
        );
        assert_eq!(g.calls().len(), 2);
        assert_eq!(g.calls()[0].args, ["status", "--porcelain=v2"]);
    }
}
