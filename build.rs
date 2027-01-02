//! Compiles build facts into the binary: `BROT_COMMIT` and `BROT_BUILT`.
use std::process::Command;

const DEV_COMMIT: &str = "dev";
const DEV_BUILT: &str = "1970-01-01T00:00:00Z";

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-env-changed=BROT_EMBED_BUILD_INFO");

    let profile = std::env::var("PROFILE").unwrap_or_default();
    let source_date_epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .filter(|s| !s.is_empty());
    let embed_requested = std::env::var("BROT_EMBED_BUILD_INFO")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0");

    // In everyday dev/test builds, emit stable constants and do not watch
    // `logs/HEAD` so commits, checkouts, and resets never invalidate the root
    // crate and relink all integration binaries. Release/profiling builds and
    // explicit `SOURCE_DATE_EPOCH` / `BROT_EMBED_BUILD_INFO=1` embeds keep the
    // real 12-char commit SHA and UTC build timestamp.
    if matches!(profile.as_str(), "debug" | "debugging")
        && source_date_epoch.is_none()
        && !embed_requested
    {
        println!("cargo:rustc-env=BROT_COMMIT={DEV_COMMIT}");
        println!("cargo:rustc-env=BROT_BUILT={DEV_BUILT}");
        return;
    }

    let commit = git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    // Rebuild when HEAD moves (a commit, checkout, or reset appends to logs/HEAD).
    if let Some(log) = git(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "logs/HEAD",
    ]) {
        println!("cargo:rerun-if-changed={log}");
    }

    // Reproducible builds set SOURCE_DATE_EPOCH; otherwise use the current time.
    let built = source_date_epoch
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .and_then(|secs| jiff::Timestamp::from_second(secs).ok())
        .unwrap_or_else(jiff::Timestamp::now);

    println!("cargo:rustc-env=BROT_COMMIT={commit}");
    println!(
        "cargo:rustc-env=BROT_BUILT={}",
        built.strftime("%Y-%m-%dT%H:%M:%SZ")
    );
}
