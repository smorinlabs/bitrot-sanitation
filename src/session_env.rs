//! Keeps the shell's session out of `brot`'s background children.

use std::ffi::OsString;
use std::process::Command;

use bitrot_sanitation_core::session_env::{in_goose, names_calling_session};

/// Remove every variable in `inherited` that can name a calling session from
/// the environment `cmd` starts with. Pass [`std::env::vars_os`].
///
/// A background child works for the whole machine, or for the one session its
/// arguments name, so the session of the shell that started it must not count.
pub fn remove_session_env(
    cmd: &mut Command,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) {
    let inherited: Vec<(OsString, OsString)> = inherited.into_iter().collect();
    let in_goose = in_goose(|key| {
        inherited
            .iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| value.to_str().map(str::to_owned))
    });
    for (name, _) in &inherited {
        if name
            .to_str()
            .is_some_and(|n| names_calling_session(n, in_goose))
        {
            cmd.env_remove(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn removed(inherited: &[(&str, &str)]) -> Vec<String> {
        let mut cmd = Command::new("true");
        remove_session_env(
            &mut cmd,
            inherited.iter().map(|(k, v)| (k.into(), v.into())),
        );
        cmd.get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_background_child_loses_the_session_and_nothing_else() {
        let shell = [
            ("AGENT_SESSION_ID", "a1"),
            ("BROT_DB", "/tmp/brot.db"),
            ("BROT_SESSION", "codex:x1"),
            ("CURSOR_CONVERSATION_ID", "u1"),
            ("PATH", "/bin"),
            ("PROGRAM_LINEAGE_ANCESTORS", "codex:x0"),
            ("PROGRAM_LINEAGE_ID", "x1"),
        ];
        assert_eq!(
            removed(&shell),
            [
                "BROT_SESSION",
                "CURSOR_CONVERSATION_ID",
                "PROGRAM_LINEAGE_ANCESTORS",
                "PROGRAM_LINEAGE_ID",
            ]
        );
    }

    #[test]
    fn inside_goose_its_session_goes_and_its_marker_stays() {
        assert_eq!(
            removed(&[("AGENT_SESSION_ID", "g1"), ("GOOSE_TERMINAL", "1")]),
            ["AGENT_SESSION_ID"]
        );
    }
}
