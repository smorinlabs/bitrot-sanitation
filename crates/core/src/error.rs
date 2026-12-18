//! The `BROT` error catalog and exit taxonomy (design §14, R67, R6.1).

/// Process exit status classes (CLI Design Standard R6.1).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Success.
    Ok = 0,
    /// Generic runtime failure.
    Runtime = 1,
    /// Usage or parse error.
    Usage = 2,
    /// Not found.
    NotFound = 3,
    /// Authentication or authorization required.
    Auth = 4,
    /// Conflict or refused by policy.
    Conflict = 5,
    /// Interrupted by SIGINT.
    Interrupted = 130,
    /// Terminated by SIGTERM.
    Terminated = 143,
    /// Hung up by SIGHUP (128 + 1).
    HangUp = 129,
}

impl Exit {
    /// The numeric process exit status.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Stable error codes. Append-only: a code is never renamed, reassigned, or
/// removed. The hundreds digit equals the exit code for 1xx–5xx.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// Unexpected failure; a crash record is written.
    Unexpected,
    /// I/O failure during an effect.
    Io,
    /// Network or transport failure (`git fetch`/`push`, `gh`).
    Transport,
    /// External tool failed (`git`, `gh`, check command).
    ExternalTool,
    /// Config unreadable, or migration backup failed.
    ConfigUnreadable,
    /// Usage or parse error.
    Usage,
    /// Config does not parse.
    ConfigParse,
    /// Config value invalid or not allowed at that layer.
    ConfigInvalid,
    /// Consent needed but prompting unavailable.
    ConsentUnavailable,
    /// Object, session, or blocker not found.
    NotFound,
    /// `gh` not authenticated.
    GhUnauthenticated,
    /// Trust level not allowed for this action.
    TrustRefused,
    /// Database schema newer than this binary.
    SchemaTooNew,
    /// Stored status was stale; clean refused.
    StaleStatus,
    /// Not cleanable: blockers, `needs_validation`, or `keep`.
    NotCleanable,
    /// Type check refused (overridable).
    TypeCheckRefused,
    /// Deny list (never overridable).
    DenyList,
    /// Sanity pass refused (overridable).
    SanityRefused,
    /// Remote branch moved, or restore target occupied.
    TargetMoved,
    /// Object is being cleaned, or its cleanability changed before the claim.
    CleanClaimRefused,
    /// Interrupted by SIGINT.
    Interrupted,
    /// Terminated by SIGTERM.
    Terminated,
    /// Hung up by SIGHUP (P06 review F5).
    HangUp,
    /// Something changed since it was checked (P05): a locator's form, the
    /// walk of a root, a quarantine item's identity, or a restore target's
    /// volume (design §9, §14).
    TargetChanged,
}

impl ErrorCode {
    /// Every code, in registration order.
    pub const ALL: &'static [ErrorCode] = &[
        ErrorCode::Unexpected,
        ErrorCode::Io,
        ErrorCode::Transport,
        ErrorCode::ExternalTool,
        ErrorCode::ConfigUnreadable,
        ErrorCode::Usage,
        ErrorCode::ConfigParse,
        ErrorCode::ConfigInvalid,
        ErrorCode::ConsentUnavailable,
        ErrorCode::NotFound,
        ErrorCode::GhUnauthenticated,
        ErrorCode::TrustRefused,
        ErrorCode::SchemaTooNew,
        ErrorCode::StaleStatus,
        ErrorCode::NotCleanable,
        ErrorCode::TypeCheckRefused,
        ErrorCode::DenyList,
        ErrorCode::SanityRefused,
        ErrorCode::TargetMoved,
        ErrorCode::CleanClaimRefused,
        ErrorCode::Interrupted,
        ErrorCode::Terminated,
        ErrorCode::HangUp,
        ErrorCode::TargetChanged,
    ];

    /// The stable code string, for example `BROT503`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Unexpected => "BROT000",
            ErrorCode::Io => "BROT101",
            ErrorCode::Transport => "BROT102",
            ErrorCode::ExternalTool => "BROT103",
            ErrorCode::ConfigUnreadable => "BROT104",
            ErrorCode::Usage => "BROT201",
            ErrorCode::ConfigParse => "BROT202",
            ErrorCode::ConfigInvalid => "BROT203",
            ErrorCode::ConsentUnavailable => "BROT205",
            ErrorCode::NotFound => "BROT301",
            ErrorCode::GhUnauthenticated => "BROT401",
            ErrorCode::TrustRefused => "BROT402",
            ErrorCode::SchemaTooNew => "BROT501",
            ErrorCode::StaleStatus => "BROT502",
            ErrorCode::NotCleanable => "BROT503",
            ErrorCode::TypeCheckRefused => "BROT504",
            ErrorCode::DenyList => "BROT505",
            ErrorCode::SanityRefused => "BROT506",
            ErrorCode::TargetMoved => "BROT507",
            ErrorCode::CleanClaimRefused => "BROT508",
            ErrorCode::Interrupted => "BROT901",
            ErrorCode::Terminated => "BROT902",
            ErrorCode::HangUp => "BROT903",
            ErrorCode::TargetChanged => "BROT509",
        }
    }

    /// Whether a signal stopped the command: SIGINT, SIGTERM or SIGHUP
    /// (`BROT901` to `BROT903`). All three are handled alike everywhere.
    #[must_use]
    pub const fn is_signal(self) -> bool {
        matches!(
            self,
            ErrorCode::Interrupted | ErrorCode::Terminated | ErrorCode::HangUp
        )
    }

    /// The exit class this code maps to.
    #[must_use]
    pub const fn exit(self) -> Exit {
        match self {
            ErrorCode::Unexpected
            | ErrorCode::Io
            | ErrorCode::Transport
            | ErrorCode::ExternalTool
            | ErrorCode::ConfigUnreadable => Exit::Runtime,
            ErrorCode::Usage
            | ErrorCode::ConfigParse
            | ErrorCode::ConfigInvalid
            | ErrorCode::ConsentUnavailable => Exit::Usage,
            ErrorCode::NotFound => Exit::NotFound,
            ErrorCode::GhUnauthenticated | ErrorCode::TrustRefused => Exit::Auth,
            ErrorCode::SchemaTooNew
            | ErrorCode::StaleStatus
            | ErrorCode::NotCleanable
            | ErrorCode::TypeCheckRefused
            | ErrorCode::DenyList
            | ErrorCode::SanityRefused
            | ErrorCode::TargetMoved
            | ErrorCode::CleanClaimRefused
            | ErrorCode::TargetChanged => Exit::Conflict,
            ErrorCode::Interrupted => Exit::Interrupted,
            ErrorCode::Terminated => Exit::Terminated,
            ErrorCode::HangUp => Exit::HangUp,
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One structured denial item attached to a grouped `BROT505` failure (P25).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DenialDetail {
    /// Machine-readable reason tag (e.g. `primary-repository`, `bare-repository`,
    /// `repository-hazard`, `alternates-borrower`, `project-config`).
    pub reason: String,
    /// Path that triggered this denial.
    pub path: String,
    /// Human-readable explanation for this denial.
    pub detail: String,
}

/// Structured diagnostic payload attached to an error when applicable (P25).
/// Omitted from JSON envelopes when absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ErrorDetails {
    /// Distinct machine-readable reason tags present across all denials.
    pub reasons: Vec<String>,
    /// Total number of independent denials found (may exceed `denials.len()` when capped).
    pub total: usize,
    /// Individual denial items, capped for readability.
    pub denials: Vec<DenialDetail>,
}

/// A classified failure: a stable code, a message, an optional hint, and
/// optional structured details.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct BrotError {
    /// The stable code.
    pub code: ErrorCode,
    /// One-line human message.
    pub message: String,
    /// Optional next step for the reader.
    pub hint: Option<String>,
    /// Optional structured diagnostic details (for JSON envelopes).
    pub details: Option<Box<ErrorDetails>>,
}

impl BrotError {
    /// A failure with no hint.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            details: None,
        }
    }

    /// Attach a hint.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Attach structured details.
    #[must_use]
    pub fn with_details(mut self, details: ErrorDetails) -> Self {
        self.details = Some(Box::new(details));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P01-TS04: the pinned rows. Changing or removing a row fails this
    /// test; only appends are allowed (design §14).
    const PINNED: &[(&str, u8)] = &[
        ("BROT000", 1),
        ("BROT101", 1),
        ("BROT102", 1),
        ("BROT103", 1),
        ("BROT104", 1),
        ("BROT201", 2),
        ("BROT202", 2),
        ("BROT203", 2),
        ("BROT205", 2),
        ("BROT301", 3),
        ("BROT401", 4),
        ("BROT402", 4),
        ("BROT501", 5),
        ("BROT502", 5),
        ("BROT503", 5),
        ("BROT504", 5),
        ("BROT505", 5),
        ("BROT506", 5),
        ("BROT507", 5),
        ("BROT508", 5),
        ("BROT901", 130),
        ("BROT902", 143),
        ("BROT903", 129),
        ("BROT509", 5),
    ];

    #[test]
    fn pinned_rows_are_stable() {
        let actual: Vec<(&str, u8)> = ErrorCode::ALL
            .iter()
            .map(|c| (c.as_str(), c.exit().code()))
            .collect();
        assert_eq!(&actual[..PINNED.len()], PINNED);
    }

    #[test]
    fn codes_are_unique_and_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for code in ErrorCode::ALL {
            let s = code.as_str();
            assert!(seen.insert(s), "duplicate code {s}");
            assert_eq!(s.len(), 7, "{s}");
            assert!(
                s.starts_with("BROT") && s[4..].bytes().all(|b| b.is_ascii_digit()),
                "{s}"
            );
        }
    }

    #[test]
    fn hundreds_digit_matches_exit_for_1xx_to_5xx() {
        for code in ErrorCode::ALL {
            let hundreds = code.as_str().as_bytes()[4] - b'0';
            if (1..=5).contains(&hundreds) {
                assert_eq!(hundreds, code.exit().code(), "{code}");
            }
        }
    }
}
