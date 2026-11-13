//! `brot` domain core: models, ports, services, and the error catalog.
//!
//! This crate writes to no process stream, installs no signal handler, and
//! reads no environment (R67 layering; design §1.3).

pub mod error;

pub use error::{BrotError, ErrorCode, Exit};
