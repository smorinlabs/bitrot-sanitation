# Pi (`@earendil-works/pi`) hook fixtures

Payloads modeled from live `/opt/homebrew/bin/pi` (`1.10.0`) probes on 2026-12-17 using isolated `--agent-dir` and `--session-dir` temporary directories and a mock local provider via `-e` in print mode (`-p`), `--fork`, `--no-session`, and RPC mode (`--mode rpc` for `compact`, `fork`, and `new_session`). See `docs/research/pi.md`.

Pi has no declarative shell hooks; the companion TypeScript extension in `bitrot-sanitation-skill` subscribes to in-process events (`session_start`, `session_shutdown`, `session_compact`, `tool_call`, `tool_result`) and pipes trimmed JSON payloads to `brot hook pi <event>`.

Redactions follow `tests/fixtures/hooks/README.md`:
- Repo path: `/Users/USER/src/demo`
- Home directory: `/Users/USER`
- Session UUIDs: `00000000-0000-4000-8000-000000000001`..`00000000-0000-4000-8000-000000000004`
