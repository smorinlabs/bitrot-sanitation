//! The safe-delete pipeline's shared pieces (design §9): the plan model,
//! the walk, the effect interpreter, quarantine, and recovery.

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
