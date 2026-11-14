//! Cloud objects (design §11; FR-CLOUD-1 to 7, P06): their delete and check
//! commands, who may set them, `object clean` (print, never run), and the
//! one place a check command runs.
//!
//! A check command runs only through a [`CommandPort`] handed to the call
//! as [`Checks::Run`]. Neither [`Services`] nor the hook's ports hold one,
//! so a hook cannot run a check command in any form (FR-CLOUD-7d).

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use super::doctor::observed_actor;
use super::{
    Actor, ObjectSummary, RegisterRequest, Registered, Services, refuse_cleaning, require_object,
    summary,
};
use crate::cloud::{CheckCommand, CommandsUpdate, argv_json, display_command, stored_argv};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, ActionId, ActionRow, BlockerState, ObjectCommands, ObjectId, ObjectRow, SessionId,
    Source, Status,
};
use crate::ports::CommandPort;
use crate::store::{self, StoreTx};
use crate::types::{Existence, Tri};

/// Whether a call may run check commands (FR-CLOUD-6).
#[derive(Clone, Copy)]
pub enum Checks<'a> {
    /// Run them through this port. Before each run, one line naming the
    /// command and who set it goes to the notice sink (stderr's warning
    /// line in the CLI; P06 review F3).
    Run(&'a dyn CommandPort, &'a dyn Fn(&str)),
    /// Run none; a check command's answer is unknown, for this reason.
    Skip(&'static str),
}

/// For calls that run no check command.
pub const NO_CHECKS: Checks<'static> = Checks::Skip("this command runs no check commands");

/// Why the session-start refresh runs no check command (design §11, as
/// built P06): FR-CLOUD-6 names the places one runs, and the hook-started
/// refresh is not one of them (FR-CLOUD-7d).
pub const REFRESH_SKIPS_CHECKS: &str =
    "check commands do not run from the session-start refresh (FR-CLOUD-6, 7d)";

/// Why a report-only `doctor` runs no check command (design §8.3, §11):
/// every run appends a `check-run` action (FR-CLOUD-7f), and a report-only
/// run writes only its `doctor` action (FR-STAT-9).
pub const REPORT_ONLY_SKIPS_CHECKS: &str = "check commands run only with --fix: every run is logged, and a report-only doctor \
     writes nothing else";

/// Why `doctor --fix` runs no check command when `evaluate.triggers` leaves
/// out `on-demand`: check commands are network checks (FR-STAT-5, NFR-2).
pub const NO_ON_DEMAND_SKIPS_CHECKS: &str =
    "evaluate.triggers does not include on-demand, so check commands were not run";

/// A port and the notice sink that names each command before it runs.
pub(super) type Runner<'a> = (&'a dyn CommandPort, &'a dyn Fn(&str));

/// Who set a command, from its `update` action (P06 review F3, F4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetBy {
    /// The setter's trust.
    pub trust: Source,
    /// The setter's session, if any.
    pub session: Option<SessionId>,
    /// When.
    pub at: String,
    /// The `update` action that set it, or the `import` action that
    /// brought that action in.
    pub action: Option<ActionId>,
    /// Whether the setting action came in with `db import`: then `trust`,
    /// `session` and `at` are the import's, never the imported row's own
    /// (P06 review round 2, N5).
    pub imported: bool,
}

impl SetBy {
    /// `human at 2026-…`, `agent, session ses_1, at 2026-…`, or `imported
    /// by agent, session ses_1, at 2026-…`.
    #[must_use]
    pub fn describe(&self) -> String {
        let who = match self.session {
            Some(s) => format!("{}, session {s}, at {}", self.trust, self.at),
            None => format!("{} at {}", self.trust, self.at),
        };
        if self.imported {
            format!("imported by {who}")
        } else {
            who
        }
    }
}

/// What [`setters`] reads besides an object's own actions: the newest
/// `import` action (every older action came in with it, because `db
/// import` loads only into an empty database and appends its own action
/// last) and this database's machine ID (an action written elsewhere came
/// in with an import too). The machine ID alone is not enough: it is text
/// inside the export file, which whoever prepares the file can set.
pub(super) struct Provenance {
    machine_id: String,
    import: Option<ActionRow>,
}

impl Provenance {
    pub(super) fn read(r: &dyn crate::store::StoreRead) -> Result<Self, BrotError> {
        Ok(Self {
            machine_id: r.machine_id()?,
            import: r
                .actions(None)?
                .into_iter()
                .rev()
                .find(|a| a.action == Action::Import),
        })
    }
}

/// Who set an object's current `field` (`delete_command` or
/// `check_command`), from the action log alone (no column records it):
/// the newest `update` action naming the field, when the value it set is
/// still the stored one; `None` ("not recorded") otherwise, for example
/// after a direct write to the database file. Also the newest earlier
/// setter of the field with `human` trust, when the current setter is not
/// a human.
pub(super) fn setters(
    actions: &[ActionRow],
    field: &str,
    stored: Option<&str>,
    p: &Provenance,
) -> (Option<SetBy>, Option<SetBy>) {
    let set: Vec<(&ActionRow, Value)> = actions
        .iter()
        .filter(|a| a.action == Action::Update)
        .filter_map(|a| {
            let d: Value = serde_json::from_str(&a.detail).ok()?;
            d.get(field).cloned().map(|v| (a, v))
        })
        .collect();
    let imported = |a: &ActionRow| {
        p.import.as_ref().is_some_and(|i| a.id < i.id) || a.machine_id != p.machine_id
    };
    let by = |a: &ActionRow| match (imported(a), &p.import) {
        (true, Some(i)) => SetBy {
            trust: i.trust,
            session: i.session_id,
            at: i.ts.clone(),
            action: i.id,
            imported: true,
        },
        (true, None) => SetBy {
            trust: Source::Unattributed,
            session: None,
            at: a.ts.clone(),
            action: None,
            imported: true,
        },
        (false, _) => SetBy {
            trust: a.trust,
            session: a.session_id,
            at: a.ts.clone(),
            action: a.id,
            imported: false,
        },
    };
    let current = argv_value(stored);
    let latest = set
        .last()
        .filter(|(_, v)| *v == current && !current.is_null())
        .map(|(a, _)| by(a));
    if latest
        .as_ref()
        .is_some_and(|s| s.trust == Source::Human && !s.imported)
    {
        return (latest, None);
    }
    let skip = usize::from(latest.is_some());
    // An imported row's trust is not evidence (N5).
    let earlier = set
        .iter()
        .rev()
        .skip(skip)
        .find(|(a, _)| a.trust == Source::Human && !imported(a))
        .map(|(a, _)| by(a));
    (latest, earlier)
}

/// What `object clean` prints for a cloud object (FR-CLOUD-3): brot never
/// runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudClean {
    /// The object, unchanged.
    pub object: ObjectSummary,
    /// The stored delete command.
    pub delete_command: Vec<String>,
    /// The same, as one line to paste into a shell that runs exactly
    /// `delete_command`; `null` when no such line can show it (an argument
    /// holds a character outside printable ASCII: P06 review F1).
    pub command: Option<String>,
    /// Who set the current delete command (`null`: not recorded in the
    /// action log; P06 review F4).
    pub set_by: Option<SetBy>,
    /// When the current setter is not a human: the newest earlier `human`
    /// setter of this object's delete command, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier_human_set_by: Option<SetBy>,
    /// The command that records the clean afterwards.
    pub then: String,
    /// Always `false`: nothing was run.
    pub executed: bool,
}

/// `BROT402` unless the caller may make this change (design §11): only a
/// `human` sets or changes a check command or its timeout (FR-CLOUD-7a);
/// the delete command, which is only ever printed, needs an explicit
/// caller (agent or human).
fn require_command_trust(caller: &Caller, update: &CommandsUpdate) -> Result<(), BrotError> {
    if update.touches_check() && caller.source != Source::Human {
        return Err(BrotError::new(
            ErrorCode::TrustRefused,
            format!(
                "a {} caller cannot set or change a check command; only a human at a \
                 terminal can (FR-CLOUD-7a)",
                caller.source
            ),
        )
        .with_hint("run the command yourself in a terminal, without --session"));
    }
    if update.delete_command.is_some() && !caller.source.is_explicit() {
        return Err(BrotError::new(
            ErrorCode::TrustRefused,
            format!(
                "a {} caller cannot set a delete command; an agent or a human must",
                caller.source
            ),
        )
        .with_hint("run it from an agent session or a terminal"));
    }
    Ok(())
}

fn usage(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

/// The stored commands after `update`, or `BROT201` when they do not fit
/// the object.
fn merged(row: &ObjectRow, update: &CommandsUpdate) -> Result<ObjectCommands, BrotError> {
    if row.type_key != "cloud" {
        return Err(usage(format!(
            "{} is a {} object; only cloud objects have delete and check commands",
            row.id, row.type_key
        )));
    }
    let mut c = row.commands.clone();
    if let Some(argv) = &update.delete_command {
        c.delete_command = Some(argv_json(argv));
    }
    if let Some(argv) = &update.check_command {
        c.check_command = Some(argv_json(argv));
    }
    if let Some(ms) = update.check_timeout_ms {
        c.check_timeout_ms = Some(ms);
    }
    if c.check_timeout_ms.is_some() && c.check_command.is_none() {
        return Err(usage(format!(
            "{} has no check command, so --check-timeout has nothing to apply to",
            row.id
        )));
    }
    Ok(c)
}

fn argv_value(text: Option<&str>) -> Value {
    text.map_or(Value::Null, |t| {
        stored_argv(t).map_or_else(|| Value::String(t.to_owned()), Value::from)
    })
}

impl Services<'_> {
    /// Write the commands `update` changes, with one `update` action naming
    /// the changed fields, and any command the caller names whose stored
    /// value no action on this machine records; `Ok(false)` when there is
    /// nothing to write.
    fn apply_commands(
        &self,
        tx: &mut dyn StoreTx,
        actor: Actor,
        id: ObjectId,
        update: &CommandsUpdate,
        now: &str,
    ) -> Result<bool, BrotError> {
        if update.is_empty() {
            return Ok(false);
        }
        let row = require_object(tx, id)?;
        let next = merged(&row, update)?;
        // A command the caller names is recorded even when its value is
        // unchanged, if no action on this machine records who set that
        // value (it was written into the database file, or came with an
        // import): that is how a person confirms a check command brot
        // refuses to run as "not recorded" (P06 review round 2, F3).
        let r: &dyn crate::store::StoreRead = &*tx;
        let confirms = |named: bool, field: &str, stored: Option<&str>| {
            if !named || stored.is_none() {
                return Ok::<bool, BrotError>(false);
            }
            let (by, _) = setters(&r.actions(Some(id))?, field, stored, &Provenance::read(r)?);
            Ok(by.is_none_or(|s| s.imported))
        };
        let delete = next.delete_command != row.commands.delete_command
            || confirms(
                update.delete_command.is_some(),
                "delete_command",
                row.commands.delete_command.as_deref(),
            )?;
        let check = next.check_command != row.commands.check_command
            || confirms(
                update.check_command.is_some(),
                "check_command",
                row.commands.check_command.as_deref(),
            )?;
        if !delete && !check && next.check_timeout_ms == row.commands.check_timeout_ms {
            return Ok(false);
        }
        let mut detail = serde_json::Map::new();
        if delete {
            detail.insert(
                "delete_command".to_owned(),
                argv_value(next.delete_command.as_deref()),
            );
        }
        if check {
            detail.insert(
                "check_command".to_owned(),
                argv_value(next.check_command.as_deref()),
            );
        }
        if next.check_timeout_ms != row.commands.check_timeout_ms {
            detail.insert("check_timeout_ms".to_owned(), json!(next.check_timeout_ms));
        }
        tx.set_commands(id, &next, now)?;
        self.log(
            tx,
            actor,
            Action::Update,
            Some(id),
            &Value::Object(detail),
            now,
        )?;
        Ok(true)
    }

    /// `object register` with cloud commands (design §11, §12.1a). The
    /// trust rules run before anything is written: a check command or its
    /// timeout needs a `human` caller, a delete command an explicit one
    /// (`BROT402`). A new cloud object needs a delete command
    /// (FR-CLOUD-3: "supplied at registration"). Registering an existing
    /// object again without a command flag keeps what is stored.
    ///
    /// # Errors
    /// `BROT402`; `BROT201` for commands on another type, a cloud object
    /// created without `--delete-command`, or a timeout without a check
    /// command; everything [`Services::register`] returns.
    pub fn register_with(
        &self,
        caller: &Caller,
        req: &RegisterRequest,
        update: &CommandsUpdate,
    ) -> Result<Registered, BrotError> {
        // A new cloud object needs a delete command, which only an
        // explicit caller may set: refuse such a caller one clear way
        // (P06 review F10). Re-registering an existing object with no
        // command flag stays open to it (FR-HOOK-5; round 2, N6).
        let refused = || {
            BrotError::new(
                ErrorCode::TrustRefused,
                format!(
                    "a {} caller cannot register a new cloud object or set its commands: it \
                     needs a delete command, which only an agent or a human may set",
                    caller.source
                ),
            )
            .with_hint("register it from an agent session or a terminal")
        };
        let unattributed_cloud = req.type_key == "cloud" && !caller.source.is_explicit();
        if unattributed_cloud && !update.is_empty() {
            return Err(refused());
        }
        require_command_trust(caller, update)?;
        if let Some(argv) = &update.check_command {
            crate::cloud::require_absolute_program(argv)?;
        }
        if !update.is_empty() && req.type_key != "cloud" {
            return Err(usage(format!(
                "--delete-command, --check-command and --check-timeout apply only to \
                 --type cloud, not {}",
                req.type_key
            )));
        }
        let prepared = self.prepare(req)?;
        let now = self.now();
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let mut out = self.record_registration(tx, actor, &prepared, &now)?;
            if out.created && unattributed_cloud {
                return Err(refused());
            }
            let id = out.object.id;
            if self.apply_commands(tx, actor, id, update, &now)? {
                out.object = summary(tx, &require_object(tx, id)?)?;
            }
            if out.created
                && req.type_key == "cloud"
                && require_object(tx, id)?.commands.delete_command.is_none()
            {
                return Err(usage(
                    "a cloud object needs --delete-command: brot never deletes it, and prints \
                     that command instead (FR-CLOUD-3)",
                )
                .with_hint(
                    "for example --delete-command '[\"gcloud\",\"run\",\"services\",\"delete\",\
                     \"api\",\"--project\",\"my-proj\",\"--region\",\"us-central1\"]'",
                ));
            }
            Ok(out)
        })
    }

    /// `object update` with command flags (design §11): the same trust
    /// rules as [`Services::register_with`], checked before any write.
    ///
    /// # Errors
    /// `BROT402`; `BROT201` for a non-cloud object or a timeout without a
    /// check command; `BROT301`; `BROT508` for a `cleaning` object;
    /// storage failure.
    pub fn object_update_commands(
        &self,
        caller: &Caller,
        id: ObjectId,
        update: &CommandsUpdate,
    ) -> Result<ObjectSummary, BrotError> {
        require_command_trust(caller, update)?;
        if let Some(argv) = &update.check_command {
            crate::cloud::require_absolute_program(argv)?;
        }
        let now = self.now();
        store::write(self.store, |tx| {
            let current = require_object(tx, id)?;
            refuse_cleaning(current.status, "update", id)?;
            merged(&current, update)?;
            let actor = self.actor(tx, caller, &now)?;
            self.apply_commands(tx, actor, id, update, &now)?;
            summary(tx, &require_object(tx, id)?)
        })
    }

    /// `object clean` (P06 scope; design §11): for a cloud object, return
    /// the stored delete command to print. Nothing runs, nothing is
    /// written, and the status stays as it is: the user runs the command,
    /// then `object mark-cleaned`. Cleaning every other type arrives with
    /// the clean pipeline (P05).
    ///
    /// # Errors
    /// `BROT201` for another type; `BROT301`; `BROT508` for a `cleaning`
    /// object; `BROT503` for a `cleaned`, `gone` or `keep` object, one with
    /// open blockers or `needs_validation`, or one without a delete
    /// command; storage failure.
    pub fn object_clean(&self, id: ObjectId) -> Result<CloudClean, BrotError> {
        store::read(self.store, |r| {
            let row = require_object(r, id)?;
            if row.type_key != "cloud" {
                return Err(usage(format!(
                    "cleaning {} objects is not available yet; this brot cleans only cloud \
                     objects, by printing their delete command",
                    row.type_key
                ))
                .with_hint(format!(
                    "remove it yourself, then run 'brot object mark-cleaned {id}'"
                )));
            }
            refuse_cleaning(row.status, "clean", id)?;
            let refuse = |why: String, hint: String| {
                Err(BrotError::new(ErrorCode::NotCleanable, why).with_hint(hint))
            };
            let view = format!("run 'brot object view {id}'");
            match row.status {
                Status::Cleaned | Status::Gone => {
                    return refuse(format!("{id} is already {}", row.status), view);
                }
                Status::Keep => {
                    return refuse(
                        format!("{id} is pinned (keep)"),
                        format!("unpin it first with 'brot object update {id} --status active'"),
                    );
                }
                _ => {}
            }
            let open = r
                .blockers(Some(id))?
                .iter()
                .filter(|b| b.state == BlockerState::Open)
                .count();
            if open > 0 {
                return refuse(
                    format!(
                        "{id} has {open} open blocker{}",
                        if open == 1 { "" } else { "s" }
                    ),
                    "run 'brot blocker list --mine'".to_owned(),
                );
            }
            if row.needs_validation {
                return refuse(
                    format!("{id} was auto-detected and needs validation first"),
                    format!("check it, then run 'brot object validate {id}'"),
                );
            }
            let Some(argv) = row.commands.delete_command.as_deref().and_then(stored_argv) else {
                return refuse(
                    format!("{id} has no delete command recorded"),
                    format!(
                        "set one with 'brot object update {id} --delete-command \
                         '[\"…\"]'', or delete it yourself and run 'brot object mark-cleaned {id}'"
                    ),
                );
            };
            let (set_by, earlier_human_set_by) = setters(
                &r.actions(Some(id))?,
                "delete_command",
                row.commands.delete_command.as_deref(),
                &Provenance::read(r)?,
            );
            Ok(CloudClean {
                object: summary(r, &row)?,
                command: display_command(&argv),
                delete_command: argv,
                set_by,
                earlier_human_set_by,
                then: format!("brot object mark-cleaned {id}"),
                executed: false,
            })
        })
    }

    /// Run `row`'s check command once and append its `check-run` action in
    /// a write of its own, right after it ends (FR-CLOUD-7f), so the run is
    /// logged even when the caller's own write later refuses. The acting
    /// session is created when `create_session` (as the mark-cleaned write
    /// would create it), else only read, like `doctor` and evaluation.
    ///
    /// # Errors
    /// Storage failure while logging: the result is then not used.
    pub(super) fn run_check(
        &self,
        (port, notice): Runner<'_>,
        caller: &Caller,
        id: ObjectId,
        check: &CheckCommand,
        purpose: &str,
        create_session: bool,
    ) -> Result<Existence, BrotError> {
        let (set_by, earlier) = store::read(self.store, |r| {
            let stored = require_object(r, id)?.commands.check_command;
            Ok(setters(
                &r.actions(Some(id))?,
                "check_command",
                stored.as_deref(),
                &Provenance::read(r)?,
            ))
        })?;
        // A check command no `update` action on this machine set (written
        // into the database file, or matching only an imported action)
        // never runs (P06 review round 2, F3): "recorded or not" is the
        // whole rule.
        let unrecorded = set_by.as_ref().is_none_or(|s| s.imported).then(|| {
            format!(
                "the check command of {id} was not set through brot on this machine (set by: \
                 not recorded); a human must set it again with 'brot object update {id} \
                 --check-command …'"
            )
        });
        // A program that is not an absolute path never runs (F2); either
        // refusal is logged like a run.
        let run = match crate::cloud::program_refusal(&check.argv).or(unrecorded) {
            None => {
                // Say what is about to run and who set it (F3).
                let shown = display_command(&check.argv).unwrap_or_else(|| {
                    format!("(cannot be shown on one line; see 'brot object view {id} -o json')")
                });
                let who = set_by
                    .as_ref()
                    .map_or_else(|| "not recorded".to_owned(), SetBy::describe);
                let mut line = format!("running the check command of {id}: {shown} (set by: {who}");
                if let Some(h) = earlier {
                    line.push_str(&format!("; an earlier one was set by {}", h.describe()));
                }
                line.push(')');
                notice(&line);
                port.run(&check.argv, check.timeout)
            }
            Some(why) => crate::ports::CommandRun {
                exit: crate::ports::CommandExit::Refused(why),
                duration: std::time::Duration::ZERO,
                stdout: String::new(),
                stderr: String::new(),
                truncated: false,
                cwd: None,
                program: None,
            },
        };
        // A signal was already pending: nothing started, so nothing is
        // logged; the operation stops (round 2, N7).
        if run.exit == crate::ports::CommandExit::Cancelled {
            return Err(BrotError::new(
                ErrorCode::Interrupted,
                "interrupted before a check command started; nothing was written",
            ));
        }
        let found = crate::cloud::existence(&run, check.timeout);
        let detail = crate::cloud::run_detail(&check.argv, &run, &found, purpose);
        let now = self.now();
        // Written even with a signal pending, so every run is logged
        // exactly once (FR-CLOUD-7f; P06 review F5).
        store::write_record(self.store, |tx| {
            let actor = if create_session {
                self.actor(tx, caller, &now)?
            } else {
                observed_actor(tx, caller)?
            };
            self.log(tx, actor, Action::CheckRun, Some(id), &detail, &now)
        })?;
        // A signal stopped the run: the operation stops too. It is not "no
        // answer", which would let mark-cleaned clean the object.
        if run.exit == crate::ports::CommandExit::Interrupted {
            return Err(BrotError::new(
                ErrorCode::Interrupted,
                "interrupted while a check command ran; its check-run was recorded and \
                 nothing else was written",
            ));
        }
        Ok(found)
    }
}

/// The cloud objects one evaluation may check (design §11, as built P06):
/// a check command runs only for a cloud object inside the evaluated
/// scope, at most once per call, and only when the call was handed a
/// port.
pub(super) struct CloudChecks<'a> {
    checks: Checks<'a>,
    caller: &'a Caller,
    purpose: &'static str,
    in_scope: BTreeMap<String, ObjectRow>,
    done: RefCell<BTreeMap<ObjectId, Existence>>,
    interrupted: std::cell::Cell<bool>,
}

impl<'a> CloudChecks<'a> {
    /// The cloud objects among `objects` (the evaluated scope).
    pub(super) fn new(
        checks: Checks<'a>,
        caller: &'a Caller,
        purpose: &'static str,
        objects: &[ObjectRow],
    ) -> Self {
        Self {
            checks,
            caller,
            purpose,
            in_scope: objects
                .iter()
                .filter(|o| o.type_key == "cloud")
                .map(|o| (o.locator_key.clone(), o.clone()))
                .collect(),
            done: RefCell::new(BTreeMap::new()),
            interrupted: std::cell::Cell::new(false),
        }
    }

    /// Whether a signal stopped a check command: the call must stop and
    /// write nothing more (P06 review F5).
    pub(super) fn interrupted(&self) -> bool {
        self.interrupted.get()
    }

    /// Whether this call runs check commands.
    pub(super) const fn runs(&self) -> bool {
        matches!(self.checks, Checks::Run(..))
    }

    /// Why this call runs none, when it runs none.
    pub(super) const fn skipped(&self) -> Option<&'static str> {
        match self.checks {
            Checks::Run(..) => None,
            Checks::Skip(why) => Some(why),
        }
    }

    /// `row`'s existence from its check command, or `None` when it has
    /// none (the type's own `locate` applies then). Never fails: a run
    /// that could not be logged is unknown.
    pub(super) fn existence(&self, svc: &Services<'_>, row: &ObjectRow) -> Option<Existence> {
        let check = match CheckCommand::from_stored(&row.commands)? {
            Ok(c) => c,
            Err(why) => return Some(Existence::Unknown(why)),
        };
        let runner = match self.checks {
            Checks::Run(port, notice) => (port, notice),
            Checks::Skip(why) => return Some(Existence::Unknown(why.to_owned())),
        };
        if let Some(found) = self.done.borrow().get(&row.id) {
            return Some(found.clone());
        }
        if self.interrupted.get() {
            return Some(Existence::Unknown("interrupted".to_owned()));
        }
        let found = svc
            .run_check(runner, self.caller, row.id, &check, self.purpose, false)
            .unwrap_or_else(|e| {
                if e.code == ErrorCode::Interrupted {
                    self.interrupted.set(true);
                    return Existence::Unknown("interrupted".to_owned());
                }
                Existence::Unknown(format!(
                    "the check ran, but its check-run entry could not be written ({}); the \
                     answer is not used",
                    e.message
                ))
            });
        self.done.borrow_mut().insert(row.id, found.clone());
        Some(found)
    }

    /// `cloud-gone` for the stored reference (a cloud locator without its
    /// `cloud:` prefix): true when the check command says gone.
    pub(super) fn cloud_gone(&self, svc: &Services<'_>, reference: &str) -> Tri {
        let Some(row) = self.in_scope.get(&format!("cloud:{reference}")) else {
            return Tri::Unknown(format!(
                "no cloud object {reference} is in the evaluated scope; a check command runs \
                 only for objects in scope"
            ));
        };
        match self.existence(svc, row) {
            Some(Existence::Gone) => Tri::True,
            Some(Existence::Exists) => {
                Tri::FalseBecause(format!("the check command of {} says it exists", row.id))
            }
            Some(Existence::Unknown(why)) => Tri::Unknown(why),
            None => Tri::Unknown(format!("{} has no check command", row.id)),
        }
    }
}

#[cfg(test)]
mod tests;
