//! `custom` (design §2): a subtype plus a caller-supplied exact string.

use super::{
    CheckPorts, Existence, Locator, ObjectType, ObjectView, PlanPorts, RawLocator, locator, usage,
};
use crate::clean::{CleanPlan, Effect, Refusal, RefusalKey, TypeCheck};
use crate::config::DeleteMode;
use crate::error::BrotError;
use crate::ports::Ports;

/// A free-form object with a subtype.
#[derive(Debug, Clone, Copy)]
pub struct CustomType;

impl ObjectType for CustomType {
    fn key(&self) -> &'static str {
        "custom"
    }

    fn canonicalize(&self, raw: &RawLocator, _ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let subtype = raw
            .subtype
            .as_deref()
            .ok_or_else(|| usage("--type custom needs --subtype"))?;
        if subtype.is_empty() || subtype.contains('/') || subtype.trim() != subtype {
            return Err(usage(format!(
                "invalid subtype '{subtype}': non-empty, no '/', no surrounding spaces"
            )));
        }
        if raw.input.is_empty() {
            return Err(usage("the locator is empty"));
        }
        Ok(locator(
            "custom",
            Some(subtype.to_owned()),
            &format!("{subtype}/{}", raw.input),
            [
                ("subtype", subtype.to_owned()),
                ("value", raw.input.clone()),
            ],
        ))
    }

    fn locate(&self, _loc: &Locator, _ports: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Unknown(
            "a custom object cannot be checked".to_owned(),
        ))
    }

    /// `no-check`: no check command can be registered for a custom object
    /// yet, so a clean needs a human `--force` or `--force-agent` with
    /// `--override BROT504:no-check` (design §6.2, §9.2).
    fn check(&self, obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
        Ok(TypeCheck {
            refusals: vec![Refusal::new(
                RefusalKey::NoCheck,
                format!(
                    "{} has no check command; brot cannot tell whether it is still in use",
                    obj.id
                ),
            )],
            stale_entry: false,
            notes: Vec::new(),
        })
    }

    /// `MarkOnly`: a recorded clean.
    fn plan_clean(
        &self,
        _obj: &ObjectView<'_>,
        _mode: DeleteMode,
        _ports: &PlanPorts<'_>,
    ) -> Result<CleanPlan, BrotError> {
        Ok(CleanPlan::only(Effect::MarkOnly))
    }
}
