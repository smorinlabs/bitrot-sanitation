# CLI Standard Conformance — `brot`

Seeded by the `cli-standards` skill in plan mode on 2026-11-12. Nothing is built yet, so this records the design's intended conformance. The interface spec is `docs/design.md` §12–§14.

| | |
|---|---|
| **Standard** | CLI Design Standard v1.4.14 |
| **Profile** | Standard (noun-verb, R1.1). Appendix A is not met: more than 7 commands over objects, blockers, sessions, quarantine, and the database. |
| **Tier** | standard |
| **Owner** | Steve Morin |

## Applicability

| Axis | Applies | Reason if N/A |
|---|---|---|
| Config (§5) | yes | — |
| Networked (§10) | no | `brot` talks to no remote API itself. Its only network effects come from spawning the user's own `git` and `gh` (NFR-2), which own auth, TLS, pagination and rate limits. A `gh` auth failure still maps to exit 4 (R6.1). |
| Destructive ops (§8) | yes | — |
| Scripted consumers (R7.2/R7.8) | yes | — |
| Async / long-running | no | Every command is a bounded, synchronous operation; the background blocker evaluation is a detached child process, not a command the user waits on |
| Streaming / watch | no | No `--watch` or `--follow` command in v1 (OOS-12) |
| Plugins (R9.11) | no | External object-type loading is deferred (D-20, OOS-5) |
| Caching / offline (R5.9) | no | Stored blocker results are durable state, not a cache of remote data, and every read shows its "as of" time |
| Secrets handled (R5.5/R5.6) | no | `brot` stores no secrets (FR-CLOUD-2); check commands are argv only, and their output is logged, never interpreted |

## Waived SHOULDs

| Rule | Deviation | Rationale | Owner / date |
|---|---|---|---|
| R2.1 | The removal verb is `clean`, not `delete` (`brot object clean`) | Cleaning closes a PR, prints a command for a cloud object, and may quarantine a file; `delete` misdescribes three of the seven types (`docs/design.md` §12.3) | Steve Morin / 2026-11-12 |

## Publishable-tier delta (not required at `standard`)

- R9.14 conformance fixtures in CI.
- R7.12 error-code catalog exposed as `brot help errors`. The catalog exists in `docs/design.md` §14.

## Audit history

| Date | Standard version | Mode | Result |
|---|---|---|---|
| 2026-11-12 | 1.4.14 | plan | Interface spec (`docs/design.md` §12–§14) checked against Appendix C. No MUST deviation found in the design; one SHOULD waiver (R2.1). Runtime behaviors (streams, exit codes, signals, help shape) are unverified until P01 builds the binary. |
