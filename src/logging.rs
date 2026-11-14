//! Logging (design §14, R58; P02-T06): one `tracing` subscriber on stderr.
//! The hook-mode file sink is installed by `crate::hook` instead (P04).

use bitrot_sanitation_cli::LogLevel;

/// The filter directive: a `-q`/`-v`/`--debug` flag wins, then
/// `BROT_LOG_LEVEL`, then `warn` (R5.1 precedence).
#[must_use]
pub fn directive(flag: Option<LogLevel>, env: Option<&str>) -> String {
    let from_flag = |l: LogLevel| {
        match l {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
        .to_owned()
    };
    match (flag, env.map(str::trim).filter(|v| !v.is_empty())) {
        (Some(l), _) => from_flag(l),
        (None, Some(v)) => v.to_owned(),
        (None, None) => "warn".to_owned(),
    }
}

/// Install the stderr subscriber once. A second call, or an invalid
/// `BROT_LOG_LEVEL`, falls back without failing the command.
pub fn init(flag: Option<LogLevel>) {
    let env = std::env::var("BROT_LOG_LEVEL").ok();
    let filter = tracing_subscriber::EnvFilter::try_new(directive(flag, env.as_deref()))
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_target(false)
        .without_time()
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_beat_the_environment_which_beats_the_default() {
        assert_eq!(directive(None, None), "warn");
        assert_eq!(directive(None, Some(" ")), "warn");
        assert_eq!(directive(None, Some("debug")), "debug");
        assert_eq!(directive(Some(LogLevel::Error), Some("debug")), "error");
        assert_eq!(directive(Some(LogLevel::Trace), None), "trace");
    }
}
