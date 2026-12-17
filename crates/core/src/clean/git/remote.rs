//! `check` and `plan_clean` of a remote `branch`: print only (design §6.2
//! "Remote branches in P05"). brot deletes no remote branch in P05 (P11);
//! it prints the leased push for a person to run and runs nothing. Lane C1.

use std::path::PathBuf;

use super::branch::{is_symbolic, tip};
use crate::clean::model::{CleanPlan, Effect, Refusal, RefusalKey, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::model::ObjectId;
use crate::types::Locator;
use crate::types::{CheckPorts, ObjectView, PlanPorts};

// Why a paste line is not printed. Every paste line of this plan is
// quoted as `run:` is, by `cloud::display_command`, and withheld by the
// same rule (design §11; P06 review m1).
use crate::cloud::WITHHELD;

/// The remote branch an object names.
struct RemoteBranch {
    common_dir: PathBuf,
    remote: String,
    name: String,
}

impl RemoteBranch {
    fn of(obj: &ObjectView<'_>) -> Result<Self, BrotError> {
        Self::of_locator(obj.locator)
    }

    fn of_locator(locator: &Locator) -> Result<Self, BrotError> {
        let field = |k: &str| locator.fields.get(k).cloned();
        let bad = || {
            BrotError::new(
                ErrorCode::Unexpected,
                format!("{} is not a remote branch locator", locator.display()),
            )
        };
        let name = field("ref")
            .as_deref()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .filter(|n| !n.is_empty())
            .ok_or_else(bad)?
            .to_owned();
        Ok(Self {
            common_dir: PathBuf::from(field("repo").ok_or_else(bad)?),
            remote: field("remote").filter(|r| !r.is_empty()).ok_or_else(bad)?,
            name,
        })
    }

    fn tracking(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.name)
    }

    /// The hint for a missing tracking ref: the fetch that creates it, on
    /// a paste line quoted by `cloud::display_command`, or `mark-cleaned`
    /// when the remote has no such branch.
    fn fetch_hint(&self, id: ObjectId) -> String {
        format!(
            "run: {fetch}; if the remote has no such branch, it is already deleted there: \
             run brot object mark-cleaned {id}",
            fetch = crate::cloud::display_command(&[
                "git".to_owned(),
                "-C".to_owned(),
                self.common_dir.display().to_string(),
                "fetch".to_owned(),
                self.remote.clone(),
                format!(
                    "refs/heads/{n}:refs/remotes/{r}/{n}",
                    n = self.name,
                    r = self.remote
                ),
            ])
            .unwrap_or_else(|| format!("git fetch of the branch from its remote ({WITHHELD})")),
        )
    }
}

/// The hint for a remote branch whose tracking ref is missing (stage 2b
/// and stage 5 give the same one; P14 loose end 2); `None` for any other
/// locator.
#[must_use]
pub fn missing_tracking_hint(locator: &Locator, id: ObjectId) -> Option<String> {
    RemoteBranch::of_locator(locator)
        .ok()
        .map(|b| b.fetch_hint(id))
}

/// Local only (no network): the tracking ref, if present, is not symbolic.
///
/// # Errors
/// `BROT103` when git fails.
pub fn check(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    let b = RemoteBranch::of(obj)?;
    let tracking = b.tracking();
    match is_symbolic(&b.common_dir, &tracking, ports.git)? {
        Some(target) => Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::SymbolicRef,
                message: format!(
                    "the tracking ref {tracking} is a symbolic ref to {target}; brot prints \
                     no push from it"
                ),
                evidence: vec![target],
            }],
            stale_entry: false,
            notes: Vec::new(),
        }),
        None => Ok(TypeCheck::pass()),
    }
}

/// `PrintCommand` with the leased push, its SHA read from the tracking ref
/// now (stage 5). No claim, no backup ref, no status change.
///
/// # Errors
/// `BROT502` when the tracking ref is absent (step 2b normally refuses
/// first); `BROT103` when git fails.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    let b = RemoteBranch::of(obj)?;
    let tracking = b.tracking();
    let Some(sha) = tip(&b.common_dir, &tracking, ports.check.git)? else {
        return Err(BrotError::new(
            ErrorCode::StaleStatus,
            format!(
                "{} has no tracking ref {tracking}, so brot cannot print a leased push",
                obj.id
            ),
        )
        .with_hint(b.fetch_hint(obj.id)));
    };
    let argv = vec![
        "git".to_owned(),
        "push".to_owned(),
        format!("--force-with-lease=refs/heads/{}:{sha}", b.name),
        b.remote.clone(),
        format!(":refs/heads/{}", b.name),
    ];
    let repo = b.common_dir.display().to_string();
    let drop_tracking = crate::cloud::display_command(&[
        "git".to_owned(),
        "-C".to_owned(),
        repo.clone(),
        "update-ref".to_owned(),
        "-d".to_owned(),
        tracking,
        sha,
    ])
    .unwrap_or_else(|| format!("git update-ref -d of the tracking ref ({WITHHELD})"));
    let quoted = crate::cloud::display_command(std::slice::from_ref(&repo)).unwrap_or_else(|| {
        "the repository brot registered (its path cannot be shown on one line)".to_owned()
    });
    let then = format!(
        "brot object mark-cleaned {id}\n\
         brot writes no backup ref for a remote branch and keeps nothing of its commits. \
         Run the push in {quoted}. In a --single-branch clone the tracking ref stays after \
         the push; remove it with: {drop_tracking}",
        id = obj.id,
    );
    Ok(CleanPlan::only(Effect::PrintCommand { argv, then }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::model::{ObjectId, Status};
    use crate::ports::{GitEnd, GitOutput};
    use crate::types::Locator;
    use crate::types::contract::ContractWorld;

    fn locator() -> Locator {
        Locator {
            type_key: "branch",
            subtype: None,
            key: "branch:/r/.git#refs/heads/fix@origin=https://example.invalid/o/r".to_owned(),
            fields: BTreeMap::from([
                ("repo".to_owned(), "/r/.git".to_owned()),
                ("ref".to_owned(), "refs/heads/fix".to_owned()),
                ("remote".to_owned(), "origin".to_owned()),
                ("url".to_owned(), "https://example.invalid/o/r".to_owned()),
            ]),
        }
    }

    fn view(loc: &Locator) -> ObjectView<'_> {
        ObjectView {
            id: ObjectId(14),
            locator: loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        }
    }

    fn exit1() -> GitOutput {
        GitOutput {
            end: GitEnd::Exit(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    /// P05-TS30: the plan prints the leased push with the tracking ref's
    /// SHA and the full ref names, then `mark-cleaned`; it takes no claim,
    /// and nothing but local reads runs.
    #[test]
    fn ts30_the_plan_prints_the_leased_push() {
        let w = ContractWorld::default();
        let sha = "c".repeat(40);
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/fix"], exit1());
        w.git_run.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/remotes/origin/fix^{commit}",
            ],
            GitOutput::ok(format!("{sha}\n")),
        );
        let loc = locator();
        assert!(check(&view(&loc), &w.check_ports()).unwrap().passes());
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        assert!(!plan.claims());
        assert!(plan.git.is_none() && plan.backup_refs.is_empty());
        let Effect::PrintCommand { argv, then } = &plan.effects[0] else {
            panic!("{plan:?}");
        };
        assert_eq!(
            argv.join(" "),
            format!("git push --force-with-lease=refs/heads/fix:{sha} origin :refs/heads/fix")
        );
        assert!(
            then.starts_with("brot object mark-cleaned obj_14\n"),
            "{then}"
        );
        assert!(then.contains("writes no backup ref"), "{then}");
        assert!(then.contains(&format!(
            "git -C /r/.git update-ref -d refs/remotes/origin/fix {sha}"
        )));
        for c in w.git_run.calls() {
            assert_eq!(c.class, crate::ports::GitClass::Read);
            assert!(!["fetch", "push", "update-ref"].contains(&c.args[0].as_str()));
        }
    }

    /// P05-TS30: a symbolic tracking ref refuses at stage 4.
    #[test]
    fn ts30_a_symbolic_tracking_ref_refuses() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["symbolic-ref", "-q", "refs/remotes/origin/fix"],
            GitOutput::ok("refs/remotes/origin/main\n"),
        );
        let loc = locator();
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::SymbolicRef]);
    }

    /// P05-TS30: no tracking ref, no command: `BROT502` with the fetch
    /// that creates it.
    #[test]
    fn ts30_no_tracking_ref_no_command() {
        let w = ContractWorld::default();
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit1());
        let loc = locator();
        let e = plan_clean(&view(&loc), &w.plan_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::StaleStatus);
        assert!(
            e.hint
                .unwrap()
                .contains("git -C /r/.git fetch origin refs/heads/fix:refs/remotes/origin/fix")
        );
    }

    fn named(name: &str) -> Locator {
        let mut loc = locator();
        loc.fields
            .insert("ref".to_owned(), format!("refs/heads/{name}"));
        loc
    }

    /// P06 review m1: every paste line of a remote branch's plan (the
    /// `then:` update-ref line and the fetch hint, beside `run:`) uses the
    /// quoting of `cloud::display_command`, and is withheld, as `run:` is,
    /// when an argument holds a character outside printable ASCII.
    #[test]
    fn every_paste_line_uses_one_quoting_and_one_withholding_rule() {
        let sha = "c".repeat(40);
        let w = ContractWorld::default();
        w.git_run.on(&["symbolic-ref", "-q"], exit1());
        w.git_run.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(format!("{sha}\n")),
        );
        let loc = named("we!rd");
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        let Effect::PrintCommand { then, .. } = &plan.effects[0] else {
            panic!("{plan:?}");
        };
        assert!(
            then.contains(&format!(
                "remove it with: git -C /r/.git update-ref -d 'refs/remotes/origin/we!rd' {sha}"
            )),
            "{then}"
        );

        let loc = named("caf\u{e9}");
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        let Effect::PrintCommand { argv, then } = &plan.effects[0] else {
            panic!("{plan:?}");
        };
        assert_eq!(
            crate::cloud::display_command(argv),
            None,
            "run: is withheld"
        );
        assert!(then.is_ascii(), "{then}");
        assert!(!then.contains("update-ref -d refs"), "{then}");
        assert!(then.contains("cannot be shown on one line"), "{then}");

        let w = ContractWorld::default();
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit1());
        let hint = |name: &str| {
            plan_clean(&view(&named(name)), &w.plan_ports())
                .unwrap_err()
                .hint
                .unwrap()
        };
        let h = hint("we!rd");
        assert!(
            h.contains("git -C /r/.git fetch origin 'refs/heads/we!rd:refs/remotes/origin/we!rd'"),
            "{h}"
        );
        let h = hint("caf\u{e9}");
        assert!(h.is_ascii(), "{h}");
        assert!(h.contains("cannot be shown on one line"), "{h}");
    }
}
