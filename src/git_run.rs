//! `GitRunner`: the bounded git child of design §6.2 ("GitCli rules":
//! environment, `-c` options, process group, time limit, reaping). Lane C1
//! builds it and moves the existing `GitCli` calls onto it.

use std::io;

use bitrot_sanitation_core::ports::{GitCall, GitOutput, GitRunPort};

/// Runs git children.
#[derive(Debug, Default, Clone, Copy)]
pub struct GitRunner;

impl GitRunPort for GitRunner {
    fn run(&self, _call: &GitCall<'_>) -> io::Result<GitOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the clean git runner is not built yet (P05)",
        ))
    }

    fn alternates_env_set(&self) -> bool {
        std::env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES").is_some_and(|v| !v.is_empty())
    }
}
