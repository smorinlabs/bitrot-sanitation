//! `check` and `plan_clean` of `pr` (design §6.2): stage 5 reads the state
//! with `ForgeEffects::pr_view`. Lane C1.

use super::model::{CleanPlan, Effect, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{ForgeFailure, PrState};
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The `BrotError` of a forge failure: `BROT401`, `BROT102` or `BROT103`.
#[must_use]
pub fn forge_error(what: &str, f: &ForgeFailure) -> BrotError {
    let e = BrotError::new(f.code(), format!("{what}: {}", f.message()));
    if f.code() == ErrorCode::GhUnauthenticated {
        e.with_hint("run: gh auth login")
    } else {
        e
    }
}

/// The type check of a PR: none, since closing is reversible.
///
/// # Errors
/// None.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Ok(TypeCheck::pass())
}

/// `GhPrClose` for an open PR, `MarkOnly` for a merged or closed one.
///
/// # Errors
/// `BROT102`, `BROT103` or `BROT401` from the state read.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    let url = obj.locator.fields.get("url").cloned().ok_or_else(|| {
        BrotError::new(
            ErrorCode::Unexpected,
            format!("{} is not a pull request locator", obj.locator.display()),
        )
    })?;
    let state = ports
        .forge
        .pr_view(&url)
        .map_err(|f| forge_error(&format!("reading the state of {url}"), &f))?;
    Ok(CleanPlan::only(match state {
        PrState::Open => Effect::GhPrClose { url },
        PrState::Merged | PrState::Closed => Effect::MarkOnly,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::clean::model::End;
    use crate::fakes::{HostCall, RecordingHost};
    use crate::model::{ObjectId, Status};
    use crate::types::contract::ContractWorld;
    use crate::types::{ExecCx, Locator};

    const URL: &str = "https://github.com/o/r/pull/7";

    fn locator() -> Locator {
        Locator {
            type_key: "pr",
            subtype: None,
            key: format!("pr:{URL}"),
            fields: BTreeMap::from([("url".to_owned(), URL.to_owned())]),
        }
    }

    fn plan(w: &ContractWorld) -> Result<CleanPlan, BrotError> {
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(3),
            locator: &loc,
            stored: Status::Active,
        };
        assert!(check(&obj, &w.check_ports()).unwrap().passes());
        plan_clean(&obj, &w.plan_ports())
    }

    fn execute(
        w: &ContractWorld,
        p: CleanPlan,
        host: &RecordingHost,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let ports = w.clean_ports();
        let cx = ExecCx {
            ports: &ports,
            host,
            object: ObjectId(3),
            type_key: "pr",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        crate::clean::effects::run(&p.approve(&[]), &cx)
    }

    #[test]
    fn an_open_pr_is_closed_and_a_finished_one_is_marked() {
        let w = ContractWorld::default();
        w.forge_effects.pr(URL, PrState::Open);
        let p = plan(&w).unwrap();
        assert_eq!(p.effects, [Effect::GhPrClose { url: URL.into() }]);
        assert_eq!(p.mode, None);
        let host = RecordingHost::new();
        let out = execute(&w, p, &host).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(
            w.forge_effects.calls(),
            [
                ("view".to_owned(), URL.to_owned()),
                ("close".to_owned(), URL.to_owned())
            ]
        );
        assert!(host.calls().contains(&HostCall::Checkpoint(
            crate::clean::Checkpoint::AfterPrClose
        )));

        for state in [PrState::Merged, PrState::Closed] {
            let w = ContractWorld::default();
            w.forge_effects.pr(URL, state);
            assert_eq!(plan(&w).unwrap().effects, [Effect::MarkOnly]);
        }
    }

    /// P05-TS23 and step 10c: `gh` failures keep their codes.
    #[test]
    fn forge_failures_keep_their_codes() {
        for (f, code) in [
            (
                ForgeFailure::Unauthenticated("login".into()),
                ErrorCode::GhUnauthenticated,
            ),
            (
                ForgeFailure::Network("stopped at the limit".into()),
                ErrorCode::Transport,
            ),
            (ForgeFailure::Tool("odd".into()), ErrorCode::ExternalTool),
        ] {
            let w = ContractWorld::default();
            w.forge_effects.fail(f.clone());
            assert_eq!(plan(&w).unwrap_err().code, code);

            let w = ContractWorld::default();
            w.forge_effects.pr(URL, PrState::Open);
            let p = plan(&w).unwrap();
            w.forge_effects.fail(f);
            let e = execute(&w, p, &RecordingHost::new()).unwrap_err();
            assert_eq!(e.error.code, code);
            assert!(!e.keep_claim);
        }
    }
}
