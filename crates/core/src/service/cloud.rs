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
use crate::model::{Action, BlockerState, ObjectCommands, ObjectId, ObjectRow, Source, Status};
use crate::ports::CommandPort;
use crate::store::{self, StoreTx};
use crate::types::{Existence, Tri};

/// Whether a call may run check commands (FR-CLOUD-6).
#[derive(Clone, Copy)]
pub enum Checks<'a> {
    /// Run them through this port.
    Run(&'a dyn CommandPort),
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
    /// holds a control or invisible character: P06 review F1).
    pub command: Option<String>,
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
    /// the changed fields; `Ok(false)` when nothing changed.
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
        if next == row.commands {
            return Ok(false);
        }
        let mut detail = serde_json::Map::new();
        if next.delete_command != row.commands.delete_command {
            detail.insert(
                "delete_command".to_owned(),
                argv_value(next.delete_command.as_deref()),
            );
        }
        if next.check_command != row.commands.check_command {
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
            Ok(CloudClean {
                object: summary(r, &row)?,
                command: display_command(&argv),
                delete_command: argv,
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
        port: &dyn CommandPort,
        caller: &Caller,
        id: ObjectId,
        check: &CheckCommand,
        purpose: &str,
        create_session: bool,
    ) -> Result<Existence, BrotError> {
        // A program that is not an absolute path never runs (F2); the
        // refusal is logged like a run.
        let run = match crate::cloud::program_refusal(&check.argv) {
            None => port.run(&check.argv, check.timeout),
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
        matches!(self.checks, Checks::Run(_))
    }

    /// Why this call runs none, when it runs none.
    pub(super) const fn skipped(&self) -> Option<&'static str> {
        match self.checks {
            Checks::Run(_) => None,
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
        let port = match self.checks {
            Checks::Run(port) => port,
            Checks::Skip(why) => return Some(Existence::Unknown(why.to_owned())),
        };
        if let Some(found) = self.done.borrow().get(&row.id) {
            return Some(found.clone());
        }
        if self.interrupted.get() {
            return Some(Existence::Unknown("interrupted".to_owned()));
        }
        let found = svc
            .run_check(port, self.caller, row.id, &check, self.purpose, false)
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
