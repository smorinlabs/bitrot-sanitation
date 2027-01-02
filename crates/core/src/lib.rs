//! `brot` domain core: models, ports, services, and the error catalog.
//!
//! This crate writes to no process stream, installs no signal handler, and
//! reads no environment (R67 layering; design §1.3).

pub mod checks;
pub mod clean;
pub mod cloud;
pub mod config;
pub mod context;
pub mod dbio;
pub mod error;
pub mod fakes;
pub mod fs_contract;
pub mod harness_config;
pub mod harness_spec;
pub mod hook;
pub mod model;
pub mod ports;
pub mod recognize;
pub mod rules;
pub mod service;
pub mod session_env;
pub mod skill;
pub mod status;
pub mod store;
pub mod types;

pub use error::{BrotError, DenialDetail, ErrorCode, ErrorDetails, Exit};

#[cfg(test)]
mod tests {
    /// P02-TS01 against the shipped fake (engine + integration contract suites).
    #[test]
    fn in_memory_store_meets_the_store_contract() {
        crate::store::contract::assert_store_contract(crate::store::InMemoryStore::new);
        crate::hook::contract::assert_integration_store_contract(crate::store::InMemoryStore::new);
    }
}
