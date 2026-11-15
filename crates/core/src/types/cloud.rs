//! `cloud` (design §2, §11; FR-CLOUD-1 to 7):
//! `provider/account-or-project/region/resource-type/resource-id`.
//! P06 adds the stored delete and check commands (design §11).

use super::{
    CheckPorts, Condition, Existence, Locator, ObjectType, ObjectView, PlanPorts, RawLocator, Tri,
    locator, usage,
};
use crate::clean::{CleanPlan, Effect, TypeCheck};
use crate::config::DeleteMode;
use crate::error::BrotError;
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, Ports};

/// A cloud resource.
#[derive(Debug, Clone, Copy)]
pub struct CloudType;

impl ObjectType for CloudType {
    fn key(&self) -> &'static str {
        "cloud"
    }

    /// The first four `/`-separated parts are the provider, account or
    /// project, region, and resource type; the rest is the resource ID,
    /// which may itself contain `/`.
    fn canonicalize(&self, raw: &RawLocator, _ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let s = raw.input.trim();
        let parts: Vec<&str> = s.splitn(5, '/').collect();
        let [provider, account, region, kind, id] = parts.as_slice() else {
            return Err(usage(format!(
                "'{s}' is not a cloud locator \
                 (expected provider/account/region/resource-type/resource-id)"
            )));
        };
        if parts.iter().any(|p| p.trim().is_empty() || *p != p.trim()) {
            return Err(usage(format!(
                "every part of cloud locator '{s}' must be non-empty, without surrounding spaces"
            )));
        }
        Ok(locator(
            "cloud",
            None,
            s,
            [
                ("provider", (*provider).to_owned()),
                ("account", (*account).to_owned()),
                ("region", (*region).to_owned()),
                ("resource_type", (*kind).to_owned()),
                ("resource_id", (*id).to_owned()),
            ],
        ))
    }

    fn locate(&self, _loc: &Locator, _ports: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Unknown(
            "no check command is registered".to_owned(),
        ))
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::CloudGone]
    }

    /// The type itself runs no check command: `cloud-gone` is answered by
    /// the service, which holds the command and runs it only where design
    /// §11 allows (FR-CLOUD-6). Reached directly, the answer is unknown.
    fn evaluate(&self, cond: &Condition<'_>, _ports: &EvalPorts<'_>) -> Tri {
        if cond.kind != ConditionKind::CloudGone {
            return super::not_declared(self.key(), cond.kind);
        }
        Tri::Unknown("no check command is registered".to_owned())
    }

    /// None (design §6.2): brot never deletes a cloud resource.
    fn check(
        &self,
        _obj: &ObjectView<'_>,
        _ports: &CheckPorts<'_>,
    ) -> Result<TypeCheck, BrotError> {
        Ok(TypeCheck::pass())
    }

    /// `PrintCommand` only (FR-CLOUD-3, design §11): the stored delete
    /// command, which brot prints and never runs; brot takes no claim and
    /// writes no status. The person runs it, then `object mark-cleaned`.
    ///
    /// # Errors
    /// `BROT503` when the object has no delete command (one registered
    /// before P06): there is nothing to print.
    fn plan_clean(
        &self,
        obj: &ObjectView<'_>,
        _mode: DeleteMode,
        _ports: &PlanPorts<'_>,
    ) -> Result<CleanPlan, BrotError> {
        let id = obj.id;
        let Some(argv) = obj
            .commands
            .delete_command
            .as_deref()
            .and_then(crate::cloud::stored_argv)
        else {
            return Err(BrotError::new(
                crate::error::ErrorCode::NotCleanable,
                format!("{id} has no delete command recorded"),
            )
            .with_hint(format!(
                "set one with 'brot object update {id} --delete-command \
                 '[\"…\"]'', or delete it yourself and run 'brot object mark-cleaned {id}'"
            )));
        };
        Ok(CleanPlan::only(Effect::PrintCommand {
            argv,
            then: format!("brot object mark-cleaned {id}"),
        }))
    }
}
