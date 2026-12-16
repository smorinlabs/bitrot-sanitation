//! `check` and `plan_clean` of `file` and `directory` (design §6.2). Lane B.

use std::path::PathBuf;

use super::model::{CleanPlan, Effect, PlannedCapture, Root, TypeCheck};
use super::quarantine::layout::area_for as layout_area_for;
use crate::config::DeleteMode;
use crate::error::{BrotError, ErrorCode};
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The type check of a path object: the sanity pass (stage 6) does the
/// work, so it always passes.
///
/// # Errors
/// As `ObjectType::check`.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Ok(TypeCheck::pass())
}

fn root_of(obj: &ObjectView<'_>) -> Result<PathBuf, BrotError> {
    let p = obj
        .locator
        .fields
        .get("path")
        .map(PathBuf::from)
        .unwrap_or_default();
    if !p.is_absolute() || p.file_name().is_none() {
        return Err(BrotError::new(
            ErrorCode::Usage,
            format!(
                "{}: not an absolute path with a final component",
                p.display()
            ),
        ));
    }
    Ok(p)
}

/// `Quarantine`, `Trash` or `Unlink` of the root, per mode. A capture
/// plans the central area when the root's parent is on its volume, and the
/// beside-item area otherwise (design §9.5 "Which area").
///
/// # Errors
/// As `ObjectType::plan_clean`: `BROT101` when the parent cannot be read.
pub fn plan_clean(
    obj: &ObjectView<'_>,
    mode: DeleteMode,
    ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    let root = root_of(obj)?;
    let effect = match mode {
        DeleteMode::Quarantine => Effect::Quarantine { root: root.clone() },
        DeleteMode::Hard => Effect::Unlink { root: root.clone() },
        DeleteMode::Trash => Effect::Trash { root: root.clone() },
        other => {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!(
                    "delete mode '{}' is not valid for '{}' objects",
                    other.as_str(),
                    obj.locator.type_key
                ),
            ));
        }
    };
    let captures = if mode == DeleteMode::Trash {
        Vec::new()
    } else {
        let (area, area_dir) = layout_area_for(ports.check.at, ports.check.env, &root)?;
        vec![PlannedCapture {
            root: root.clone(),
            area,
            area_dir,
            machine_id: ports.machine_id.to_owned(),
        }]
    };
    let mut plan = CleanPlan::only(effect);
    plan.roots = vec![Root {
        path: root,
        must_be_absent: false,
    }];
    plan.captures = captures;
    plan.mode = Some(mode);
    plan.lists.restore_command =
        (mode == DeleteMode::Quarantine).then(|| format!("brot object restore {}", obj.id));
    Ok(plan)
}
