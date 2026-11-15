//! The safe-delete pipeline's shared pieces (design §9): the plan model,
//! the walk, the effect interpreter and the seams the P05 lanes fill.
//!
//! Every function a lane has not built yet returns [`not_built`], never a
//! panic, so each lane's tests run from its first commit.

pub mod checkpoint;
pub mod contained;
pub mod deny;
pub mod effects;
pub mod env;
pub mod forge;
pub mod git;
pub mod mode;
pub mod model;
pub mod mounts;
pub mod overrides;
pub mod path_type;
pub mod plan_view;
pub mod quarantine;
pub mod recovery;
pub mod sanity;
pub mod walk;

pub use checkpoint::Checkpoint;
pub use env::CleanEnv;
pub use model::*;

use crate::error::{BrotError, ErrorCode};

/// `BROT000`: `what` belongs to a P05 lane that has not built it yet.
#[must_use]
pub fn not_built(what: &str) -> BrotError {
    BrotError::new(
        ErrorCode::Unexpected,
        format!("{what} is not built yet (P05)"),
    )
}

#[cfg(test)]
mod tests {
    use crate::config::DeleteMode;
    use crate::error::ErrorCode;
    use crate::model::{ObjectId, Status};
    use crate::types::contract::ContractWorld;
    use crate::types::{ObjectView, RawLocator, builtin_registry};

    /// Until a lane builds a type's clean code, its `check` and
    /// `plan_clean` answer "not built" (`BROT000`), never panic.
    #[test]
    fn unbuilt_types_answer_not_built() {
        let w = ContractWorld::default();
        w.fs.file("/w/f");
        let reg = builtin_registry();
        let loc = reg
            .get("file")
            .unwrap()
            .canonicalize(&RawLocator::new("/w/f", "/w"), &w.ports())
            .unwrap();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
        };
        for key in ["file", "directory", "worktree", "branch", "pr"] {
            let t = reg.get(key).unwrap();
            let e = t.check(&obj, &w.check_ports()).unwrap_err();
            assert_eq!(e.code, ErrorCode::Unexpected, "{key}");
            assert!(e.message.contains("not built yet (P05)"), "{key}: {e:?}");
            let e = t
                .plan_clean(&obj, DeleteMode::Quarantine, &w.plan_ports())
                .unwrap_err();
            assert!(e.message.contains("not built yet (P05)"), "{key}: {e:?}");
        }
    }
}
