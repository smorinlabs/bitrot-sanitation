//! `PrintCommand`: brot runs nothing (design §6.2: `cloud`, a remote
//! `branch`). The command is returned for the caller to print. Lane C1
//! owns this file after the foundation.

use super::Step;

pub(super) fn run(argv: &[String], then: &str) -> Step {
    Step::Done(serde_json::json!({ "command": argv, "then": then }))
}
