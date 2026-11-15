# CLI Standard Conformance — `brot`

Seeded by the `cli-standards` skill in plan mode on 2026-11-12. Updated on 2026-11-14 for the P05 commands (v0.5.0), from runs of the built binary in a sandbox and from the tests named below. The interface spec is `docs/design.md` §12–§14.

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
| Networked (§10) | no | `brot` talks to no remote API itself. Its only network effects come from spawning the user's own `git` and `gh` (NFR-2), which own auth, TLS, pagination and rate limits. A `gh` auth failure still maps to exit 4 (R6.1). In P05 brot runs no `git fetch` and no `git push`; the network calls of a clean are `gh` blocker evaluation, `gh pr view` and `gh pr close` |
| Destructive ops (§8) | yes | — |
| Scripted consumers (R7.2/R7.8) | yes | — |
| Async / long-running | no | Every command is a bounded, synchronous operation; the background blocker evaluation is a detached child process, not a command the user waits on |
| Streaming / watch | no | No `--watch` or `--follow` command in v1 (OOS-12) |
| Plugins (R9.11) | no | External object-type loading is deferred (D-20, OOS-5) |
| Caching / offline (R5.9) | no | Stored blocker results are durable state, not a cache of remote data, and every read shows its "as of" time |
| Secrets handled (R5.5/R5.6) | no | `brot` stores no secrets (FR-CLOUD-2); check commands are argv only, and their output is logged, never interpreted |

## The P05 commands (v0.5.0)

The commands P05 adds, with the flags each takes besides the global ones (read from `brot <command> --help`):

| Command | Command-local flags | What it removes or changes |
|---|---|---|
| `brot object clean <ids>…` | `--dry-run`, `-y/--yes`, `--mode quarantine\|trash\|hard`, `-f/--force`, `--force-agent`, `--override <key>` (repeatable), `--reason <text>`, `--fail-fast` | Quarantines, trashes or deletes a file or directory; removes a worktree with `git worktree remove`; deletes a local branch after writing a backup ref; closes a PR. For a remote branch it prints the push command and runs nothing |
| `brot object restore <id>` | none | Moves a held item back to its original path by one exclusive rename; never replaces an existing entry |
| `brot quarantine list` | none | Read-only: each held item, its original path, and the area that holds it |
| `brot quarantine purge [<ids>…]` | `--older-than <duration>`, `--dry-run`, `-y/--yes` | Deletes held items past the retention window, or the named objects' held items whatever their age |
| `brot doctor --fix --assume-lost <id> --reason <text>` | `--assume-lost <id>` and `--reason <text>`; the parser requires both together and `--fix` | Ends a claim or a held row that normal recovery reports and cannot end. It changes database rows only and never moves or deletes a file |

### Rules checked for these commands

| Rule | Severity | Result | Evidence |
|---|---|---|---|
| R6.1 exit-code scheme | MUST | Conformant. Observed: usage errors (`BROT201`) exit 2: `--force-agent` without `--reason`, `--override` without `--force` or `--force-agent`, a key that is never overridable (`BROT504:locked`), `--assume-lost` without `--reason` or without `--fix`. Not found (`BROT301`) exits 3: an unregistered ID, `quarantine purge <id>` with no held row. Authorization (`BROT402`) exits 4: `--force` without a TTY, `--assume-lost` from an `unattributed` caller. Preconditions (`BROT503`) exit 5: a clean of a `cleaned` object, `--assume-lost` where normal recovery applies. Missing consent (`BROT205`) exits 2 | sandbox runs of the v0.5.0 binary; `tests/p05_status_table.rs`, `tests/p05_writes.rs` |
| R6.3 partial failure | SHOULD | Conformant. `object clean` with several IDs continues past a failed object, prints one result per object (observed: `obj_2 refused BROT503: …`, then `obj_3 planned`), and exits 1 carrying the first failure's error: the results are printed, then the command fails. With one ID it exits with that object's own code. `--fail-fast` stops at the first failure and exits with its code (observed: exit 5). A signal outranks every other result and stops the batch. `quarantine purge` reports each row it skipped (lock held, evidence unavailable, an unfinished restore) and exits 1 when it skipped any; with one named ID it exits with that row's own code (`BROT508` for a locked row). Before it purges anything, `quarantine purge <ids>…` checks that every named ID has a held row, and one without refuses the whole command with `BROT301` (observed: nothing purged). `doctor --fix` exits with the error of a recovery that ended in error, or 1 when several did; a state that recovery reports and leaves is a finding and keeps exit 0 | sandbox runs; `tests/clean_pipeline.rs::ts20_batches_continue_past_a_failure_and_exit_1`; `crates/core/src/service/quarantine_tests.rs::ts05_restore_and_purge_exclude_each_other_through_the_lock`; the `exit_error` functions of `crates/cli/src/{clean,quarantine,doctor}.rs` |
| R7.1 stdout vs stderr | MUST | Conformant. Results and the printed plan go to stdout; the confirmation prompt, errors and hints go to stderr | sandbox runs |
| R7.8 machine-readable errors | MUST | Conformant. Under `-o json` a failure prints `{"error":{"code":"BROT301","message":"object obj_99 is not registered"}}` on stderr and nothing on stdout. A batch's per-object results are in the stdout document, and the exit status follows R6.3 | sandbox run |
| R8.1 confirm destructive actions | MUST | Conformant. At a TTY, `object clean` and `quarantine purge` print the plan and `proceed? [y/N]` on stderr. An `n` or an empty answer refuses with `BROT205`, exit 2, and nothing is cleaned (observed through `script(1)`). `--yes` is the consent bypass. `--force` and `--force-agent` clear only the guard refusals named with `--override <key>`; they never supply consent, so a forced clean at a TTY still prompts unless `--yes` is given. With no TTY there is no prompt (FR-DEL-8). brot never opens `/dev/tty` | sandbox runs; `confirm` in `crates/core/src/service/clean/pipeline.rs`; `crates/core/src/service/clean/tests.rs::ts20_the_confirmation` |
| R8.2 non-interactive use | MUST | Conformant. Every P05 command runs without a TTY. `--no-input` without `--yes` fails with `BROT205`, exit 2, for `object clean` and `quarantine purge`, also when no TTY is attached. `--force` requires a human caller at a TTY (`BROT402`, exit 4, otherwise); the non-interactive path is `--force-agent --reason <text>` (design §9.2) | sandbox runs |
| R8.6 dry-run output | SHOULD | Conformant. `object clean --dry-run` prints, per object, the effects, every path the clean would remove or move, the quarantine destination and its area (the attempt number shown as `<n>`), the backup refs, the files git ignores that a worktree removal deletes, the undo command, and every refusal with its key. `-o json` gives the same plan as one document. Validation is local except for the `gh` calls named under Applicability. `quarantine purge --dry-run` lists what would be purged (`obj_1 would purge <path>`) | sandbox runs; `tests/p05_e2e.rs`, `tests/clean_dry_run.rs` |
| R9.6 signals | MUST | Conformant. SIGINT and SIGTERM before a point of no return release the claim and exit 130 / 143; after one, the clean finishes and then exits 130 / 143. Ctrl-C at the confirmation prompt exits 130 at once | `tests/p05_e2e.rs::slow::ts14_real_sigint_and_sigterm`; `tests/clean_pipeline.rs` (`ts14_*`, `slow::r2n4_sigint_at_the_prompt_exits_130_at_once`) |
| R3.3, R3.4 flag forms | MUST / SHOULD | Conformant. Every new flag is long-form kebab-case; the only short letters are the reserved `-f` and `-y` | `--help` output |

### Platform notes for users

- A clean of a worktree or a branch needs git 2.45.0 or newer, the first release that honours `GIT_NO_LAZY_FETCH`. An older git refuses with `BROT103`.
- `--mode trash` works on macOS only. On Linux it is `BROT203`, exit 2.
- An item on another volume than the database is quarantined beside itself, in `<parent>/.brot-quarantine-<uid>/`, and stays there. Nothing is copied between volumes.

### Not verified by running the binary in this pass

- `trash` mode, because it would move a file into the real Trash. `tests/quarantine_volumes.rs` covers it on macOS, on a disk image.
- A `quarantine purge` that skips a locked row. The test named in the R6.3 row asserts it.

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
| 2026-11-14 | 1.4.14 | check (P05, v0.5.0) | The P05 commands (`object clean`, `object restore`, `quarantine list`, `quarantine purge`, `doctor --fix --assume-lost`) checked against R3.3, R3.4, R6.1, R6.3, R7.1, R7.8, R8.1, R8.2, R8.6 and R9.6, by running the binary in a sandbox and, for signals, by reading the tests named above. No MUST deviation found and no new waiver. `trash` mode and a purge that skips a locked row were not run by hand. |
