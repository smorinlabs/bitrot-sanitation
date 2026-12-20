//! The safe-delete pipeline's shared pieces (design §9): the plan model,
//! the walk, the effect interpreter and the seams the P05 lanes fill.
//!
//! Every function a lane has not built yet returns [`not_built`], never a
//! panic, so each lane's tests run from its first commit.

pub mod checkpoint;
pub mod contained;
pub mod deny;
pub mod effects;
pub mod eligibility;
pub mod env;
pub mod forge;
pub mod git;
pub mod ignored;
pub mod mode;
pub mod model;
pub mod mounts;
pub mod overrides;
pub mod path_type;
pub mod plan_view;
pub mod policy;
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
