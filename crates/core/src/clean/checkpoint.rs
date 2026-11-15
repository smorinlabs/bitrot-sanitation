//! The fixed test boundaries of the crash tables (design §8.3, plan §1.1).
//!
//! Each value is one point between two steps that a kill test stops at
//! (`BROT_TEST_CHECKPOINT=<name>:abort|pause` in a debug build) and that an
//! in-process test reaches through `FakeCheckpoints`. The list is fixed by
//! the foundation, so no lane edits this file.

use std::fmt;
use std::str::FromStr;

macro_rules! checkpoints {
    ($($(#[$doc:meta])* $variant:ident => $text:literal),+ $(,)?) => {
        /// A boundary of design §8.3.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Checkpoint {
            $($(#[$doc])* $variant),+
        }

        impl Checkpoint {
            /// Every boundary, in pipeline order.
            pub const ALL: &'static [Checkpoint] = &[$(Checkpoint::$variant),+];

            /// The spelling `BROT_TEST_CHECKPOINT` uses.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Checkpoint::$variant => $text),+
                }
            }
        }

        impl FromStr for Checkpoint {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok(Checkpoint::$variant),)+
                    _ => Err(format!("unknown checkpoint '{s}'")),
                }
            }
        }
    };
}

checkpoints! {
    /// Step 10a: the object's lock is held, nothing is written yet.
    AfterLock => "after-lock",
    /// Step 10a committed: the claim rows, `cleaning`, the `pending` row.
    AfterClaim => "after-claim",
    /// Step 10b passed.
    AfterReverify => "after-reverify",
    /// Capture step 2: the shared area-marker lock is held and the area is
    /// open; its ID is not yet on the row.
    AreaOpened => "area-opened",
    /// Capture step 2: the attempt directory and `record.json` are flushed.
    AfterAttemptDir => "after-attempt-dir",
    /// Capture step 3 committed (`capture_started_at`).
    AfterCaptureStarted => "after-capture-started",
    /// Capture step 4: the rename returned.
    AfterCaptureRename => "after-capture-rename",
    /// Capture step 6 committed (`verified_at`).
    AfterVerified => "after-verified",
    /// `hard` or purge: `destroy_started_at` committed.
    AfterDestroyStarted => "after-destroy-started",
    /// `hard` or purge: part of the payload is deleted.
    MidDestroy => "mid-destroy",
    /// `hard` or purge: the payload, record and directories are deleted.
    AfterDestroy => "after-destroy",
    /// `effect_started_at` committed (before `git worktree remove` or
    /// `trash::delete`).
    AfterEffectStarted => "after-effect-started",
    /// The effect behind `effect_started_at` returned.
    AfterEffect => "after-effect",
    /// The `git update-ref --stdin` transaction committed.
    AfterRefTransaction => "after-ref-transaction",
    /// `gh pr close` returned.
    AfterPrClose => "after-pr-close",
    /// A move back's rename returned; the release is not committed.
    AfterMoveBack => "after-move-back",
    /// Step 10d is about to commit.
    BeforeFinish => "before-finish",
    /// Step 10d committed.
    AfterFinish => "after-finish",
    /// The release is about to commit.
    BeforeRelease => "before-release",
    /// The release committed.
    AfterRelease => "after-release",
    /// `object restore`: `restore_started_at` committed.
    AfterRestoreStarted => "after-restore-started",
    /// `object restore`: the rename returned; the result is not committed.
    AfterRestoreRename => "after-restore-rename",
    /// `quarantine purge`: the record file is removed; the result is not
    /// committed.
    AfterPurgeRecordRemoved => "after-purge-record-removed",
    /// Step 10e or a sweep: about to remove emptied directories.
    BeforeSweep => "before-sweep",
}

impl fmt::Display for Checkpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for c in Checkpoint::ALL {
            assert!(seen.insert(c.as_str()), "duplicate {c}");
            assert_eq!(c.as_str().parse::<Checkpoint>(), Ok(*c));
        }
        assert!("nope".parse::<Checkpoint>().is_err());
    }
}
