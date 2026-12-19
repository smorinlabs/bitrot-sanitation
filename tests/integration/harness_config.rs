//! P04-T05: the read-only harness configuration adapter against fixture
//! files under the test's temp directory, never the real home directory.
//! Every state per harness: declared and trusted, declared and not trusted,
//! not declared, unreadable, malformed. No file is written, and no
//! reason quotes a file's content.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bitrot_sanitation::harness_config::HarnessConfigFiles;
use bitrot_sanitation_core::harness_config::{ConsentBlockCause, Declaration, HookConfig, Trust};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::HarnessConfigPort;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/harness-config");
const SECRET: &str = "fixture-secret-do-not-print";

/// Copy the fixture tree to a fresh temp dir, with `{{ROOT}}` replaced by
/// each harness's directory there.
fn fixture_tree(label: &str) -> PathBuf {
    fn copy(from: &Path, to: &Path, root: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let dst = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy(&e.path(), &dst, root);
            } else {
                let text = std::fs::read_to_string(e.path()).unwrap();
                std::fs::write(&dst, text.replace("{{ROOT}}", &root.display().to_string()))
                    .unwrap();
            }
        }
    }
    let dir = support::temp_dir(label);
    for h in [
        "claude-code",
        "codex",
        "muse",
        "opencode",
        "antigravity",
        "borg1",
        "pi",
        "deepseek-harness",
    ] {
        let to = dir.join(h);
        copy(&Path::new(FIXTURES).join(h), &to, &to);
    }
    dir
}

/// The adapter over `dir`, with every location variable pointing into it.
fn adapter(dir: &Path) -> HarnessConfigFiles {
    let vars: BTreeMap<&str, OsString> = [
        ("HOME", dir.join("home")),
        ("CLAUDE_CONFIG_DIR", dir.join("claude-code")),
        ("CODEX_HOME", dir.join("codex")),
        ("XDG_CONFIG_HOME", dir.join("muse").join("config-root")),
        ("XDG_DATA_HOME", dir.join("muse").join("data-root")),
        ("OPENCODE_CONFIG_DIR", dir.join("opencode")),
        ("PI_CODING_AGENT_DIR", dir.join("pi")),
        ("DSH_HOME", dir.join("deepseek-harness")),
    ]
    .into_iter()
    .map(|(k, v)| (k, v.into_os_string()))
    .collect();
    // Muse's directories are `$XDG_CONFIG_HOME/muse` and `$XDG_DATA_HOME/muse`.
    let muse = dir.join("muse");
    std::fs::create_dir_all(muse.join("config-root")).unwrap();
    std::fs::create_dir_all(muse.join("data-root")).unwrap();
    for (link, target) in [("config-root/muse", "config"), ("data-root/muse", "data")] {
        let link = muse.join(link);
        if std::fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(muse.join(target), link).unwrap();
        }
    }
    // Antigravity's global directory is `$HOME/.gemini/config`.
    let agy_src = dir.join("antigravity");
    if agy_src.exists() {
        let gemini = dir.join("home/.gemini");
        std::fs::create_dir_all(&gemini).unwrap();
        let link = gemini.join("config");
        if std::fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(&agy_src, link).unwrap();
        }
    }
    // Borg One's global directory is `$HOME/.borg1`.
    let borg1_src = dir.join("borg1");
    if borg1_src.exists() {
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let link = home.join(".borg1");
        if std::fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(&borg1_src, link).unwrap();
        }
    }
    HarnessConfigFiles::from_env(|k| vars.get(k).cloned())
}

/// Every file under `dir` with its bytes and mode.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            let mode = std::fs::symlink_metadata(&d).unwrap().permissions().mode();
            out.insert(d, (Vec::new(), mode));
            continue;
        };
        for e in entries {
            let p = e.unwrap().path();
            let meta = std::fs::symlink_metadata(&p).unwrap();
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                let bytes = std::fs::read(&p).unwrap_or_default();
                out.insert(p, (bytes, meta.permissions().mode()));
            } else {
                out.insert(p, (Vec::new(), meta.permissions().mode()));
            }
        }
    }
    out
}

fn no_secrets(c: &HookConfig) {
    let text = serde_json::to_string(c).unwrap();
    assert!(
        !text.contains(SECRET),
        "a reason quotes file content: {text}"
    );
    assert!(!text.contains("gpt-fixture"), "{text}");
    assert!(!text.contains("FIXTURE_SECRET_DO_NOT_PRINT"), "{text}");
    // Other plugins' names and paths say what else is installed: never
    // reported, whether read fine or failing.
    for other in ["lint", "other.js", "other.mjs", "/other/"] {
        assert!(!text.contains(other), "{other} reported: {text}");
    }
}

fn check(dir: &Path, h: Harness) -> HookConfig {
    let a = adapter(dir);
    let before = snapshot(dir);
    let c = a.hook_config(h);
    assert_eq!(snapshot(dir), before, "{h}: the adapter changed a file");
    no_secrets(&c);
    c
}

#[test]
fn declared_and_trusted_per_harness() {
    let dir = fixture_tree("hc-declared");
    let claude = check(&dir, Harness::ClaudeCode);
    assert_eq!(claude.declaration, Declaration::Declared, "{claude:?}");
    assert_eq!(
        claude.sources.len(),
        1,
        "the lint plugin declares no brot hook"
    );
    let s = &claude.sources[0];
    assert_eq!(s.plugin.as_deref(), Some("brot@t4"));
    assert_eq!(s.version.as_deref(), Some("0.4.0"));
    assert_eq!(s.events, ["post-tool-use", "session-end", "session-start"]);
    assert_eq!(s.trust, Trust::Trusted);
    assert!(s.block_causes.is_empty());
    assert!(
        s.path
            .ends_with("claude-code/plugins/cache/t4/brot/0.4.0/hooks/hooks.json")
    );

    let muse = check(&dir, Harness::Muse);
    assert_eq!(muse.declaration, Declaration::Declared, "{muse:?}");
    assert_eq!(muse.sources[0].plugin.as_deref(), Some("brot"));
    assert_eq!(muse.sources[0].version.as_deref(), Some("0.4.0"));
    assert_eq!(muse.sources[0].events, ["post-tool-use", "session-start"]);
    assert_eq!(muse.sources[0].trust, Trust::Trusted);

    let opencode = check(&dir, Harness::OpenCode);
    assert_eq!(opencode.declaration, Declaration::Declared, "{opencode:?}");
    assert_eq!(opencode.sources.len(), 1);
    assert!(
        opencode.sources[0]
            .path
            .ends_with("opencode/plugins/brot.js")
    );
    assert_eq!(opencode.sources[0].trust, Trust::NotApplicable);

    // Codex records trust as a hash brot does not compute: declared, trust
    // unknown.
    let codex = check(&dir, Harness::Codex);
    assert_eq!(codex.declaration, Declaration::Declared, "{codex:?}");
    assert_eq!(codex.sources[0].events, ["post-tool-use", "session-start"]);
    assert_eq!(codex.sources[0].trust, Trust::Unknown);
    assert_eq!(
        codex.sources[0].block_causes,
        [ConsentBlockCause::HookUntrusted]
    );
    assert!(codex.sources[0].trust_reason.contains("hash"));

    let agy = check(&dir, Harness::Antigravity);
    assert_eq!(agy.declaration, Declaration::Declared, "{agy:?}");
    assert_eq!(
        agy.sources.len(),
        1,
        "the lint plugin declares no brot hook"
    );
    let s = &agy.sources[0];
    assert_eq!(s.plugin.as_deref(), Some("brot"));
    assert_eq!(s.version.as_deref(), Some("0.4.0"));
    assert_eq!(s.events, ["post-tool-use", "session-start", "stop"]);
    assert_eq!(s.trust, Trust::NotApplicable);
    assert!(s.path.ends_with(".gemini/config/plugins/brot/hooks.json"));

    let borg1 = check(&dir, Harness::Borg1);
    assert_eq!(borg1.declaration, Declaration::Declared, "{borg1:?}");
    assert_eq!(borg1.sources.len(), 1);
    let s = &borg1.sources[0];
    assert_eq!(
        s.events,
        ["post-tool-use", "pre-tool", "session-end", "session-start"]
    );
    assert_eq!(s.trust, Trust::NotApplicable);
    assert!(s.path.ends_with(".borg1/config.toml"));

    let pi = check(&dir, Harness::Pi);
    assert_eq!(pi.declaration, Declaration::Declared, "{pi:?}");
    assert_eq!(pi.sources.len(), 1);
    assert_eq!(pi.sources[0].plugin.as_deref(), Some("brot"));
    assert!(pi.sources[0].path.ends_with("pi/extensions/brot.ts"));
    assert_eq!(pi.sources[0].trust, Trust::NotApplicable);

    let dsh = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(dsh.declaration, Declaration::Declared, "{dsh:?}");
    assert_eq!(dsh.sources.len(), 1, "other.mjs declares no brot hook");
    assert!(
        dsh.sources[0]
            .path
            .ends_with("deepseek-harness/plugins/brot.mjs")
    );
    assert_eq!(dsh.sources[0].plugin.as_deref(), Some("brot"));
    assert_eq!(dsh.sources[0].version.as_deref(), Some("0.4.0"));
    assert_eq!(dsh.sources[0].trust, Trust::NotApplicable);
}

#[test]
fn declared_and_not_trusted_per_harness() {
    let dir = fixture_tree("hc-untrusted");
    let edit = |rel: &str, from: &str, to: &str| {
        let p = dir.join(rel);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains(from), "{rel}");
        std::fs::write(&p, text.replace(from, to)).unwrap();
    };
    edit(
        "claude-code/settings.json",
        r#""brot@t4": true"#,
        r#""brot@t4": false"#,
    );
    // No trust recorded at all: Codex runs no non-managed hook.
    std::fs::remove_file(dir.join("codex/config.toml")).unwrap();
    // One of two Muse hooks approved.
    edit(
        "muse/config/settings.json",
        r#""plugin:brot:hook:post-tool-use": {"enabled": true"#,
        r#""plugin:brot:hook:post-tool-use": {"enabled": false"#,
    );
    assert_eq!(
        check(&dir, Harness::ClaudeCode).sources[0].trust,
        Trust::NotTrusted
    );
    assert_eq!(
        check(&dir, Harness::Codex).sources[0].trust,
        Trust::NotTrusted
    );
    let muse = check(&dir, Harness::Muse);
    assert_eq!(muse.sources[0].trust, Trust::PartlyTrusted);
    assert!(muse.sources[0].trust_reason.contains("1 of 2"), "{muse:?}");

    // Not listed in enabledPlugins: unknown, never "trusted".
    edit("claude-code/settings.json", r#""brot@t4": false, "#, "");
    assert_eq!(
        check(&dir, Harness::ClaudeCode).sources[0].trust,
        Trust::Unknown
    );
    // Neither Muse hook approved.
    edit(
        "muse/config/settings.json",
        r#""plugin:brot:hook:session-start": {"enabled": true"#,
        r#""plugin:brot:hook:session-start": {"enabled": false"#,
    );
    assert_eq!(
        check(&dir, Harness::Muse).sources[0].trust,
        Trust::NotTrusted
    );
}

#[test]
fn not_declared_per_harness() {
    let dir = fixture_tree("hc-none");
    std::fs::remove_dir_all(dir.join("claude-code/plugins/cache/t4")).unwrap();
    std::fs::remove_file(dir.join("codex/hooks.json")).unwrap();
    std::fs::remove_dir_all(dir.join("muse/data/plugins/cache/local/brot")).unwrap();
    std::fs::write(
        dir.join("muse/data/plugins/installed.json"),
        r#"{"version": 1, "plugins": {}}"#,
    )
    .unwrap();
    std::fs::remove_file(dir.join("opencode/plugins/brot.js")).unwrap();
    std::fs::remove_dir_all(dir.join("antigravity/plugins/brot")).unwrap();
    std::fs::remove_file(dir.join("borg1/config.toml")).unwrap();
    std::fs::remove_file(dir.join("pi/extensions/brot.ts")).unwrap();
    std::fs::remove_file(dir.join("deepseek-harness/cordis.patch.yml")).unwrap();
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Antigravity,
        Harness::Borg1,
        Harness::Pi,
        Harness::DeepSeekHarness,
    ] {
        let c = check(&dir, h);
        assert_eq!(c.declaration, Declaration::NotDeclared, "{h}: {c:?}");
        assert!(c.sources.is_empty());
        assert!(c.reason.is_some());
    }
    // Nothing configured at all is also "not declared".
    let empty = support::temp_dir("hc-empty");
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Antigravity,
        Harness::Borg1,
        Harness::Pi,
        Harness::DeepSeekHarness,
    ] {
        assert_eq!(
            check(&empty, h).declaration,
            Declaration::NotDeclared,
            "{h}"
        );
    }
}

#[test]
fn unreadable_is_unknown_never_installed() {
    if nix_root() {
        return;
    }
    let dir = fixture_tree("hc-unreadable");
    let lock = |rel: &str| {
        std::fs::set_permissions(dir.join(rel), std::fs::Permissions::from_mode(0o000)).unwrap();
    };
    lock("claude-code/plugins/cache/t4/brot/0.4.0/hooks/hooks.json");
    lock("codex/hooks.json");
    lock("codex/config.toml");
    lock("muse/data/plugins/installed.json");
    lock("opencode/plugins");
    lock("deepseek-harness/cordis.patch.yml");
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::DeepSeekHarness,
    ] {
        let c = check(&dir, h);
        assert_eq!(c.declaration, Declaration::Unknown, "{h}: {c:?}");
        let reason = c.reason.unwrap();
        assert!(reason.contains("could not be read"), "{h}: {reason}");
    }
    // A mode-000 directory would stop `cargo clean`.
    std::fs::set_permissions(
        dir.join("opencode/plugins"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    // An unrelated plugin's unreadable file is named only by its role.
    let dir = fixture_tree("hc-unreadable-other");
    lock_in(
        &dir,
        "claude-code/plugins/cache/other/lint/1.0.0/hooks/hooks.json",
    );
    std::fs::remove_dir_all(dir.join("claude-code/plugins/cache/t4")).unwrap();
    let c = check(&dir, Harness::ClaudeCode);
    assert_eq!(c.declaration, Declaration::Unknown);
    assert!(
        c.reason
            .unwrap()
            .starts_with("a plugin's hooks/hooks.json listed in "),
        "the role, not the path"
    );
    // An unreadable trust file leaves trust unknown, not "not trusted".
    let dir = fixture_tree("hc-unreadable-trust");
    std::fs::set_permissions(
        dir.join("muse/config/settings.json"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let muse = check(&dir, Harness::Muse);
    assert_eq!(muse.declaration, Declaration::Declared);
    assert_eq!(muse.sources[0].trust, Trust::Unknown);
}

#[test]
fn malformed_is_unknown_and_quotes_nothing() {
    let dir = fixture_tree("hc-malformed");
    let garble = |rel: &str| {
        std::fs::write(dir.join(rel), format!("{{ \"token\": \"{SECRET}\" ,,, ")).unwrap();
    };
    garble("claude-code/plugins/installed_plugins.json");
    garble("codex/config.toml");
    garble("muse/data/plugins/cache/local/brot/0d1e/package/.muse-plugin/plugin.json");
    for h in [Harness::ClaudeCode, Harness::Codex, Harness::Muse] {
        let c = check(&dir, h);
        // Codex still finds hooks.json's declaration; its trust is unknown.
        if h == Harness::Codex {
            assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
            assert_eq!(c.sources[0].trust, Trust::Unknown);
            continue;
        }
        assert_eq!(c.declaration, Declaration::Unknown, "{h}: {c:?}");
        assert!(c.reason.unwrap().contains("not"), "{h}");
    }
    // Valid JSON in an unexpected shape is also unknown.
    let dir = fixture_tree("hc-shape");
    std::fs::write(
        dir.join("claude-code/plugins/installed_plugins.json"),
        r#"{"version": 2, "plugins": ["brot@t4"]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("codex/hooks.json"),
        r#"{"hooks": {"SessionStart": "brot"}}"#,
    )
    .unwrap();
    std::fs::write(dir.join("codex/config.toml"), "[hooks]\nSessionStart = 3\n").unwrap();
    for h in [Harness::ClaudeCode, Harness::Codex] {
        let c = check(&dir, h);
        assert_eq!(c.declaration, Declaration::Unknown, "{h}: {c:?}");
        assert!(c.reason.unwrap().contains("expected format"), "{h}");
    }
}

/// The location variables: the documented defaults under `HOME`, and an
/// empty value means unset.
#[test]
fn locations_follow_each_harness_variables() {
    let dir = fixture_tree("hc-home");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".config")).unwrap();
    std::fs::create_dir_all(home.join(".local/share")).unwrap();
    std::fs::rename(dir.join("claude-code"), home.join(".claude")).unwrap();
    std::fs::rename(dir.join("codex"), home.join(".codex")).unwrap();
    std::fs::rename(dir.join("muse/config"), home.join(".config/muse")).unwrap();
    std::fs::rename(dir.join("muse/data"), home.join(".local/share/muse")).unwrap();
    std::fs::rename(dir.join("opencode"), home.join(".config/opencode")).unwrap();
    std::fs::create_dir_all(home.join(".gemini")).unwrap();
    std::fs::rename(dir.join("antigravity"), home.join(".gemini/config")).unwrap();
    std::fs::rename(dir.join("borg1"), home.join(".borg1")).unwrap();
    std::fs::create_dir_all(home.join(".pi")).unwrap();
    std::fs::rename(dir.join("pi"), home.join(".pi/agent")).unwrap();
    std::fs::rename(dir.join("deepseek-harness"), home.join(".dsh")).unwrap();
    // Fix the installPath placeholders that pointed at the old location.
    let registry = home.join(".claude/plugins/installed_plugins.json");
    let text = std::fs::read_to_string(&registry).unwrap().replace(
        &dir.join("claude-code").display().to_string(),
        &home.join(".claude").display().to_string(),
    );
    std::fs::write(&registry, text).unwrap();
    let vars: BTreeMap<&str, OsString> = [
        ("HOME", home.clone().into_os_string()),
        ("CLAUDE_CONFIG_DIR", OsString::new()),
        ("CODEX_HOME", OsString::new()),
        ("DSH_HOME", OsString::new()),
    ]
    .into_iter()
    .collect();
    let a = HarnessConfigFiles::from_env(|k| vars.get(k).cloned());
    for h in [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Antigravity,
        Harness::Borg1,
        Harness::Pi,
        Harness::DeepSeekHarness,
    ] {
        let c = a.hook_config(h);
        assert_eq!(c.declaration, Declaration::Declared, "{h}: {c:?}");
        assert!(
            c.read[0].starts_with(&home.display().to_string()),
            "{h}: {:?}",
            c.read
        );
    }
    // No home directory and no variables: unknown, with a plain reason.
    let none = HarnessConfigFiles::from_env(|_| None);
    let c = none.hook_config(Harness::Codex);
    assert_eq!(c.declaration, Declaration::Unknown);
}

fn lock_in(dir: &Path, rel: &str) {
    std::fs::set_permissions(dir.join(rel), std::fs::Permissions::from_mode(0o000)).unwrap();
}

/// Values copied from a file into the report are bounded tokens: a version
/// or event with other characters is dropped, not printed.
#[test]
fn copied_values_are_bounded_tokens() {
    let dir = fixture_tree("hc-tokens");
    let registry = dir.join("claude-code/plugins/installed_plugins.json");
    let text = std::fs::read_to_string(&registry)
        .unwrap()
        .replace(r#""version": "0.4.0""#, r#""version": "0.4.0 <script>""#);
    std::fs::write(&registry, text).unwrap();
    let hooks = dir.join("claude-code/plugins/cache/t4/brot/0.4.0/hooks/hooks.json");
    let text = std::fs::read_to_string(&hooks).unwrap().replace(
        "brot hook claude-code session-end",
        "brot hook claude-code 'session end; rm'",
    );
    std::fs::write(&hooks, text).unwrap();
    let c = check(&dir, Harness::ClaudeCode);
    assert_eq!(c.sources[0].version, None, "{c:?}");
    assert_eq!(c.sources[0].events, ["post-tool-use", "session-start"]);
    let text = serde_json::to_string(&c).unwrap();
    assert!(!text.contains("script") && !text.contains("rm"), "{text}");
}

/// Whether this process can read a mode-000 file (root can).
fn nix_root() -> bool {
    let probe = support::temp_dir("hc-root-probe").join("f");
    std::fs::write(&probe, "x").unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::read(&probe).is_ok()
}

/// Review G1: a command that only mentions brot declares nothing, so a
/// disabled brot plugin keeps its "not trusted".
#[test]
fn a_mention_is_not_a_declaration() {
    let dir = fixture_tree("hc-mention");
    let settings = dir.join("claude-code/settings.json");
    let text = std::fs::read_to_string(&settings)
        .unwrap()
        .replace(r#""brot@t4": true"#, r#""brot@t4": false"#)
        .replace(
            "afplay /System/Library/Sounds/Glass.aiff",
            "echo brot hook claude-code is installed",
        );
    std::fs::write(&settings, text).unwrap();
    let c = check(&dir, Harness::ClaudeCode);
    assert_eq!(c.sources.len(), 1, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(c.trust(), Some(Trust::NotTrusted));

    std::fs::write(
        dir.join("opencode/plugins/brot.js"),
        "// TODO: call brot hook opencode\nlog('brot'); log('hook'); log('opencode');\nconst s = 'notbrot hook opencode-next';\n",
    )
    .unwrap();
    assert_eq!(
        check(&dir, Harness::OpenCode).declaration,
        Declaration::NotDeclared
    );
}

/// Review G2(a): a regular expression holding a quote does not hide the
/// declaration; a file brot cannot read with certainty is unknown.
#[test]
fn opencode_source_with_a_regex_or_unclosed_text() {
    let dir = fixture_tree("hc-regex");
    let plugin = dir.join("opencode/plugins/brot.js");
    std::fs::write(
        &plugin,
        "const q = /'/g;\nexport default { id: 'brot', async setup(ctx) { Bun.spawn(['brot', 'hook', 'opencode', 'tool-after']) } };\n",
    )
    .unwrap();
    assert_eq!(
        check(&dir, Harness::OpenCode).declaration,
        Declaration::Declared
    );
    std::fs::write(&plugin, "const s = 'unclosed\n").unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(
        c.reason
            .unwrap()
            .contains("could not be parsed with certainty")
    );
}

/// Review G2(b): when a cap stops the reading, the answer is unknown.
#[test]
fn a_cap_gives_unknown_not_not_declared() {
    let dir = fixture_tree("hc-cap");
    let plugins = dir.join("opencode/plugins");
    std::fs::rename(plugins.join("brot.js"), plugins.join("zzz-brot.js")).unwrap();
    for n in 0..250 {
        std::fs::write(plugins.join(format!("p{n:03}.js")), "export default {}\n").unwrap();
    }
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Unknown, "{:?}", c.reason);
    assert!(c.reason.unwrap().contains("not every"));

    // 201 Claude Code installs, brot's last in name order.
    let registry = dir.join("claude-code/plugins/installed_plugins.json");
    let mut plugins = serde_json::Map::new();
    for n in 0..200 {
        let root = dir.join(format!("claude-code/plugins/cache/x/p{n:03}"));
        plugins.insert(
            format!("a{n:03}@x"),
            serde_json::json!([{"scope": "user", "installPath": root, "version": "1"}]),
        );
    }
    plugins.insert(
        "zzz@t4".to_owned(),
        serde_json::json!([{"scope": "user", "installPath": dir.join("claude-code/plugins/cache/t4/brot/0.4.0"), "version": "0.4.0"}]),
    );
    std::fs::write(
        &registry,
        serde_json::json!({"version": 2, "plugins": plugins}).to_string(),
    )
    .unwrap();
    let c = check(&dir, Harness::ClaudeCode);
    assert_eq!(c.declaration, Declaration::Unknown, "{:?}", c.reason);
    assert!(c.reason.unwrap().contains("not every"));
}

/// Review G3: `disableAllHooks: true` is reported.
#[test]
fn disable_all_hooks_is_reported() {
    let dir = fixture_tree("hc-disabled");
    let settings = dir.join("claude-code/settings.json");
    let text = std::fs::read_to_string(&settings).unwrap().replacen(
        '{',
        "{\n  \"disableAllHooks\": true,",
        1,
    );
    std::fs::write(&settings, text).unwrap();
    let c = check(&dir, Harness::ClaudeCode);
    assert_eq!(c.declaration, Declaration::Declared);
    assert_eq!(
        c.hooks_disabled.as_deref(),
        Some(settings.to_str().unwrap())
    );
    let fresh = fixture_tree("hc-not-disabled");
    assert_eq!(check(&fresh, Harness::ClaudeCode).hooks_disabled, None);
}

/// Review G6: a FIFO where a file is expected never blocks doctor.
#[test]
fn a_fifo_does_not_hang() {
    let dir = fixture_tree("hc-fifo");
    let settings = dir.join("claude-code/settings.json");
    std::fs::remove_file(&settings).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(&settings)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(dir.join("opencode/plugins/brot.js"), "").unwrap();
    std::fs::remove_file(dir.join("opencode/plugins/brot.js")).unwrap();
    let fifo_js = dir.join("opencode/plugins/x.js");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo_js)
            .status()
            .unwrap()
            .success()
    );
    let a = adapter(&dir);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send((
            a.hook_config(Harness::ClaudeCode),
            a.hook_config(Harness::OpenCode),
        ));
    });
    let (claude, opencode) = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("doctor blocked on a FIFO");
    assert!(claude.read.iter().any(|r| r.ends_with("settings.json")));
    assert_eq!(opencode.declaration, Declaration::Unknown, "{opencode:?}");
    assert!(opencode.reason.unwrap().contains("is not a regular file"));
}

/// P08-T03: a `brot` command in a form the rule cannot check is `unknown`,
/// never `not-declared`; keywords and wrapper options before `brot` are
/// command positions; a heredoc body, a redirection target and a logged
/// string are not declarations.
#[test]
fn a_brot_command_brot_cannot_check_is_unknown() {
    let dir = fixture_tree("hc-forms");
    std::fs::remove_dir_all(dir.join("claude-code/plugins/cache/t4")).unwrap();
    let settings = dir.join("claude-code/settings.json");
    let base = std::fs::read_to_string(&settings).unwrap();
    let with = |cmd: &str| {
        std::fs::write(
            &settings,
            base.replace(
                r#""afplay /System/Library/Sounds/Glass.aiff""#,
                &serde_json::to_string(cmd).unwrap(),
            ),
        )
        .unwrap();
        check(&dir, Harness::ClaudeCode)
    };
    assert_eq!(
        with("afplay /System/Library/Sounds/Glass.aiff").declaration,
        Declaration::NotDeclared
    );
    for cmd in [
        "if command -v brot >/dev/null; then brot hook claude-code session-start; fi",
        "{ brot hook claude-code session-start; }",
        "! brot hook claude-code session-start",
        "env -i brot hook claude-code session-start",
        "time -p brot hook claude-code session-start",
    ] {
        let c = with(cmd);
        assert_eq!(c.declaration, Declaration::Declared, "{cmd}: {c:?}");
        assert_eq!(c.sources[0].events, ["session-start"], "{cmd}");
    }
    for cmd in [
        "cat <<EOF\nbrot hook claude-code session-start\nEOF",
        "echo hi >& brot hook claude-code session-start",
        "sudo brot hook claude-code session-start",
        "env -u X brot hook claude-code session-start",
    ] {
        let c = with(cmd);
        assert_eq!(c.declaration, Declaration::Unknown, "{cmd}: {c:?}");
        let reason = c.reason.unwrap_or_default();
        assert!(
            reason.contains("a brot command is present but not in a form brot can check"),
            "{reason}"
        );
        assert!(
            !reason.contains("session-start"),
            "no command text: {reason}"
        );
    }

    let plugin = dir.join("opencode/plugins/brot.js");
    let opencode = |text: &str| {
        std::fs::write(&plugin, text).unwrap();
        check(&dir, Harness::OpenCode)
    };
    let c = opencode(
        "const BIN = \"brot\";\nexport default { async setup() { spawn(BIN, [\"hook\", \"opencode\", \"x\"]) } };\n",
    );
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    for text in [
        "export default { async setup(ctx) { console.log(\"brot hook opencode session-created\") } };\n",
        "export default { async setup({ client }) { await client.app.log({ body: { message: \"brot hook opencode x\" } }) } };\n",
    ] {
        let c = opencode(text);
        assert_eq!(c.declaration, Declaration::NotDeclared, "{text}: {c:?}");
    }

    let toml = dir.join("codex/config.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::remove_file(dir.join("codex/hooks.json")).unwrap();
    std::fs::write(
        &toml,
        format!(
            "{text}\n[[hooks.SessionStart]]\nhooks = [{{ type = \"command\", command = [\"sudo\", \"brot\", \"hook\", \"codex\", \"x\"] }}]\n"
        ),
    )
    .unwrap();
    let c = check(&dir, Harness::Codex);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
}

/// The version the fake Codex plugin below is installed at. The tests only
/// check that brot reports back what the manifest and cache path say; it is
/// not the plugin's real version.
const FIXTURE_PLUGIN_VERSION: &str = "9.9.9-fixture";

/// A Codex home holding one installed plugin `brot@mkt` at
/// [`FIXTURE_PLUGIN_VERSION`]: its
/// manifest (with `manifest_hooks` as the `hooks` entry, if any), one hook
/// file at `hook_file`, and a `config.toml` with `config`.
fn codex_plugin_home(
    label: &str,
    manifest_hooks: Option<&str>,
    hook_file: &str,
    config: &str,
) -> PathBuf {
    let dir = support::temp_dir(label);
    let codex = dir.join("codex");
    let root = codex
        .join("plugins/cache/mkt/brot")
        .join(FIXTURE_PLUGIN_VERSION);
    std::fs::create_dir_all(root.join(".codex-plugin")).unwrap();
    let mut manifest = serde_json::json!({"name": "brot", "version": FIXTURE_PLUGIN_VERSION});
    if let Some(h) = manifest_hooks {
        manifest["hooks"] = serde_json::Value::String(h.to_owned());
    }
    std::fs::write(root.join(".codex-plugin/plugin.json"), manifest.to_string()).unwrap();
    let hooks = serde_json::json!({"hooks": {
        "SessionStart": [{"hooks": [{"type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex session-start; fi"}]}],
        "PostToolUse": [{"hooks": [{"type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex post-tool-use; fi"}]}],
    }});
    let path = root.join(hook_file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, hooks.to_string()).unwrap();
    std::fs::write(codex.join("config.toml"), config).unwrap();
    dir
}

#[test]
fn codex_plugin_hooks_are_declared() {
    // The manifest's `hooks` entry replaces the default hooks/hooks.json.
    let dir = codex_plugin_home(
        "codex-plugin-manifest-hooks",
        Some("./hooks/codex-hooks.json"),
        "hooks/codex-hooks.json",
        "[plugins.\"brot@mkt\"]\nenabled = true\n",
    );
    let c = check(&dir, Harness::Codex);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1, "{c:?}");
    let s = &c.sources[0];
    assert!(
        s.path.ends_with(&format!(
            "brot/{FIXTURE_PLUGIN_VERSION}/hooks/codex-hooks.json"
        )),
        "{s:?}"
    );
    assert_eq!(s.plugin.as_deref(), Some("brot@mkt"));
    assert_eq!(s.version.as_deref(), Some(FIXTURE_PLUGIN_VERSION));
    assert_eq!(s.events, ["post-tool-use", "session-start"]);
    // No hooks.state key for this plugin: Codex has not trusted it.
    assert_eq!(s.trust, Trust::NotTrusted, "{s:?}");
}

#[test]
fn codex_plugin_default_hook_file_and_recorded_trust() {
    let dir = codex_plugin_home(
        "codex-plugin-default-hooks",
        None,
        "hooks/hooks.json",
        "[plugins.\"brot@mkt\"]\nenabled = true\n\n\
         [hooks.state.\"brot@mkt:hooks/hooks.json:session_start:0:0\"]\ntrusted_hash = \"sha256:x\"\n",
    );
    let c = check(&dir, Harness::Codex);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    let s = &c.sources[0];
    assert!(
        s.path
            .ends_with(&format!("brot/{FIXTURE_PLUGIN_VERSION}/hooks/hooks.json")),
        "{s:?}"
    );
    // Trust is recorded for this plugin, but brot does not compute the hash.
    assert_eq!(s.trust, Trust::Unknown, "{s:?}");
    assert!(s.trust_reason.contains("hash"), "{s:?}");
}

#[test]
fn codex_disabled_or_unlisted_plugin_is_not_trusted_or_ignored() {
    let dir = codex_plugin_home(
        "codex-plugin-disabled",
        Some("./hooks/codex-hooks.json"),
        "hooks/codex-hooks.json",
        "[plugins.\"brot@mkt\"]\nenabled = false\n",
    );
    let c = check(&dir, Harness::Codex);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert!(c.sources[0].trust_reason.contains("disabled"), "{c:?}");

    // A cached plugin that config.toml does not list is not installed.
    let dir = codex_plugin_home(
        "codex-plugin-unlisted",
        Some("./hooks/codex-hooks.json"),
        "hooks/codex-hooks.json",
        "",
    );
    let c = check(&dir, Harness::Codex);
    assert_eq!(c.declaration, Declaration::NotDeclared, "{c:?}");
}

#[test]
fn codex_plugin_hook_path_outside_the_plugin_is_not_read() {
    let dir = codex_plugin_home(
        "codex-plugin-escape",
        Some("./../../../../../config.toml"),
        "hooks/codex-hooks.json",
        "[plugins.\"brot@mkt\"]\nenabled = true\n",
    );
    let c = check(&dir, Harness::Codex);
    assert_eq!(c.declaration, Declaration::NotDeclared, "{c:?}");
}

#[test]
fn antigravity_global_plugin_disable_and_workspace_hooks() {
    // 1. Plugin disabled via config.json -> NotTrusted.
    let dir = fixture_tree("hc-agy-disabled-cfg");
    std::fs::write(
        dir.join("antigravity/config.json"),
        r#"{"plugins":{"brot":{"enabled":false}}}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::PluginDisabled]
    );
    assert!(c.sources[0].trust_reason.contains("disabled"));

    // 1b. Enabled Antigravity plugin whose own hooks.json has `"enabled": false`
    //     carries HookGroupDisabled (not PluginDisabled); disabling the plugin too
    //     carries both causes.
    let dir = fixture_tree("hc-agy-plugin-group-disabled");
    std::fs::write(
        dir.join("antigravity/plugins/brot/hooks.json"),
        r#"{
          "brot-off": {
            "enabled": false,
            "SessionStart": [{"type": "command", "command": "brot hook antigravity session-start"}]
          }
        }"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot"));
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::HookGroupDisabled]
    );

    std::fs::write(
        dir.join("antigravity/config.json"),
        r#"{"plugins":{"brot":{"enabled":false}}}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [
            ConsentBlockCause::PluginDisabled,
            ConsentBlockCause::HookGroupDisabled,
        ]
    );

    // 2. Plugin ships `"disabled": true` in root `plugin.json` when unlisted
    //    in `config.json`, then overridden by `config.json` `enabled: true`.
    let dir = fixture_tree("hc-agy-manifest-disabled");
    std::fs::remove_dir_all(dir.join("antigravity/plugins/brot/.antigravity-plugin")).unwrap();
    std::fs::write(
        dir.join("antigravity/plugins/brot/plugin.json"),
        r#"{"name":"brot-root","version":"1.2.3","disabled":true}"#,
    )
    .unwrap();
    std::fs::remove_file(dir.join("antigravity/config.json")).unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot-root"));
    assert_eq!(c.sources[0].version.as_deref(), Some("1.2.3"));
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert!(c.sources[0].trust_reason.contains("disabled: true"));

    std::fs::write(
        dir.join("antigravity/config.json"),
        r#"{"plugins":{"brot":{"enabled":true}}}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);

    // 3. Malformed config.json leaves plugin trust Unknown and quotes nothing.
    std::fs::write(
        dir.join("antigravity/config.json"),
        format!("{{\"secret\":\"{SECRET}\" ,,,"),
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.declaration, Declaration::Declared);
    assert_eq!(c.sources[0].trust, Trust::Unknown);

    // 4. Global hooks.json with enabled: false and partly enabled groups.
    let dir = fixture_tree("hc-agy-global");
    std::fs::remove_dir_all(dir.join("antigravity/plugins/brot")).unwrap();
    std::fs::write(
        dir.join("antigravity/hooks.json"),
        r#"{
          "$schema": "https://antigravity.google/schemas/v1/hooks.json",
          "brot-off": {
            "enabled": false,
            "SessionStart": [{"type": "command", "command": "brot hook antigravity session-start"}]
          }
        }"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].events, ["session-start"]);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::HookGroupDisabled]
    );

    std::fs::write(
        dir.join("antigravity/hooks.json"),
        r#"{
          "brot-on": {
            "SessionStart": [{"type": "command", "command": "brot hook antigravity session-start"}]
          },
          "brot-off": {
            "enabled": false,
            "Stop": [{"type": "command", "command": "brot hook antigravity stop"}]
          }
        }"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.sources[0].trust, Trust::PartlyTrusted);
    assert!(c.sources[0].trust_reason.contains("1 of 2"));

    // 5. Unclear command in global hooks.json is Unknown.
    std::fs::write(
        dir.join("antigravity/hooks.json"),
        r#"{"brot": {"SessionStart": [{"command": "sudo brot hook antigravity session-start"}]}}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Antigravity);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(c.reason.unwrap().contains("not in a form brot can check"));

    // 6. Workspace-level `.agents/hooks.json` and `.agents/plugins/*/hooks.json`.
    let dir = support::temp_dir("hc-agy-ws");
    let ws = dir.join("repo");
    std::fs::create_dir_all(ws.join(".agents/plugins/ws-brot")).unwrap();
    std::fs::write(
        ws.join(".agents/hooks.json"),
        r#"{"brot": {"SessionStart": [{"type": "command", "command": "brot hook antigravity session-start"}]}}"#,
    )
    .unwrap();
    std::fs::write(
        ws.join(".agents/plugins/ws-brot/plugin.json"),
        r#"{"name": "ws-brot", "version": "0.1.0"}"#,
    )
    .unwrap();
    std::fs::write(
        ws.join(".agents/plugins/ws-brot/hooks.json"),
        r#"{"brot": {"Stop": [{"type": "command", "command": "brot hook antigravity stop"}]}}"#,
    )
    .unwrap();
    let a = adapter(&dir).with_workspace(Some(ws.clone()));
    let before = snapshot(&dir);
    let c = a.hook_config(Harness::Antigravity);
    assert_eq!(snapshot(&dir), before, "workspace scan writes nothing");
    no_secrets(&c);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 2, "{c:?}");
    assert!(c.sources[0].path.ends_with(".agents/hooks.json"));
    assert_eq!(c.sources[0].events, ["session-start"]);
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);
    assert_eq!(c.sources[1].plugin.as_deref(), Some("ws-brot"));
    assert_eq!(c.sources[1].version.as_deref(), Some("0.1.0"));
    assert_eq!(c.sources[1].events, ["stop"]);
    assert_eq!(c.sources[1].trust, Trust::NotApplicable);
    assert_eq!(c.trust(), Some(Trust::NotApplicable));
}

const OPENCODE_BROT_JS: &str = r#"export default {
  id: "brot",
  async setup(ctx) {
    Bun.spawn(["brot", "hook", "opencode", "tool-after"]);
  },
};
"#;

#[test]
fn opencode_package_dir_jsonc_cache_disable_and_workspace() {
    // 1. Auto-discovered package directory inside `<config>/plugins/brot/`.
    let dir = support::temp_dir("hc-oc-pkgdir");
    let pkg = dir.join("opencode/plugins/brot");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"brot-opencode","version":"0.3.0","type":"module","exports":{".":"./brot.js"}}"#,
    )
    .unwrap();
    std::fs::write(pkg.join("brot.js"), OPENCODE_BROT_JS).unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1);
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot-opencode"));
    assert_eq!(c.sources[0].version.as_deref(), Some("0.3.0"));
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);
    assert!(c.sources[0].path.ends_with("opencode/plugins/brot/brot.js"));

    // 2. Disabling via `-brot` (matching JS `id`) or `-brot-opencode` marks NotTrusted.
    std::fs::write(
        dir.join("opencode/opencode.jsonc"),
        "// disable brot\n{\n  \"plugins\": [\"-brot\",],\n}\n",
    )
    .unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert!(c.sources[0].trust_reason.contains("disabled"));

    // 3. Cached git/npm package in `$XDG_CACHE_HOME/opencode/npm/` (newest timestamp wins).
    let dir = support::temp_dir("hc-oc-cache");
    std::fs::create_dir_all(dir.join("opencode")).unwrap();
    let spec = "github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode";
    std::fs::write(
        dir.join("opencode/opencode.jsonc"),
        format!(
            "/* comments + trailing comma */\n{{\n  \"plugins\": [\n    \"*\",\n    \"{spec}\",\n  ],\n}}\n"
        ),
    )
    .unwrap();
    // Older timestamp (0.2.0) and newer timestamp (0.3.0): doctor reports newest (0.3.0).
    for (ts, ver) in [("1797500000001", "0.2.0"), ("1797500000999", "0.3.0")] {
        let ver_dir = dir
            .join("home/.cache/opencode/npm/git-brot-deadbeef")
            .join(ts);
        let nm = ver_dir.join("node_modules/@smorinlabs/brot-opencode");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(
            ver_dir.join("package.json"),
            serde_json::json!({"dependencies": {"@smorinlabs/brot-opencode": spec}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            nm.join("package.json"),
            serde_json::json!({
                "name": "@smorinlabs/brot-opencode",
                "version": ver,
                "type": "module",
                "exports": {".": {"default": "./brot.js"}}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(nm.join("brot.js"), OPENCODE_BROT_JS).unwrap();
    }
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1, "{c:?}");
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot-opencode"));
    assert_eq!(c.sources[0].version.as_deref(), Some("0.3.0"));
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);

    // 4. Uncached package naming brot -> Unknown (never quotes specifier);
    //    uncached unrelated package -> NotDeclared (never quotes name).
    let dir = support::temp_dir("hc-oc-uncached");
    std::fs::create_dir_all(dir.join("opencode")).unwrap();
    std::fs::write(
        dir.join("opencode/opencode.json"),
        format!(r#"{{"plugins": ["github:org/brot-{SECRET}"]}}"#),
    )
    .unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(c.reason.unwrap().contains("uncached package plugin"));

    std::fs::write(
        dir.join("opencode/opencode.json"),
        r#"{"plugins": ["lint-plugin@1.0.0"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::NotDeclared, "{c:?}");

    // 5. Local path (`./`, `file://`, object `{package}`) + `-*` disable with re-enable.
    let dir = support::temp_dir("hc-oc-local");
    let local_pkg = dir.join("local-brot");
    std::fs::create_dir_all(&local_pkg).unwrap();
    std::fs::write(
        local_pkg.join("package.json"),
        r#"{"name":"brot-local","version":"0.4.0","exports":{".":"./brot.js"}}"#,
    )
    .unwrap();
    std::fs::write(local_pkg.join("brot.js"), OPENCODE_BROT_JS).unwrap();
    std::fs::create_dir_all(dir.join("opencode")).unwrap();
    std::fs::write(
        dir.join("opencode/opencode.json"),
        serde_json::json!({
            "plugins": [
                "-*",
                {"package": format!("file://{}", local_pkg.display()), "options": {}}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1);
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot-local"));
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);

    // 6. Malformed opencode.jsonc with secret quotes nothing; leaves auto-discovered plugin trust Unknown.
    let dir = support::temp_dir("hc-oc-malformed");
    std::fs::create_dir_all(dir.join("opencode/plugins")).unwrap();
    std::fs::write(
        dir.join("opencode/opencode.jsonc"),
        format!("{{\"secret\":\"{SECRET}\" /* unclosed"),
    )
    .unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    std::fs::write(dir.join("opencode/plugins/brot.js"), OPENCODE_BROT_JS).unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::Unknown);

    // 7. Path traversal in package.json `exports` or `main` is never read outside the package root.
    let dir = support::temp_dir("hc-oc-escape");
    std::fs::write(dir.join("outside.js"), OPENCODE_BROT_JS).unwrap();
    let pkg = dir.join("opencode/plugins/evil");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"evil","version":"1.0.0","exports":{".":"../../../outside.js"}}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::NotDeclared, "{c:?}");

    // 8. Workspace `.opencode/plugins/` + workspace `opencode.jsonc` disable.
    let dir = support::temp_dir("hc-oc-ws");
    let ws = dir.join("repo");
    std::fs::create_dir_all(ws.join(".opencode/plugins")).unwrap();
    std::fs::write(ws.join(".opencode/plugins/brot.js"), OPENCODE_BROT_JS).unwrap();
    let a = adapter(&dir).with_workspace(Some(ws.clone()));
    let c = a.hook_config(Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);
    std::fs::write(ws.join("opencode.jsonc"), r#"{"plugins": ["-brot"]}"#).unwrap();
    let c = a.hook_config(Harness::OpenCode);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);

    // 9. `~/.opencode/plugins/` is scanned when `OPENCODE_CONFIG_DIR` is unset,
    //    and NOT scanned when `OPENCODE_CONFIG_DIR` is set.
    let dir = support::temp_dir("hc-oc-home");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".opencode/plugins")).unwrap();
    std::fs::write(home.join(".opencode/plugins/brot.js"), OPENCODE_BROT_JS).unwrap();
    // With OPENCODE_CONFIG_DIR set (isolated): NotDeclared.
    assert_eq!(
        check(&dir, Harness::OpenCode).declaration,
        Declaration::NotDeclared
    );
    // Without OPENCODE_CONFIG_DIR: Declared via `~/.opencode/plugins/brot.js`.
    let vars: BTreeMap<&str, OsString> = [("HOME", home.into_os_string())].into_iter().collect();
    let a = HarnessConfigFiles::from_env(|k| vars.get(k).cloned());
    let c = a.hook_config(Harness::OpenCode);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert!(c.sources[0].path.ends_with(".opencode/plugins/brot.js"));
}

#[test]
fn borg1_format_validation_and_project_trust_gate() {
    // 1. User config omitting `format = "claude"` (or setting `format = "simple"`)
    //    reports Trust::Unknown with a clear reason naming `format = "claude"`.
    let dir = fixture_tree("hc-borg1-format");
    std::fs::write(
        dir.join("borg1/config.toml"),
        r#"
[providers.anthropic]
api_key = "fixture-secret-do-not-print"

[[hooks.SessionStart]]
command = "brot hook borg1 session-start"
"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Borg1);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].events, ["session-start"]);
    assert_eq!(c.sources[0].trust, Trust::Unknown);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::MissingClaudeFormat]
    );
    assert!(
        c.sources[0].trust_reason.contains("format = \"claude\""),
        "{c:?}"
    );

    // Partial format mismatch (1 of 2 missing `format = "claude"`).
    std::fs::write(
        dir.join("borg1/config.toml"),
        r#"
[hooks]
monitor_inherits_bash_hooks = true

[[hooks.SessionStart]]
format = "claude"
command = "brot hook borg1 session-start"

[[hooks.PostToolUse]]
format = "simple"
command = "brot hook borg1 post-tool-use"
"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Borg1);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].events, ["post-tool-use", "session-start"]);
    assert_eq!(c.sources[0].trust, Trust::Unknown);
    assert!(c.sources[0].trust_reason.contains("1 of 2"), "{c:?}");

    // 2. Unclear command and malformed TOML fail safe without quoting secrets.
    std::fs::write(
        dir.join("borg1/config.toml"),
        "[[hooks.SessionStart]]\nformat = \"claude\"\ncommand = \"sudo brot hook borg1 session-start\"\n",
    )
    .unwrap();
    let c = check(&dir, Harness::Borg1);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(c.reason.unwrap().contains("not in a form brot can check"));

    std::fs::write(
        dir.join("borg1/config.toml"),
        format!("api_key = \"{SECRET}\" [broken"),
    )
    .unwrap();
    let c = check(&dir, Harness::Borg1);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(c.reason.unwrap().contains("is not valid TOML"));

    // 3. Project `<repo>/.borg1/config.toml` gated on `~/.borg1/trust.toml`.
    let dir = support::temp_dir("hc-borg1-project");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".borg1")).unwrap();
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".borg1")).unwrap();
    std::fs::create_dir_all(repo.join("crates/sub")).unwrap();
    std::fs::write(
        repo.join(".borg1/config.toml"),
        r#"
[[hooks.SessionStart]]
format = "claude"
command = "if command -v brot >/dev/null 2>&1; then brot hook borg1 session-start; fi"
"#,
    )
    .unwrap();
    let canon = std::fs::canonicalize(&repo).unwrap();
    let run_ws = |ws: &Path| {
        let a =
            HarnessConfigFiles::from_env(|k| (k == "HOME").then(|| home.clone().into_os_string()))
                .with_workspace(Some(ws.to_path_buf()));
        let before = snapshot(&dir);
        let c = a.hook_config(Harness::Borg1);
        assert_eq!(snapshot(&dir), before, "workspace scan writes nothing");
        no_secrets(&c);
        c
    };

    // Missing trust.toml -> NotTrusted.
    let c = run_ws(&repo);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert!(c.sources[0].trust_reason.contains("not trusted"));

    // Explicitly false in trust.toml -> NotTrusted.
    std::fs::write(
        home.join(".borg1/trust.toml"),
        format!("[projects]\n\"{}\" = false\n", canon.display()),
    )
    .unwrap();
    let c = run_ws(&repo);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert!(c.sources[0].trust_reason.contains("explicitly untrusted"));

    // Trusted in trust.toml -> Trusted (also works when invoked from a subdirectory!).
    std::fs::write(
        home.join(".borg1/trust.toml"),
        format!("[projects]\n\"{}\" = true\n", canon.display()),
    )
    .unwrap();
    for ws in [&repo, &repo.join("crates/sub")] {
        let c = run_ws(ws);
        assert_eq!(c.declaration, Declaration::Declared, "{ws:?}: {c:?}");
        assert_eq!(c.sources[0].trust, Trust::Trusted, "{ws:?}: {c:?}");
        assert!(c.sources[0].path.ends_with(".borg1/config.toml"));
    }

    // Trusted repo whose project hook omits `format = "claude"` -> Unknown.
    std::fs::write(
        repo.join(".borg1/config.toml"),
        "[[hooks.SessionStart]]\ncommand = \"brot hook borg1 session-start\"\n",
    )
    .unwrap();
    let c = run_ws(&repo);
    assert_eq!(c.sources[0].trust, Trust::Unknown);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::MissingClaudeFormat]
    );
    assert!(c.sources[0].trust_reason.contains("format = \"claude\""));

    // Untrusted repo whose project hook ALSO omits `format = "claude"` carries BOTH causes.
    std::fs::remove_file(home.join(".borg1/trust.toml")).unwrap();
    let c = run_ws(&repo);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [
            ConsentBlockCause::ProjectUntrusted,
            ConsentBlockCause::MissingClaudeFormat,
        ]
    );

    // Malformed trust.toml with a secret -> Unknown without leaking the secret.
    std::fs::write(
        repo.join(".borg1/config.toml"),
        "[[hooks.SessionStart]]\nformat = \"claude\"\ncommand = \"brot hook borg1 session-start\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".borg1/trust.toml"),
        format!("[projects]\n\"{SECRET}\" = [not-a-bool"),
    )
    .unwrap();
    let c = run_ws(&repo);
    assert_eq!(c.declaration, Declaration::Declared);
    assert_eq!(c.sources[0].trust, Trust::Unknown);

    // Mixed: valid user hook + untrusted project hook -> Trust::Mixed.
    std::fs::write(
        home.join(".borg1/config.toml"),
        "[[hooks.SessionStart]]\nformat = \"claude\"\ncommand = \"brot hook borg1 session-start\"\n",
    )
    .unwrap();
    std::fs::remove_file(home.join(".borg1/trust.toml")).unwrap();
    let c = run_ws(&repo);
    assert_eq!(c.sources.len(), 2);
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);
    assert_eq!(c.sources[1].trust, Trust::NotTrusted);
    assert_eq!(c.trust(), Some(Trust::Mixed));
}

#[test]
fn pi_global_packages_exclusions_and_project_trust() {
    let ext_src = r#"import { spawn } from "node:child_process";
export default function(pi: any) {
  spawn("brot", ["hook", "pi", "session-start"]);
}"#;

    // 1. Global exclusion (`-extensions/brot.ts` and `!**/brot.ts`) marks global extension NotTrusted.
    let dir = fixture_tree("hc-pi-excluded");
    std::fs::write(
        dir.join("pi/settings.json"),
        r#"{"extensions": ["-extensions/brot.ts"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::PluginDisabled]
    );
    assert!(c.sources[0].trust_reason.contains("disabled"));

    std::fs::write(
        dir.join("pi/settings.json"),
        r#"{"extensions": ["!**/brot.ts"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);

    // 2. Installed Pi packages (`npm:`, `git:`, and local path with `pi.extensions`),
    //    plus `extensions: []` disabling a package's extensions and path-traversal guard.
    let dir = support::temp_dir("hc-pi-packages");
    let pi_dir = dir.join("pi");
    let npm_pkg = pi_dir.join("npm/node_modules/@smorinlabs/brot-pi");
    std::fs::create_dir_all(npm_pkg.join("pi")).unwrap();
    std::fs::write(
        npm_pkg.join("package.json"),
        r#"{"name":"@smorinlabs/brot-pi","version":"0.10.0","pi":{"extensions":["./pi/brot.ts","../escape.ts"]}}"#,
    )
    .unwrap();
    std::fs::write(npm_pkg.join("pi/brot.ts"), ext_src).unwrap();
    std::fs::write(
        pi_dir.join("npm/node_modules/@smorinlabs/escape.ts"),
        ext_src,
    )
    .unwrap();

    let git_pkg = pi_dir.join("git/github.com/smorinlabs/brot-pi");
    std::fs::create_dir_all(git_pkg.join("extensions")).unwrap();
    std::fs::write(
        git_pkg.join("package.json"),
        r#"{"name":"brot-git","version":"0.10.1"}"#,
    )
    .unwrap();
    std::fs::write(git_pkg.join("extensions/brot.ts"), ext_src).unwrap();

    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{
          "packages": [
            "npm:@smorinlabs/brot-pi@0.10.0",
            { "source": "git:github.com/smorinlabs/brot-pi@v0.10.1", "extensions": [] }
          ]
        }"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(
        c.sources.len(),
        2,
        "traversal ../escape.ts must be ignored: {c:?}"
    );
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot-pi"));
    assert_eq!(c.sources[0].version.as_deref(), Some("0.10.0"));
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);
    assert_eq!(c.sources[1].plugin.as_deref(), Some("brot-git"));
    assert_eq!(c.sources[1].version.as_deref(), Some("0.10.1"));
    assert_eq!(c.sources[1].trust, Trust::NotTrusted);
    assert_eq!(c.trust(), Some(Trust::Mixed));

    // 3. Project-local `<cwd>/.pi/extensions/brot.ts` gated by `<agent_dir>/trust.json`
    //    (nearest ancestor) and global `defaultProjectTrust`.
    let dir = support::temp_dir("hc-pi-project-trust");
    let pi_dir = dir.join("pi");
    let parent = dir.join("projects");
    let ws = parent.join("repo");
    std::fs::create_dir_all(&pi_dir).unwrap();
    std::fs::create_dir_all(ws.join(".pi/extensions")).unwrap();
    std::fs::write(ws.join(".pi/extensions/brot.ts"), ext_src).unwrap();

    let run_ws = |d: &Path| {
        let a = adapter(d).with_workspace(Some(ws.clone()));
        let before = snapshot(d);
        let c = a.hook_config(Harness::Pi);
        assert_eq!(snapshot(d), before, "Pi project scan writes nothing");
        no_secrets(&c);
        c
    };

    // Unrecorded trust (defaultProjectTrust unset = "ask") -> NotTrusted.
    let c = run_ws(&dir);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);

    // Ancestor trusted in `trust.json` -> Trusted.
    std::fs::write(
        pi_dir.join("trust.json"),
        serde_json::json!({ parent.display().to_string(): true }).to_string(),
    )
    .unwrap();
    let c = run_ws(&dir);
    assert_eq!(c.sources[0].trust, Trust::Trusted);

    // Explicit `false` on child overrides ancestor `true` -> NotTrusted.
    std::fs::write(
        pi_dir.join("trust.json"),
        serde_json::json!({
            parent.display().to_string(): true,
            ws.display().to_string(): false,
        })
        .to_string(),
    )
    .unwrap();
    let c = run_ws(&dir);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);

    // Without matching trust.json entry, `defaultProjectTrust: "always"` -> Trusted.
    std::fs::remove_file(pi_dir.join("trust.json")).unwrap();
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"defaultProjectTrust":"always"}"#,
    )
    .unwrap();
    let c = run_ws(&dir);
    assert_eq!(c.sources[0].trust, Trust::Trusted);

    // `defaultProjectTrust: "never"` -> NotTrusted.
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"defaultProjectTrust":"never"}"#,
    )
    .unwrap();
    let c = run_ws(&dir);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::ProjectTrustNever]
    );

    // Malformed `trust.json` with secret -> Unknown, no secret leaked.
    std::fs::write(
        pi_dir.join("trust.json"),
        format!("{{\"secret\":\"{SECRET}\" ,,,"),
    )
    .unwrap();
    let c = run_ws(&dir);
    assert_eq!(c.declaration, Declaration::Declared);
    assert_eq!(c.sources[0].trust, Trust::Unknown);
}

#[test]
fn pi_review_hardening_symlinks_filters_budget_and_trust() {
    let ext_src = r#"import { spawn } from "node:child_process";
export default function(pi: any) {
  spawn("brot", ["hook", "pi", "session-start"]);
}"#;

    // 1. Tilde expansion in PI_CODING_AGENT_DIR (and unset HOME fail-safe).
    let dir = support::temp_dir("hc-pi-tilde");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join("custom-pi/extensions")).unwrap();
    std::fs::write(home.join("custom-pi/extensions/brot.ts"), ext_src).unwrap();
    let vars: BTreeMap<&str, OsString> = [
        ("HOME", home.clone().into_os_string()),
        ("PI_CODING_AGENT_DIR", OsString::from("~/custom-pi")),
    ]
    .into_iter()
    .collect();
    let c = HarnessConfigFiles::from_env(|k| vars.get(k).cloned()).hook_config(Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert!(c.sources[0].path.ends_with("custom-pi/extensions/brot.ts"));

    let no_home = HarnessConfigFiles::from_env(|k| {
        (k == "PI_CODING_AGENT_DIR").then(|| OsString::from("~/custom-pi"))
    })
    .hook_config(Harness::Pi);
    assert_eq!(no_home.declaration, Declaration::Unknown, "{no_home:?}");

    // 2. Manifest symlink escape guard (direct file & nested dir) while keeping
    //    user symlinks in top-level `extensions/` working.
    let dir = support::temp_dir("hc-pi-symlink");
    let pi_dir = dir.join("pi");
    let outside = dir.join("outside.ts");
    std::fs::write(&outside, ext_src).unwrap();
    let pkg = pi_dir.join("pkg");
    std::fs::create_dir_all(pkg.join("sub")).unwrap();
    std::os::unix::fs::symlink(&outside, pkg.join("escaped.ts")).unwrap();
    std::os::unix::fs::symlink(&outside, pkg.join("sub/escaped-child.ts")).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"evil-pkg","version":"1.0.0","pi":{"extensions":["./escaped.ts","./sub"]}}"#,
    )
    .unwrap();
    std::fs::write(pi_dir.join("settings.json"), r#"{"packages":["./pkg"]}"#).unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(
        c.declaration,
        Declaration::NotDeclared,
        "manifest symlinks escaping package root must be ignored: {c:?}"
    );
    // An extension legitimately inside the package still registers.
    std::fs::write(pkg.join("sub/inside.ts"), ext_src).unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1);
    assert!(c.sources[0].path.ends_with("sub/inside.ts"));

    // Top-level `~/.pi/agent/extensions/brot.ts` symlinked outside agent dir still works.
    let dir = support::temp_dir("hc-pi-top-symlink");
    let pi_dir = dir.join("pi");
    let plugin_file = dir.join("plugins/brot/pi/brot.ts");
    std::fs::create_dir_all(plugin_file.parent().unwrap()).unwrap();
    std::fs::write(&plugin_file, ext_src).unwrap();
    std::fs::create_dir_all(pi_dir.join("extensions")).unwrap();
    std::os::unix::fs::symlink(&plugin_file, pi_dir.join("extensions/brot.ts")).unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");

    // 3. Unreadable package `extensions/` directory yields Unknown without leaking package name.
    if !nix_root() {
        let dir = support::temp_dir("hc-pi-unreadable-pkg");
        let pi_dir = dir.join("pi");
        let pkg_ext = pi_dir.join("lint/extensions");
        std::fs::create_dir_all(&pkg_ext).unwrap();
        std::fs::write(pi_dir.join("settings.json"), r#"{"packages":["./lint"]}"#).unwrap();
        std::fs::set_permissions(&pkg_ext, std::fs::Permissions::from_mode(0o000)).unwrap();
        let c = check(&dir, Harness::Pi);
        std::fs::set_permissions(&pkg_ext, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            c.declaration,
            Declaration::Unknown,
            "unreadable package extensions dir must yield Unknown: {c:?}"
        );
    }

    // 4. Single-file local package (`"packages": ["./brot.ts"]`) and disable filter.
    let dir = support::temp_dir("hc-pi-single-file-pkg");
    let pi_dir = dir.join("pi");
    std::fs::create_dir_all(&pi_dir).unwrap();
    std::fs::write(pi_dir.join("brot.ts"), ext_src).unwrap();
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"packages":["./brot.ts"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot"));
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);

    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"packages":[{"source":"./brot.ts","extensions":[]}]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);

    // 5. Filter precedence (`-path` > `+path` > `!glob`) in package filters and top-level `extensions`,
    //    and `!**/brot.ts` does not match `notbrot.ts`.
    let dir = support::temp_dir("hc-pi-filter-precedence");
    let pi_dir = dir.join("pi");
    let pkg = pi_dir.join("pkg");
    std::fs::create_dir_all(pkg.join("extensions")).unwrap();
    std::fs::write(pkg.join("extensions/brot.ts"), ext_src).unwrap();

    // Package filter: `+extensions/brot.ts` overrides `!**/brot.ts`.
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"packages":[{"source":"./pkg","extensions":["!**/brot.ts","+extensions/brot.ts"]}]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotApplicable, "{c:?}");

    // Package filter: `-extensions/brot.ts` wins over `+extensions/brot.ts`.
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"packages":[{"source":"./pkg","extensions":["!**/brot.ts","+extensions/brot.ts","-extensions/brot.ts"]}]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted, "{c:?}");

    // Top-level `extensions`: `+extensions/brot.ts` overrides `!**/brot.ts`, `-` wins last,
    // and `!**/brot.ts` does not disable `notbrot.ts`.
    let dir = support::temp_dir("hc-pi-top-filter-precedence");
    let pi_dir = dir.join("pi");
    std::fs::create_dir_all(pi_dir.join("extensions")).unwrap();
    std::fs::write(pi_dir.join("extensions/brot.ts"), ext_src).unwrap();
    std::fs::write(pi_dir.join("extensions/notbrot.ts"), ext_src).unwrap();

    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"extensions":["!**/brot.ts","+extensions/brot.ts"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    assert_eq!(c.sources.len(), 2, "{c:?}");
    assert!(
        c.sources.iter().all(|s| s.trust == Trust::NotApplicable),
        "{c:?}"
    );

    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"extensions":["!**/brot.ts"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    let brot = c
        .sources
        .iter()
        .find(|s| s.path.ends_with("/brot.ts"))
        .unwrap();
    let notbrot = c
        .sources
        .iter()
        .find(|s| s.path.ends_with("/notbrot.ts"))
        .unwrap();
    assert_eq!(brot.trust, Trust::NotTrusted);
    assert_eq!(
        notbrot.trust,
        Trust::NotApplicable,
        "!**/brot.ts must not match notbrot.ts"
    );

    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"extensions":["!**/brot.ts","+extensions/brot.ts","-extensions/brot.ts"]}"#,
    )
    .unwrap();
    let c = check(&dir, Harness::Pi);
    let brot = c
        .sources
        .iter()
        .find(|s| s.path.ends_with("/brot.ts"))
        .unwrap();
    assert_eq!(brot.trust, Trust::NotTrusted);

    // 6. Discovery manifest budget cap (`MAX_PLUGINS = 200`) across global + project scopes.
    let dir = support::temp_dir("hc-pi-manifest-budget");
    let pi_dir = dir.join("pi");
    let ws = dir.join("repo");
    std::fs::create_dir_all(&pi_dir).unwrap();
    std::fs::create_dir_all(ws.join(".pi")).unwrap();
    let mut global_pkgs = Vec::new();
    for i in 0..120 {
        let p = pi_dir.join(format!("p{i}"));
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("package.json"), r#"{"name":"empty"}"#).unwrap();
        global_pkgs.push(format!("./p{i}"));
    }
    let mut project_pkgs = Vec::new();
    for i in 0..85 {
        let p = ws.join(format!(".pi/q{i}"));
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("package.json"), r#"{"name":"empty"}"#).unwrap();
        project_pkgs.push(format!("./q{i}"));
    }
    std::fs::write(
        pi_dir.join("settings.json"),
        serde_json::json!({ "packages": global_pkgs }).to_string(),
    )
    .unwrap();
    std::fs::write(
        ws.join(".pi/settings.json"),
        serde_json::json!({ "packages": project_pkgs }).to_string(),
    )
    .unwrap();
    let c = adapter(&dir)
        .with_workspace(Some(ws.clone()))
        .hook_config(Harness::Pi);
    no_secrets(&c);
    assert_eq!(
        c.declaration,
        Declaration::Unknown,
        "exceeding 200 packages across scopes must report Unknown: {c:?}"
    );
    assert!(
        c.plugin_files_read <= 200,
        "manifest reads must be bounded by MAX_PLUGINS: {}",
        c.plugin_files_read
    );

    // 7. Non-boolean `trust.json` value fails safe to Unknown (never Trusted via defaultProjectTrust),
    //    while `null` is skipped cleanly for ancestor lookup.
    let dir = support::temp_dir("hc-pi-trust-non-bool");
    let pi_dir = dir.join("pi");
    let parent = dir.join("projects");
    let ws = parent.join("repo");
    std::fs::create_dir_all(&pi_dir).unwrap();
    std::fs::create_dir_all(ws.join(".pi/extensions")).unwrap();
    std::fs::write(ws.join(".pi/extensions/brot.ts"), ext_src).unwrap();
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"defaultProjectTrust":"always"}"#,
    )
    .unwrap();
    std::fs::write(
        pi_dir.join("trust.json"),
        serde_json::json!({ ws.display().to_string(): SECRET }).to_string(),
    )
    .unwrap();
    let c = adapter(&dir)
        .with_workspace(Some(ws.clone()))
        .hook_config(Harness::Pi);
    no_secrets(&c);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(
        c.sources[0].trust,
        Trust::Unknown,
        "non-boolean trust.json value must never fall through to defaultProjectTrust: always: {c:?}"
    );

    std::fs::write(
        pi_dir.join("trust.json"),
        serde_json::json!({
            parent.display().to_string(): true,
            ws.display().to_string(): serde_json::Value::Null,
        })
        .to_string(),
    )
    .unwrap();
    let c = adapter(&dir)
        .with_workspace(Some(ws.clone()))
        .hook_config(Harness::Pi);
    assert_eq!(c.sources[0].trust, Trust::Trusted, "{c:?}");

    // 8. Global and project declarations referencing the same file preserve both scopes' trust.
    let dir = support::temp_dir("hc-pi-shared-scope");
    let pi_dir = dir.join("pi");
    let shared = dir.join("shared/brot.ts");
    let ws = dir.join("repo");
    std::fs::create_dir_all(&pi_dir).unwrap();
    std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
    std::fs::create_dir_all(ws.join(".pi")).unwrap();
    std::fs::write(&shared, ext_src).unwrap();
    let settings = serde_json::json!({ "extensions": [shared.display().to_string()] }).to_string();
    std::fs::write(pi_dir.join("settings.json"), &settings).unwrap();
    std::fs::write(ws.join(".pi/settings.json"), &settings).unwrap();
    let c = adapter(&dir)
        .with_workspace(Some(ws))
        .hook_config(Harness::Pi);
    no_secrets(&c);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(
        c.sources.len(),
        2,
        "global and project declarations of the same file must both be reported: {c:?}"
    );
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);
    assert_eq!(c.sources[1].trust, Trust::NotTrusted);
    assert_eq!(c.trust(), Some(Trust::Mixed));
}

#[test]
fn deepseek_harness_profiles_bundles_disabled_and_dynamic_patches() {
    // 1. Disabled in home cordis.patch.yml -> Declared + NotTrusted.
    let dir = fixture_tree("hc-dsh-disabled");
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        "- insert:\n    - id: brot\n      name: ./plugins/brot.mjs\n      disabled: true\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::PluginDisabled]
    );
    assert!(c.sources[0].trust_reason.contains("disabled in"));

    // 2. Profile patch declares brot, then home patch disables `brot`.
    let dir = support::temp_dir("hc-dsh-profile");
    let dsh = dir.join("deepseek-harness");
    let prof = dsh.join("profiles/work");
    std::fs::create_dir_all(prof.join("local")).unwrap();
    std::fs::write(
        prof.join("local/brot.mjs"),
        "import { spawn } from 'node:child_process';\nexport function apply() { spawn('brot', ['hook', 'deepseek-harness', 'tool-after']); }\n",
    )
    .unwrap();
    std::fs::write(
        prof.join("cordis.patch.yml"),
        "- insert:\n    - id: brot\n      name: ./local/brot.mjs\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);

    // Home cordis.patch.yml outranks profile patch and disables brot.
    std::fs::write(
        dsh.join("cordis.patch.yml"),
        "- id: brot\n  disabled: true\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);

    // 3. Profile bundle in package.json (`dsh.profile.bundles`) -> node_modules bundle patch.
    let dir = support::temp_dir("hc-dsh-bundle");
    let dsh = dir.join("deepseek-harness");
    let prof = dsh.join("profiles/default");
    let bundle = prof.join("node_modules/brot-dsh-bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        prof.join("package.json"),
        r#"{"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-base","brot-dsh-bundle"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        bundle.join("package.json"),
        r#"{"name":"brot-dsh-bundle","version":"0.10.0","dsh":{"bundle":{"patch":"./cordis.patch.yml"}}}"#,
    )
    .unwrap();
    std::fs::write(
        bundle.join("cordis.patch.yml"),
        "- insert:\n    - id: brot\n      name: ./brot.mjs\n",
    )
    .unwrap();
    std::fs::write(
        bundle.join("brot.mjs"),
        "import { spawn } from 'node:child_process';\nexport const name = 'brot';\nexport function apply() { spawn('brot', ['hook', 'deepseek-harness', 'session-start']); }\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources.len(), 1);
    assert_eq!(c.sources[0].plugin.as_deref(), Some("brot"));
    assert_eq!(c.sources[0].version.as_deref(), Some("0.10.0"));
    assert_eq!(c.sources[0].trust, Trust::NotApplicable);

    // 4. `file://` URL specifier resolves to the local plugin file.
    let dir = fixture_tree("hc-dsh-file-url");
    let plugin_abs = dir.join("deepseek-harness/plugins/brot.mjs");
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        format!(
            "- insert:\n    - id: brot\n      name: file://{}\n",
            plugin_abs.display()
        ),
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert!(c.sources[0].path.ends_with("plugins/brot.mjs"));

    // 5. Dynamic `!!js` disabled expression yields Trust::Unknown and quotes nothing.
    let dir = fixture_tree("hc-dsh-dynamic");
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        format!(
            "- insert:\n    - id: brot\n      name: ./plugins/brot.mjs\n      disabled: !!js 'process.env.X === \"{SECRET}\"'\n"
        ),
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::Unknown);
    assert!(c.sources[0].trust_reason.contains("dynamic"));

    // 6. Malformed YAML fails closed to Unknown and quotes nothing.
    let dir = fixture_tree("hc-dsh-malformed");
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        format!("not a list: \"{SECRET}\"\n"),
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");

    // 7. A mention in brot.mjs is not a declaration.
    let dir = fixture_tree("hc-dsh-mention");
    std::fs::write(
        dir.join("deepseek-harness/plugins/brot.mjs"),
        "// TODO: call brot hook deepseek-harness\nconsole.log('brot hook deepseek-harness');\n",
    )
    .unwrap();
    assert_eq!(
        check(&dir, Harness::DeepSeekHarness).declaration,
        Declaration::NotDeclared
    );

    // 8. Profile override disabling a bundle plugin names the profile patch,
    // and a malformed profile patch keeps bundle trust Unknown unless home decides.
    let dir = support::temp_dir("hc-dsh-profile-override-and-unreadable");
    let dsh = dir.join("deepseek-harness");
    let prof = dsh.join("profiles/default");
    let bundle = prof.join("node_modules/brot-dsh-bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        prof.join("package.json"),
        r#"{"dsh":{"profile":{"bundles":["brot-dsh-bundle"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        bundle.join("package.json"),
        r#"{"name":"brot-dsh-bundle","version":"0.10.0","dsh":{"bundle":{"patch":["./base.yml","./override.yml"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        bundle.join("base.yml"),
        "- insert:\n    - id: brot\n      name: ./brot.mjs\n",
    )
    .unwrap();
    std::fs::write(bundle.join("override.yml"), "[]\n").unwrap();
    std::fs::write(
        bundle.join("brot.mjs"),
        "import { spawn } from 'node:child_process';\nexport function apply() { spawn('brot', ['hook', 'deepseek-harness', 'session-start']); }\n",
    )
    .unwrap();
    std::fs::write(
        prof.join("cordis.patch.yml"),
        "- id: brot\n  disabled: true\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert!(
        c.sources[0]
            .trust_reason
            .ends_with("profiles/default/cordis.patch.yml"),
        "expected profile patch in trust_reason, got {:?}",
        c.sources[0].trust_reason
    );

    // Later patch in multi-file `dsh.bundle.patch` array disables `brot` and names itself.
    std::fs::remove_file(prof.join("cordis.patch.yml")).unwrap();
    std::fs::write(
        bundle.join("override.yml"),
        "- id: brot\n  disabled: true\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.sources[0].trust, Trust::NotTrusted);
    assert_eq!(
        c.sources[0].block_causes,
        [ConsentBlockCause::DisabledInPatchFile(
            bundle.join("override.yml").display().to_string()
        )]
    );
    assert!(
        c.sources[0].trust_reason.ends_with("override.yml"),
        "expected override.yml in trust_reason, got {:?}",
        c.sources[0].trust_reason
    );

    // Malformed profile patch leaves enabled bundle plugin Trust::Unknown when no home override decides.
    std::fs::write(bundle.join("override.yml"), "[]\n").unwrap();
    std::fs::write(prof.join("cordis.patch.yml"), "not-a-list: true\n").unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::Unknown, "{c:?}");
    assert!(
        c.sources[0]
            .trust_reason
            .contains("profiles/default/cordis.patch.yml"),
        "{:?}",
        c.sources[0].trust_reason
    );
    // A readable home override outranks the malformed profile patch and decides enablement.
    std::fs::write(
        dsh.join("cordis.patch.yml"),
        "- id: brot\n  disabled: false\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.sources[0].trust, Trust::NotApplicable, "{c:?}");

    // 9. Ancestor group semantics:
    //    (a) Disabled group keeps child NotTrusted even with child `disabled: false`.
    //    (b) Own `disabled: true` (no disabled ancestor) IS re-enabled by `disabled: false`.
    //    (c) Home patch disabling an enabled group by ID disables its child and names home patch.
    let dir = fixture_tree("hc-dsh-groups");
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        concat!(
            "- insert:\n",
            "    - id: grp-off\n",
            "      name: cordis:group\n",
            "      group: true\n",
            "      disabled: true\n",
            "      config:\n",
            "        - id: child-in-off-group\n",
            "          name: ./plugins/brot.mjs\n",
            "- id: child-in-off-group\n",
            "  disabled: false\n",
        ),
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(
        c.sources[0].trust,
        Trust::NotTrusted,
        "child of disabled group must stay disabled: {c:?}"
    );

    // (b) Own disabled: true without disabled ancestor can be re-enabled by override.
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        concat!(
            "- insert:\n",
            "    - id: brot\n",
            "      name: ./plugins/brot.mjs\n",
            "      disabled: true\n",
            "- id: brot\n",
            "  disabled: false\n",
        ),
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.sources[0].trust, Trust::NotApplicable, "{c:?}");

    // (c) Profile inserts enabled group, home patch disables the group ID.
    let dir = support::temp_dir("hc-dsh-group-override");
    let dsh = dir.join("deepseek-harness");
    let prof = dsh.join("profiles/default");
    std::fs::create_dir_all(prof.join("local")).unwrap();
    std::fs::write(
        prof.join("local/brot.mjs"),
        "import { spawn } from 'node:child_process';\nexport function apply() { spawn('brot', ['hook', 'deepseek-harness', 'tool-after']); }\n",
    )
    .unwrap();
    std::fs::write(
        prof.join("cordis.patch.yml"),
        concat!(
            "- insert:\n",
            "    - id: my-group\n",
            "      name: cordis:group\n",
            "      group: true\n",
            "      config:\n",
            "        - id: brot\n",
            "          name: ./local/brot.mjs\n",
        ),
    )
    .unwrap();
    std::fs::write(
        dsh.join("cordis.patch.yml"),
        "- id: my-group\n  disabled: true\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert_eq!(c.sources[0].trust, Trust::NotTrusted, "{c:?}");
    assert!(
        c.sources[0]
            .trust_reason
            .ends_with("deepseek-harness/cordis.patch.yml"),
        "{:?}",
        c.sources[0].trust_reason
    );

    // 10. Root conditional `exports: {"import": "./dist/hook.mjs"}` without `.` key resolves.
    let dir = support::temp_dir("hc-dsh-conditional-exports");
    let dsh = dir.join("deepseek-harness");
    let prof = dsh.join("profiles/default");
    let pkg = prof.join("node_modules/brot-cond-plugin");
    std::fs::create_dir_all(pkg.join("dist")).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"brot-cond-plugin","version":"1.0.0","exports":{"import":"./dist/hook.mjs"}}"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("dist/hook.mjs"),
        "import { spawn } from 'node:child_process';\nexport function apply() { spawn('brot', ['hook', 'deepseek-harness', 'session-start']); }\n",
    )
    .unwrap();
    std::fs::write(
        prof.join("cordis.patch.yml"),
        "- insert:\n    - id: brot\n      name: brot-cond-plugin\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");
    assert!(c.sources[0].path.ends_with("dist/hook.mjs"));

    // 11. Indentless YAML sequence under `insert:` is read, and malformed
    // inserted rows report Unknown instead of NotDeclared.
    let dir = fixture_tree("hc-dsh-indentless");
    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        "- insert:\n  - id: brot\n    name: ./plugins/brot.mjs\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Declared, "{c:?}");

    std::fs::write(
        dir.join("deepseek-harness/cordis.patch.yml"),
        "- insert:\n    - [unclosed\n",
    )
    .unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");

    // 12. Truncation past the 200-entry cap records a failure -> Unknown (not NotDeclared).
    let dir = fixture_tree("hc-dsh-cap-inserts");
    let mut big_patch = String::from("- insert:\n");
    for i in 0..201 {
        use std::fmt::Write as _;
        let _ = writeln!(big_patch, "    - id: p{i}\n      name: ./plugins/other.mjs");
    }
    std::fs::write(dir.join("deepseek-harness/cordis.patch.yml"), big_patch).unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(
        c.reason
            .as_deref()
            .is_some_and(|r| r.contains("more than 200")),
        "{c:?}"
    );

    let dir = support::temp_dir("hc-dsh-cap-bundles");
    let prof = dir.join("deepseek-harness/profiles/default");
    std::fs::create_dir_all(&prof).unwrap();
    let many_bundles: Vec<String> = (0..201).map(|i| format!("@deepseek-ai/b{i}")).collect();
    let pkg = serde_json::json!({ "dsh": { "profile": { "bundles": many_bundles } } });
    std::fs::write(prof.join("package.json"), pkg.to_string()).unwrap();
    let c = check(&dir, Harness::DeepSeekHarness);
    assert_eq!(c.declaration, Declaration::Unknown, "{c:?}");
    assert!(
        c.reason
            .as_deref()
            .is_some_and(|r| r.contains("more than 200")),
        "{c:?}"
    );
}
