//! Consolidated hook-evaluation integration test binary (Layer A + Layer B).

#[path = "../support/mod.rs"]
mod support;

#[cfg(unix)]
mod hook_evals;
