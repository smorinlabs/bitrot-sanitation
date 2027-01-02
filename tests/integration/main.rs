//! Consolidated integration test binary for the facade crate.

#[cfg(unix)]
#[path = "../support/p05.rs"]
mod p05_support;
#[cfg(unix)]
mod preserve_local;
#[path = "../support/mod.rs"]
mod support;

mod cli;
mod cli_calling_session;
#[cfg(unix)]
mod cli_cloud;
#[cfg(unix)]
mod cli_cloud_signals;
#[cfg(unix)]
mod cli_doctor;
#[cfg(unix)]
mod cli_evaluate;
#[cfg(unix)]
mod cli_hook;
#[cfg(unix)]
mod cli_hook_refresh;
mod cli_p05;
#[cfg(unix)]
mod cli_possibly_yours;
mod cli_skill;
mod cli_status_filters;
#[cfg(unix)]
mod command_adapter;
mod config;
mod db;
mod db_sqlite;
mod evaluate_adapters;
mod git_types;
#[cfg(unix)]
mod harness_config;
mod hook_adapters;
#[cfg(unix)]
mod hook_bench;
mod hook_context;
mod hook_dispatch;
mod hook_no_commands;
#[cfg(unix)]
mod hook_ports;
#[cfg(unix)]
mod l1b_lifecycle;
#[cfg(unix)]
mod l4_introspect_static;
#[cfg(unix)]
mod l6_hook_v2_and_asset_gen;
#[cfg(unix)]
mod liveness_adapter;
mod migrations;
mod migrations_v16;
#[cfg(unix)]
mod opencode_records;
mod p09_followups;
mod path_types;
#[cfg(unix)]
mod recognize_real;
mod scope_walk;
mod sqlite_bundled;
mod sqlite_interrupt;
mod sqlite_store;
mod traceability;
#[cfg(unix)]
mod watch;
mod workspace_edges;
