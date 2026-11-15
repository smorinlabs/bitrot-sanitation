//! `FakeGitRun`: a recording, scripted [`GitRunPort`] (design §6.3: each
//! fake logs every call and panics on any call not in the test's script).
//! Lane C1 owns it after the foundation.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
    Stall,
}

/// A scripted git: answers by argument prefix, applies `update-ref
/// --stdin` transactions to an in-memory ref set, and panics on anything
/// else.
#[derive(Default)]
pub struct FakeGitRun {
    scripts: Mutex<Vec<(Vec<String>, Script)>>,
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
    /// `create <ref> <new>` and `delete <ref> <old>`.
    fn update_refs(&self, cwd: &Path, stdin: &[u8]) -> GitOutput {
        let fail = |msg: String| GitOutput {
            end: GitEnd::Exit(128),
            stdout: Vec::new(),
            stderr: msg.into_bytes(),
        };
        let mut all = self.refs.lock().expect("fake git run lock");
        let mut refs = all.get(cwd).cloned().unwrap_or_default();
        let text = String::from_utf8_lossy(stdin);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                ["option", "no-deref"] | ["start"] | ["prepare"] | ["commit"] => {}
                ["verify", name, old] => {
                    if refs.get(*name).map(String::as_str) != Some(*old) {
                        return fail(format!("fatal: cannot lock ref '{name}': is not {old}"));
                    }
                }
                ["create", name, new] => {
                    if refs.contains_key(*name) {
                        return fail(format!(
                            "fatal: cannot lock ref '{name}': reference already exists"
                        ));
                    }
                    refs.insert((*name).to_owned(), (*new).to_owned());
                }
                ["delete", name, old] => {
                    if refs.get(*name).map(String::as_str) != Some(*old) {
                        return fail(format!("fatal: cannot lock ref '{name}': is not {old}"));
                    }
                    refs.remove(*name);
                }
                _ => return fail(format!("fatal: unknown command: {line}")),
            }
        }
        all.insert(cwd.to_path_buf(), refs);
        GitOutput::ok(Vec::new())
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
        if args.first().map(String::as_str) == Some("update-ref")
            && args.iter().any(|a| a == "--stdin")
        {
            return Ok(self.update_refs(call.cwd, call.stdin.unwrap_or_default()));
        }
        let scripts = self.scripts.lock().expect("fake git run lock");
        let found = scripts
            .iter()
            .find(|(prefix, _)| args.len() >= prefix.len() && args[..prefix.len()] == prefix[..]);
        match found {
            Some((_, Script::Answer(out))) => Ok(out.clone()),
            Some((_, Script::Stall)) => Ok(GitOutput {
                end: GitEnd::TimedOut,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }),
            None => panic!(
                "FakeGitRun: unscripted git call {args:?} in {}",
                call.cwd.display()
            ),
        }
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
        g.repo("/r", &[("refs/heads/b", "s1")]);
        let tx = b"option no-deref\nstart\ncreate refs/brot/backup/1/1 s1\nverify refs/heads/b s1\noption no-deref\ndelete refs/heads/b s1\nprepare\ncommit\n";
        assert!(
            g.run(&call(&["update-ref", "--stdin"], Some(tx)))
                .unwrap()
                .success()
        );
        assert_eq!(
            g.refs("/r").into_iter().collect::<Vec<_>>(),
            [("refs/brot/backup/1/1".to_owned(), "s1".to_owned())]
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
