//! `custom` (design §2): a subtype plus a caller-supplied exact string.

use super::{Existence, Locator, ObjectType, RawLocator, locator, usage};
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
}
