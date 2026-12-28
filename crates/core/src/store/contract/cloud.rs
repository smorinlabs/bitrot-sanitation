//! P06 review round 2, F3: no legitimate operation makes a check command a
//! human set through brot read "not recorded" (the condition under which
//! brot refuses to run it), on either store. And the cases that must read
//! "not recorded" do.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::{World, caller, file, read, write};
use crate::cloud::CommandsUpdate;
use crate::fakes::{FakeCommand, FakeDumpFiles};
use crate::model::{Action, ObjectCommands, ObjectId, Source, Status};
use crate::ports::CommandExit;
use crate::service::{Checks, PruneRequest, RegisterRequest, Services, Verified};
use crate::store::Store;
use crate::types::RawLocator;

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    legitimate_operations_keep_the_setter(&make());
    a_command_brot_never_set_is_refused(&make());
}

fn cloud(locator: &str) -> RegisterRequest {
    RegisterRequest {
        type_key: "cloud".to_owned(),
        raw: RawLocator::new(locator, PathBuf::from("/w")),
        origin: "argv:test".to_owned(),
        note: None,
        blockers: Vec::new(),
    }
}

fn delete(words: &[&str]) -> Option<Vec<String>> {
    Some(words.iter().map(|w| (*w).to_owned()).collect())
}

struct Run {
    command: FakeCommand,
    notices: Arc<Mutex<Vec<String>>>,
    sink: Box<dyn Fn(&str)>,
}

impl Run {
    fn new() -> Self {
        let command = FakeCommand::new();
        command.answer("/opt/stub/check", CommandExit::Code(1));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&notices);
        Self {
            command,
            notices,
            sink: Box::new(move |l| into.lock().expect("notices").push(l.to_owned())),
        }
    }

    fn checks(&self) -> Checks<'_> {
        Checks::Run(&self.command, &*self.sink)
    }
}

fn check_runs(store: &dyn Store, id: ObjectId) -> Vec<serde_json::Value> {
    read(store, |r| r.actions(Some(id)))
        .expect("actions")
        .into_iter()
        .filter(|a| a.action == Action::CheckRun)
        .map(|a| serde_json::from_str(&a.detail).expect("json"))
        .collect()
}

fn human_cloud(svc: &Services<'_>, locator: &str, check: Vec<String>) -> ObjectId {
    svc.register_with(
        &caller(Source::Human, None),
        &cloud(locator),
        &CommandsUpdate {
            delete_command: delete(&["gcloud", "delete", "x"]),
            check_command: Some(check),
            check_timeout_ms: None,
        },
    )
    .expect("register")
    .object
    .id
}

/// Each legitimate operation the coordinator listed, then a run: the
/// notice names the human setter and the command runs (exit 1: gone).
fn legitimate_operations_keep_the_setter(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let agent = caller(Source::Agent, Some("agent-1"));
    let human = caller(Source::Human, None);
    let check = vec!["/opt/stub/check".to_owned(), "a".to_owned()];
    let a = human_cloud(&svc, "gcp/p/r/t/a", check);
    // An agent re-registers it with no command flag.
    svc.register_with(&agent, &cloud("gcp/p/r/t/a"), &CommandsUpdate::default())
        .expect("re-register");
    // An agent changes only the delete command.
    svc.object_update_commands(
        &agent,
        a,
        &CommandsUpdate {
            delete_command: delete(&["gcloud", "delete", "y"]),
            ..CommandsUpdate::default()
        },
    )
    .expect("delete only");
    // A human changes only the timeout.
    svc.object_update_commands(
        &human,
        a,
        &CommandsUpdate {
            check_timeout_ms: Some(5000),
            ..CommandsUpdate::default()
        },
    )
    .expect("timeout only");
    // A very long argument vector (about 1 MB of detail).
    let mut long = vec!["/opt/stub/check".to_owned()];
    long.extend((0..4000).map(|i| format!("{i:0>250}")));
    let b = human_cloud(&svc, "gcp/p/r/t/b", long);
    // db prune removes another object and its action-log entries.
    w.fs.dir("/w");
    let gone = svc.register(&agent, &file("old")).expect("file").object.id;
    svc.object_mark_cleaned(&agent, gone, None, crate::service::NO_CHECKS)
        .expect("clean it");
    let report = svc
        .db_prune(
            &agent,
            &PruneRequest {
                cutoff: "2030-01-01T00:00:00Z".parse().expect("ts"),
                dry_run: false,
                yes: true,
            },
            &FakeDumpFiles::default(),
        )
        .expect("prune");
    assert_eq!(report.objects.len(), 1, "the file object was pruned");
    assert!(read(store, |r| r.object(gone)).expect("read").is_none());

    let run = Run::new();
    assert_eq!(
        svc.object_mark_cleaned(&agent, b, None, run.checks())
            .expect_err("human registration")
            .code,
        crate::error::ErrorCode::TrustRefused
    );
    assert!(run.command.calls().is_empty());
    for (id, actor) in [(a, &agent), (b, &human)] {
        let m = svc
            .object_mark_cleaned(actor, id, None, run.checks())
            .expect("mark-cleaned");
        assert_eq!(m.verified, Verified::Gone, "{id}: the check ran");
        let runs = check_runs(store, id);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["exit"], 1, "{id}: ran, not refused");
    }
    let notices = run.notices.lock().expect("notices").clone();
    assert_eq!(notices.len(), 2);
    assert!(
        notices.iter().all(|n| n.contains("(set by: human at ")),
        "{notices:?}"
    );
}

/// A check command written into the database file (no `update` action
/// set it) never runs: unknown, never gone, refused and logged, with the
/// way to set it again.
fn a_command_brot_never_set_is_refused(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let agent = caller(Source::Agent, Some("agent-1"));
    let a = human_cloud(&svc, "gcp/p/r/t/a", vec!["/opt/stub/check".to_owned()]);
    let b = svc
        .register_with(
            &agent,
            &cloud("gcp/p/r/t/b"),
            &CommandsUpdate {
                delete_command: delete(&["gcloud", "delete", "b"]),
                ..CommandsUpdate::default()
            },
        )
        .expect("register b")
        .object
        .id;
    for (id, text) in [
        (a, r#"["/opt/stub/check","other"]"#),
        (b, r#"["/opt/stub/check"]"#),
    ] {
        write(store, |tx| {
            let mut c = tx.object(id)?.expect("row").commands;
            c.check_command = Some(text.to_owned());
            tx.set_commands(id, &c, "2026-11-12T10:00:00.000Z")
        })
        .expect("tamper");
    }
    let run = Run::new();
    let human = caller(Source::Human, None);
    for (id, actor) in [(a, &human), (b, &agent)] {
        let m = svc
            .object_mark_cleaned(actor, id, None, run.checks())
            .expect("mark-cleaned");
        assert_eq!(m.verified, Verified::Unverifiable, "{id}: never gone");
        assert_ne!(m.object.status, Status::Gone);
        let runs = check_runs(store, id);
        assert_eq!(runs.len(), 1, "{id}");
        assert_eq!(runs[0]["exit"], "refused", "{id}");
        let why = runs[0]["error"].as_str().expect("reason");
        assert!(why.contains("not recorded"), "{why}");
        assert!(
            why.contains(&format!("brot object update {id} --check-command")),
            "{why}"
        );
    }
    assert!(run.command.calls().is_empty(), "nothing ran");
    let _ = ObjectCommands::default();
}
