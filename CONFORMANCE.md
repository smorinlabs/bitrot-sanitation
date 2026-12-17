# CLI Standard Conformance — `brot`

Seeded by the `cli-standards` skill in plan mode on 2026-11-12. Updated on 2026-11-14 for the P05 commands (v0.5.0) and on 2026-11-15 for the P06 cloud objects and check commands (v0.6.0), from runs of the built binary in a sandbox and from the tests named below. The interface spec is `docs/design.md` §12–§14. Re-pinned on 2026-11-15 to v1.4.15, which lists exit 129 for a tool that stops on SIGHUP (R6.1, R9.6); every row below was re-read against it (P09, v0.7.0).

| | |
|---|---|
| **Standard** | CLI Design Standard v1.4.15 |
| **Profile** | Standard (noun-verb, R1.1). Appendix A is not met: more than 7 commands over objects, blockers, sessions, quarantine, and the database. |
| **Tier** | standard |
| **Owner** | Steve Morin |

## Applicability

| Axis | Applies | Reason if N/A |
|---|---|---|
| Config (§5) | yes | — |
| Networked (§10) | no | `brot` talks to no remote API itself. Its only network effects come from spawning the user's own `git` and `gh` (NFR-2), and from P06 the user's own check commands, which own auth, TLS, pagination and rate limits. A `gh` auth failure still maps to exit 4 (R6.1). In P05 brot runs no `git fetch` and no `git push`; the network calls of a clean are `gh` blocker evaluation, `gh pr view` and `gh pr close`. A check command is a program the user names that may reach a provider's API. It runs only in `blocker evaluate` (on-demand trigger), `doctor --fix` and `object mark-cleaned`; never in `object clean`, a hook, the session-start refresh, or a report-only `doctor`. Each run is bounded by its timeout (30 s default, at most 10 min, `--check-timeout`), and brot never retries it (R9.5) |
| Destructive ops (§8) | yes | — |
| Scripted consumers (R7.2/R7.8) | yes | — |
| Async / long-running | no | Every command is a bounded, synchronous operation; the background blocker evaluation is a detached child process, not a command the user waits on. A command that runs check commands waits for each one, bounded by its timeout (30 s default, at most 10 min) |
| Streaming / watch | no | No `--watch` or `--follow` command in v1 (OOS-12) |
| Plugins (R9.11) | no | External object-type loading is deferred (D-20, OOS-5) |
| Caching / offline (R5.9) | no | Stored blocker results are durable state, not a cache of remote data, and every read shows its "as of" time |
| Secrets handled (R5.5/R5.6) | no | `brot` defines no secret input and stores no credential (FR-CLOUD-2): a check command uses the provider tool's own login, through the caller's environment. A delete or check command is an argument vector that brot stores and shows verbatim, without redaction: in the registration's recorded `argv:`, `object view` (table and JSON), the `run:` line of `object clean`, the `running the check command of …` warning, `db export`, and the action log. The action log also keeps the first 4096 bytes of each check run's stdout and stderr (observed: a token printed by a check script appears in `object view -o json` and `db export`). So an argument vector must not carry a credential; since the P06 review the help of `--delete-command` and `--check-command` says so. Since P09 (v0.7.0) the database, its `-wal` and `-shm` files, its backups and export files are created mode 0600 (observed: `stat -f '%Lp'` prints `600`); a database created 0644 by an earlier version keeps that mode (design §11, as built P09) |

## The P05 commands (v0.5.0)

The commands P05 adds, with the flags each takes besides the global ones (read from `brot <command> --help`):

| Command | Command-local flags | What it removes or changes |
|---|---|---|
| `brot object clean <ids>…` | `--dry-run`, `-y/--yes`, `--mode quarantine\|trash\|hard\|archive\|backup-ref\|close`, `-f/--force`, `--force-agent`, `--override <key>` (repeatable), `--reason <text>`, `--fail-fast` | Quarantines, trashes or deletes a file or directory; archives or removes a worktree with `git worktree remove`; deletes a local branch after writing a backup ref; marks a merged/closed PR cleaned or closes an open PR when overridden with `BROT504:pr-open` (preserving the remote head branch). For a remote branch it prints the push command and runs nothing |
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
| R8.1 confirm destructive actions | MUST | Conformant. At a TTY, `object clean` and `quarantine purge` print the plan and `proceed? [y/N]` on stderr. An `n` or an empty answer refuses with `BROT205`, exit 2, and nothing is cleaned (observed through `script(1)`). `--yes` is the consent bypass. `--force` and `--force-agent` clear only the guard refusals named with `--override <key>`; they never supply consent, so a forced clean at a TTY still prompts unless `--yes` is given. With no TTY there is no prompt (FR-DEL-8). brot never opens `/dev/tty`. From P06, a clean of a cloud object only prints its delete command, so it does not prompt (see the P06 R8.1 row) | sandbox runs; `confirm` in `crates/core/src/service/clean/pipeline.rs`; `crates/core/src/service/clean/tests.rs::ts20_the_confirmation` |
| R8.2 non-interactive use | MUST | Conformant. Every P05 command runs without a TTY. `--no-input` without `--yes` fails with `BROT205`, exit 2, for `object clean` and `quarantine purge`, also when no TTY is attached. `--force` requires a human caller at a TTY (`BROT402`, exit 4, otherwise); the non-interactive path is `--force-agent --reason <text>` (design §9.2) | sandbox runs |
| R8.6 dry-run output | SHOULD | Conformant. `object clean --dry-run` prints, per object, the effects, every path the clean would remove or move, the quarantine destination and its area (the attempt number shown as `<n>`), the backup refs, the files git ignores that a worktree removal deletes, the undo command, and every refusal with its key. `-o json` gives the same plan as one document. Validation is local except for the `gh` calls named under Applicability. `quarantine purge --dry-run` lists what would be purged (`obj_1 would purge <path>`) | sandbox runs; `tests/p05_e2e.rs`, `tests/clean_dry_run.rs` |
| R9.6 signals | MUST | Conformant. SIGINT, SIGTERM and SIGHUP before a point of no return release the claim and exit 130 / 143 / 129; after one, the clean finishes and then exits 130 / 143 / 129. Ctrl-C at the confirmation prompt exits 130 at once | `tests/p05_e2e.rs::slow::ts14_real_sigint_and_sigterm`; `tests/clean_pipeline.rs` (`ts14_*`, `slow::r2n4_sigint_at_the_prompt_exits_130_at_once`) |
| R3.3, R3.4 flag forms | MUST / SHOULD | Conformant. Every new flag is long-form kebab-case; the only short letters are the reserved `-f` and `-y` | `--help` output |

### Platform notes for users

- A clean of a worktree or a branch needs git 2.45.0 or newer, the first release that honours `GIT_NO_LAZY_FETCH`. An older git refuses with `BROT103`.
- `--mode trash` works on macOS only. On Linux it is `BROT203`, exit 2.
- An item on another volume than the database is quarantined beside itself, in `<parent>/.brot-quarantine-<uid>/`, and stays there. Nothing is copied between volumes.

### Not verified by running the binary in this pass

- `trash` mode, because it would move a file into the real Trash. `tests/quarantine_volumes.rs` covers it on macOS, on a disk image.
- A `quarantine purge` that skips a locked row. The test named in the R6.3 row asserts it.

## The P06 commands and flags (v0.6.0)

P06 adds cloud objects with a stored delete command and an optional check command (design §11). The flags it adds, and the commands whose behaviour it changes, read from `brot <command> --help`:

| Command | Flags P06 adds | What changes |
|---|---|---|
| `brot object register --type cloud` | `--provider <NAME>`, `--account <ID>`, `--region <REGION>`, `--resource-type <TYPE>`, `--resource-id <ID>` (all five together, in place of the `LOCATOR` positional); `--delete-command <JSON>`; `--check-command <JSON>`; `--check-timeout <DURATION>` | A new cloud object needs `--delete-command`. Each command is a JSON array of strings; a shell command line is refused. A check command's program must be an absolute path, and only a `human` caller may set a check command or its timeout |
| `brot object update <id>` | `--delete-command <JSON>`, `--check-command <JSON>`, `--check-timeout <DURATION>` (each conflicts with `--status`) | Changes the stored commands under the same rules |
| `brot object clean <ids>…` | none | A cloud object's plan only prints its delete command (outcome `printed`): brot runs nothing, takes no claim, and leaves the status unchanged. It runs no check command, in a real run or a dry run |
| `brot object mark-cleaned <id>` | none | Runs the check command first, when there is one: gone gives `cleaned [verified gone]`; exists refuses with `BROT503`, exit 5, and records the run; unknown or a timeout gives `cleaned [not verifiable]`, exit 0 |
| `brot blocker evaluate` | none (`--trigger` predates P06) | Evaluates the new `cloud-gone` condition (`blocker add --condition cloud-gone`) by running the named cloud object's check command. `--trigger session-start` leaves `cloud-gone` blockers out |
| `brot doctor --fix` | none | Runs check commands for existence and `cloud-gone` blockers. Report-only `doctor` runs none and prints `note: its check command was not run: …` |
| `brot db import --file <path>` | none | Drops every check command and timeout and lists each dropped one; delete commands are imported unchanged |

Every check run appends one `check-run` action. The command that runs the check never prints the check's output on its stdout or stderr; the output is kept in the action log, which later reads (`object view`, `db export`) print. Before each run, brot prints one warning line on stderr, `running the check command of <id>: <command> (set by: …)`; `-q` drops it.

### Rules checked for these commands

| Rule | Severity | Result | Evidence |
|---|---|---|---|
| R6.1 exit-code scheme | MUST | Conformant under v1.4.15 (re-pinned 2026-11-15). Usage (`BROT201`) exits 2: a shell string for `--delete-command`, a new cloud object without `--delete-command`, a check program that is not an absolute path, `--check-timeout` on an object with no check command. Authorization (`BROT402`) exits 4: an `agent` caller setting a check command or its timeout, an `unattributed` caller registering a new cloud object. Precondition (`BROT503`) exits 5: `object mark-cleaned` when the check command says the resource exists. A SIGHUP exits 129 (`BROT903`, P06 review F5): v1.4.15 lists `129` "only for a tool that stops on SIGHUP", and brot stops on it (R9.6). Under v1.4.14 this was the one open MUST, since its closed table listed no code for SIGHUP. P26 (v0.10.0) rewords these refusals without changing a code or an exit: a live object found missing that a second clean could only refuse (a file, a directory, a deleted branch, a worktree git no longer lists, any other type stage 1 refuses once `gone`) is `BROT502`, exit 5, with `obj_1: it is gone (found missing by object clean); recorded as gone; there is nothing left to clean` (a dry run says `a clean would record it as gone; nothing was written`), while a worktree git still lists keeps `corrected, run the clean again`; an existence that changes between stage 2's two reads is `BROT502`, exit 5, with `obj_1: its existence changed while it was checked; nothing was written; check what is at its path, then run a dry run again`; an object already recorded gone is `BROT503`, exit 5, with `obj_1 is recorded as gone; nothing to clean` and hint `if it is back on disk, register it again` (a `worktree` git no longer lists says `obj_1 is gone and git no longer lists it`; a `cloud` object with a check command says `obj_1 is gone` with the `brot object mark-cleaned obj_1` hint); a refusal at stage 3 names every gate at once and stays `BROT503`, exit 5. A usage error keeps clap's suggestion and exits 2: `brot object regster x` gives `BROT201`, `did you mean 'register'?`, hint `run 'brot object --help'`; every spelling of the output option clap accepts (`-o json`, `-ojson`, `-o=json`, `--output=json`, `-qo json`, `-qojson`, `--json`) gives the one-line JSON envelope with the same hint. | sandbox runs of the v0.6.0 binary; `tests/cli_cloud_signals.rs`; design §14; v0.10.0 binary runs in a sandbox, `crates/cli/src/tests_support.rs`, `crates/core/src/service/clean/tests.rs` |
| R7.1 stdout vs stderr | MUST | Conformant. Results, the clean plan and its `run:` line go to stdout. The pre-run warning, errors and hints go to stderr. The command that runs a check prints none of the check's output on either stream (observed: `resource present` from a check script was not printed by `mark-cleaned`); `object view` and `db export` print it later from the action log | sandbox runs; `tests/cli_cloud.rs::mark_cleaned_runs_the_check_and_keeps_its_output_off_the_terminal` |
| R7.8 machine-readable errors | MUST | Conformant. Under `-o json`, `{"error":{"code":"BROT402","message":"an agent caller cannot set or change a check command; …","hint":"…"}}` and the `BROT503` refusal of `mark-cleaned` go to stderr, with nothing on stdout (observed with the streams captured apart). When a check ran first, stderr holds the plain-text `warning: running the check command of …` line before the error object; with `-q` the error object is the only line. An interrupted check run prints no error record, only the exit status (observed for all three signals); R7.8 covers ordinary command errors, and R9.6 governs signals | sandbox runs |
| R8.1 confirm destructive actions | MUST | Conformant. A clean of a cloud object is print-only: at a TTY it prints the plan and exits 0 without a prompt (observed under a pseudo-terminal), because nothing is deleted. Recording a clean (`mark-cleaned`) and running a check command delete nothing | sandbox run under a pseudo-terminal; `tests/cli_cloud.rs::object_clean_prints_the_delete_command_and_runs_nothing` |
| R8.2 non-interactive use | MUST | Conformant under the rule's failure clause (owner decision, 2026-11-15). Every P06 command runs without a TTY except one action: setting or changing a check command or its timeout needs a human at a terminal (FR-CLOUD-7a, D-14), and it has no non-interactive path. Without a TTY it fails with `BROT402`, exit 4, and a clear message; `--as-human` without a terminal is also `BROT402`, exit 4 (observed). The rule's failure clause ("fails with a clear message", exit 4 when authorization input is missing) is the reading that applies: the restriction is a security requirement, since brot runs the stored program | sandbox runs; `tests/cli_cloud.rs::a_caller_without_a_terminal_cannot_set_a_check_command` |
| R8.6 dry-run output | SHOULD | Conformant. `object clean --dry-run` of a cloud object prints `run: <command>`, `set by: <trust> at <time>` and `then: brot object mark-cleaned <id>`. It runs no check command and lists each `cloud-gone` blocker it did not evaluate (observed: `blocker blk_1 (cloud-gone …, satisfied): not evaluated: object clean runs no check command; …`). `-o json` carries the exact `argv` and `command_source` (observed under `--dry-run`) | sandbox runs; `tests/cli_cloud.rs::object_clean_runs_no_check_command_and_says_not_evaluated` |
| R9.6 signals | MUST | Conformant under v1.4.15. A signal during a check run kills the check's process group, writes one `check-run` row, changes no status, and exits 130 (SIGINT) or 143 (SIGTERM). brot stops on SIGHUP the same way and exits 129, which v1.4.15 requires of a tool that stops on SIGHUP; the SHOULD to document that it no longer survives `nohup`-style detachment is met by design §14 ("SIGHUP and `nohup`") and the platform note below. Observed with `kill -INT`, `-TERM` and `-HUP` during a 30 s check: no check process was left, and the object stayed `active` with one `check-run` row per run | sandbox runs; `tests/cli_cloud_signals.rs::a_signal_during_a_check_run_records_it_once_and_changes_nothing`, `::the_refresh_child_stops_on_sighup_and_writes_nothing`; design §14 |
| R3.3, R3.4 flag forms | MUST / SHOULD | Conformant. Every new flag is long-form kebab-case with no short letter. A command's argument vector is a JSON array in a flag value; it is one field of the object, not the command's primary input document, so R3.9 (`--file`) does not apply | `--help` output |

### Platform notes for users

- A `nohup` prefix does not keep brot running through a hang-up: brot installs its own SIGHUP handler, stops in order, and exits 129. Run it under `setsid` or a terminal multiplexer instead (design §14).
- A check command should not be a raw provider call: most provider tools exit 1 for an expired login, and exit 1 means "gone". Wrap the tool in a script that exits 1 only when the resource is confirmed absent; the `--check-command` help says so.

### Not verified by running the binary in this pass

- A SIGHUP from a real terminal hang-up; this pass sent `kill -HUP`.
- The session-start refresh running no check command, and hook isolation. `tests/cli_cloud.rs::the_session_start_refresh_runs_no_check_command` and `tests/hook_no_commands.rs` cover them.
- `doctor --fix` across the whole machine, with its count of check commands in the network warning. This pass ran `doctor --fix --object <id>`.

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
| 2026-11-15 | 1.4.14 | check (P06, v0.6.0) | The P06 flags (`object register` and `object update` with `--delete-command`, `--check-command` and `--check-timeout`, and the five cloud locator flags) and the commands P06 changes (`object clean`, `object mark-cleaned`, `blocker evaluate`, `doctor --fix`, `db import`) checked against R3.3, R3.4, R6.1, R7.1, R7.8, R8.1, R8.2, R8.6 and R9.6, by running the binary in a sandbox. The Networked, Async and Secrets applicability rows were rewritten for check commands. **One MUST is open: R6.1, exit 129 for SIGHUP (`BROT903`).** R8.2 is an open question for the owner: setting a check command has no non-interactive path. No new waiver. |
| 2026-11-15 | 1.4.15 | check (re-pin, P09, v0.7.0) | Re-pinned from v1.4.14 to v1.4.15 (`smorinlabs/cli-standards` PR #7, tag `v1.4.15`), whose only changes to `cli-design-standard.md` are the R6.1 and R9.6 text and the two exit-code summaries (checked with `git diff v1.4.14 v1.4.15 -- cli-design-standard.md`). Every row re-read against it: R6.1 and R9.6 are now met (exit 129 on SIGHUP is listed for a tool that stops on SIGHUP; design §14 documents the `nohup` consequence); R8.2 is accepted as conformant under its failure clause (owner decision). The P09 changes keep the other rows: error and warning lines on stderr now replace control characters (R7.1 unchanged: still stderr), check commands run in `/`. No MUST is open and no new waiver. |
| 2026-12-17 | 1.4.15 | check (P26, v0.10.0) | The P26 wording changes checked against R6.1, R7.1 and R7.8 by running the v0.10.0 binary in a sandbox: usage errors, the combined stage-3 refusal, the vanished file or directory refusals, the registration `warning:` line, and `brot doctor` on a machine with no database. Codes and exit codes are unchanged (R6.1 row updated with the new text). The error envelope stays one line on stderr (R7.8), and `brot hook` still writes nothing to stderr. No MUST is open and no new waiver. |
| 2026-12-17 | 1.4.15 | check (P27) | Open-PR refusal gate (`BROT504:pr-open`, `soft-risk`, overridable) verified via unit, contract, and binary E2E tests (`tests/clean_soft_delete_modes.rs`, `tests/p05_e2e.rs`, `tests/p05_network.rs`): open PR without override exits 5 (`BROT504`) with JSON error envelope on stderr (R6.1, R7.8) and dry-run plan showing `risk_class: soft-risk` and `preserved_branch` (R8.6); merged/closed PR cleans as `low` risk (`MarkOnly`, exit 0); invalid `--mode` on `pr` exits 2 (`BROT201`) before any `gh` call. No MUST is open and no new waiver. |
