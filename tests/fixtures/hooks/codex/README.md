# Codex hook fixtures: not captured

- **Harness version:** `codex --version` = `codex-cli 0.169.0`.
- **Date:** 2026-11-14.
- **Result:** no payload captured. This directory holds no fixtures.

## Why

Two facts, together, leave no permitted route:

1. **The login cannot be isolated.** `CODEX_HOME=<scratch> codex login status` prints `Not logged in`, and `codex exec --help` says `--ignore-user-config` still takes auth from `CODEX_HOME`. A run must use the real `~/.codex`.
2. **Hooks need persisted trust.** Codex runs a non-managed hook only after its exact definition is trusted, and records that trust as `[hooks.state."<source>:<event>:<n>:<n>"] trusted_hash = "sha256:…"` in `~/.codex/config.toml`. Trusting would write the owner's config, which this task forbids.
   - A run with `--ignore-user-config --ephemeral` and capture hooks passed as `-c "hooks.SessionStart=[{hooks=[{type=\"command\",command=\"…\"}]}]"` (pointed at an unreachable model provider, so no model cost) produced no hook output. The most likely reason is that they were skipped as untrusted. Two other explanations were not ruled out: that the `-c` inline-table shape was not accepted, or that no hook fired before the unreachable provider failed. A run with the trust bypass that still captures nothing would point to one of those two.
   - The per-run escape, `--dangerously-bypass-hook-trust`, was refused by this session's permission classifier. It would also run every hook in the owner's `~/.codex/hooks.json` (herdr, Orca, rex, atuin) unless `--ignore-user-config` also drops that file, which is undocumented.

## What the capture run would be

```bash
cd <scratch>/codex/repo   # throwaway git repo: one commit with existing.txt = "seed"
codex exec --ignore-user-config --ephemeral -s workspace-write --json \
  -c 'hooks.SessionStart=[{hooks=[{type="command",command="<capture> SessionStart"}]}]' \
  … one -c per event: SessionEnd UserPromptSubmit PostToolUse PostToolUseFailure SubagentStart SubagentStop PreCompact PostCompact Stop …
  --dangerously-bypass-hook-trust "<same prompt as the other harnesses>"
```

The owner steps are in `docs/research/p04-hook-payloads.md` (section "Codex: owner steps").

## Side effects on the owner's state

Config checksums unchanged. The two trial runs used `--ephemeral`, so they wrote no rollout file. They may have appended to `~/.codex/logs_2.sqlite` and `~/.codex/state_5.sqlite`; another live Codex session on the machine was writing those files at the same time, so the two cannot be told apart.
