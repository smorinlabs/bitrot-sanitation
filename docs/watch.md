# One-shot watches

Use `brot watch` to record an event, run a reviewed callback or defer an
approved local cleanup. The default is to record one event and exit.
Only `watch create` and `watch run` start runners. No installation, scheduler,
hook or resident service is involved.

## Choose what to wait for

**An exit starts evaluation. It grants no cleanup authority.** Choose the
fact that matters for this task. These examples use illustrative process
IDs, a Brot session ID and paths. Each row shows options for
`brot watch create`.

| Intent | Options | Reason to choose them |
|---|---|---|
| Record when a directory appears free | `--path-unused ./build-output` | The users are unknown or can change. The first clear observation counts, even at startup. |
| Wait for a dedicated agent process | `--pid 12345` | You know which process must exit. A long-lived shared server is a poor substitute for one conversation. |
| Wait for two particular processes | `--pid 12345 --pid 67890 --all` | Both original processes must exit. Use `--any` only when either exit is sufficient. |
| Wait for a particular Brot session | `--session-ended ses_2` | The integration reports session ends. One process can host several sessions. |
| Observe an exit and then wait for a directory | `--pid 12345 --path-unused ./build-output` | A shell or editor may still be using the tree after the process exits. A session trigger can also take this condition. |
| Archive an approved registered worktree | `--action clean --object obj_12` | Native cleanup always checks that tree, its owners and cleanup eligibility. A PID or session trigger is optional. |

Choose either a PID group or one session as the trigger. Both accept a
path condition. A path by itself acts as the trigger. A bare PID or
session watch records the event without inspecting any directory.
The global `--session` option identifies the **caller**. Use
`--session-ended` to identify the **session to observe**.

## Example 1. Tell me when a directory is no longer in use

Run from outside the directory. Replace `./build-output` with an existing
directory. This example saves a record-only watch with a descriptive name.

```sh
brot watch create --path-unused ./build-output --name build-idle \
  --expires-in 2h --detach
```

Use the returned ID in place of `watch_1`. The first command shows the
latest saved reason, the second shows recorded transitions.

```sh
brot watch view watch_1
brot watch history watch_1
```

A shell in `build-output/logs` can keep the watch waiting. If that shell
changes directory and no other user remains visible, the watch can complete
while the shell stays alive. Completion records one observation. It neither
deletes files nor reserves the directory. Recheck before any later action.

## Example 2. Clean up after an agent finishes in a merged worktree

Suppose `ses_2` owns an attached worktree `obj_12` and its local branch
`obj_13`. The change has merged. The agent is finishing its report and
its parent shell still has a working directory inside `src`. Removing the
worktree now could break the next command.

**Known limits under review.** The current session path comparison can
miss a session that entered through a symlink. The process scan does not
cover the private Git administrative directory. If either could be in use,
keep the watch record-only and defer removal. See the
[adversarial review](reviews/2026-12-28-p47-watch.md) for reproductions.

### Identify the session and objects

Start outside the target as the authorized owner or a human permitted by
Brot. Check the session, checkout, branch, merge evidence and any blockers.
Replace the example IDs with those you reviewed. A session with no reliable
end signal may keep this watch waiting until expiry.

```sh
brot session list
brot session view ses_2 -o json
brot status --details
brot object view obj_12 -o json
brot object view obj_13 -o json
```

### Preview the exact cleanup

Preview without saving a watch or starting a runner. The target worktree
is automatically the directory that must be unused. Omit the branch from
**both** commands to keep it. Never substitute an external delete command
for a refused native plan.

```sh
brot watch create --session-ended ses_2 \
  --action clean --object obj_12 --object obj_13 \
  --expires-in 2h --dry-run -o json
```

Review `watch.action.pair` for the directory, branch reference, exact
commit, owners, effects and objections. Check `watch.trigger` and
`watch.policy`. Expected use can produce a wait reason. An objection or
changed target needs review before approval.

### Authorize and detach

After approval, set the shell variable `fingerprint` to the reviewed
`watch.plan_fingerprint`. Preserve the trigger, targets, deadlines and any
exceptions. Detach so the creating session can finish. A foreground command
waiting for its own session to end could otherwise wait until expiry.

```sh
brot watch create --session-ended ses_2 \
  --action clean --object obj_12 --object obj_13 \
  --expires-in 2h --expect-plan "$fingerprint" --yes --detach
```

### Verify what happened

Save the returned watch ID. A detached launch acknowledges registration.
Use that ID in place of `watch_1`. These commands inspect saved state and
the recovery records without delivering the watch.

```sh
brot watch view watch_1 -o json
brot watch history watch_1 -o json
brot object view obj_12 -o json
brot object view obj_13 -o json
brot quarantine list
```

In a disposable repository, these were the successive observations. The
IDs below belong to that test.

| What happened | Saved state and reason from `watch view` |
|---|---|
| The owning session was finishing its work | `waiting` · `awaiting explicit end of ses_1` |
| The owner ended with a shell still inside the checkout | `waiting` · `directory in use by PID 31001` |
| The shell changed directories and stayed alive | `completed` · `ses_1 ended, worktree archived and local branch backed up and removed` |

The object records showed `quarantined` for the worktree and `cleaned` for
the branch. While waiting, `view` shows the latest saved reason.
History can omit changes between two waiting reasons. If the result is
`partial`, inspect the archive and actual branch before considering any
further cleanup. An expired watch does not need a forced cleanup. Find the
remaining user or changed fact and review a new plan if appropriate.

### Variations

* **Known dedicated agent.** Substitute `--pid 12345` for
  `--session-ended ses_2` in both commands. Verify the PID and recorded
  start time. Do not guess from a process name, the current shell, or its
  parent. The worktree check will still catch a visible shell inside it.
* **Two required exits.** Use `--pid 12345 --pid 67890 --all` only if
  both processes must terminate. Waiting for a terminal to exit can add
  hours after it has already released the directory.
* **Unknown or changing users.** Omit the event options in both commands.
  The native watch can act on its first safe evaluation. An explicit
  `--path-unused` must match the authorized worktree.
* **The process or session already ended.** Get a fresh preview for the
  remaining conditions. A replacement process or newly assigned branch
  needs its own review.

## How Brot detects use

### Which process or session is this?

At registration, `--pid` binds the numeric process ID to the start time
reported by `ps` with a fixed locale and time zone. A matching start means
wait. An absent process or a different start means the original exited.
An unreadable identity prevents registration or holds an existing watch.
Exit code and build success remain unknown. Start times have second-level
precision, so a rapid reuse can delay observation.

At session start, supported hooks can identify the agent executable from
the parent process or one level above a shell and store a PID and start
time. This information may be absent or shared. Neither `--path-unused`
nor `--session-ended` automatically subscribes to that PID. The latter
observes the session's stored end state. A finished response, a quiet
transcript and `presumed-dead` do not count as explicit ends.

A session can resume with the same ID. An end and resume between polls
can be missed. Once an end is observed it remains recorded even if the
session resumes. A resumed owner still blocks native cleanup. An unrelated
session named only as a trigger might no longer be ended at delivery.
Do not use the trigger alone to require continued inactivity.

### Which directory is this?

Brot resolves relative paths from the caller's working directory and
binds the existing directory's canonical path, device and inode. The
last two identify the directory on its filesystem. If that directory
disappears or is replaced, the watch holds. Changing the original alias
does not redirect the watch. A sibling called `build-old` is outside
`build`, while `build/logs` is inside it.

### Who still uses it?

| Evidence | What the runner checks | Important limit |
|---|---|---|
| Brot sessions | Sessions without an explicit end whose recorded starting directory is at or below the canonical path. Native cleanup also checks owners of the requested objects and verified continuations. | A starting directory is historical. A plain path watch has no object ownership graph. |
| macOS | `lsof +D` searches the tree recursively for visible working directories and open resources. Brot includes its own runner PID to check that the tool reports a known process. | Seeing the runner cannot prove every other process is visible. Warnings, timeouts or a missing control cannot establish absence. |
| Linux | For visible same-user processes, Brot checks `/proc/<pid>/cwd`, `exe` and `fd` links for paths inside the tree. | Other users, process namespaces and memory mappings without open descriptors can escape this scan. |

A busy tree normally keeps the watch waiting. Unknown safety holds it.
If use returns after the delivery claim, inspect the held or partial result.
An editor can remember a project after closing its files. Another process
can enter after the final scan. There is no minimum quiet interval. Always
retain the native checks for cleanup.

## Registration and runner options

Repeat `--pid` for up to 64 distinct live processes. The default `--all`
waits for every original process. With `--any` the first observed exit
suffices. An error checking a PID can still hold the group.

The default `--action record` stores a result. Choose `--action clean`
for one worktree and its optional local branch, or `--exec` for a
human-approved program. The watch saves the creator, session, reviewed
action, eligible exception, preliminary checks, timeout behavior and expiry.
`--name` is a label. Repeating a creation request with the same name
creates another watch. If a response is lost, inspect `watch list --all`
and history before registering anything again.

These examples record a process exit in the foreground and save a session
watch without starting it.

```sh
brot watch create --pid 12345 --expires-in 10m
```

```sh
brot watch create --session-ended ses_2 --no-start
```

The runner sleeps about one second between evaluations. A large directory
or a slow Git check can make the interval longer.
`--detach` starts an independent process with closed terminal streams.
`--no-start` saves only. After interruption, logout or reboot, resume a
pending watch explicitly. No process starts automatically on boot.
Use `--detach` when the creating session must end before cleanup can proceed.
A watch without a runner cannot observe or log a deadline until its next
run. Read-only commands always show the saved state and absolute deadline.

## Trigger timeout, expiry and callback runtime

| Option | Effect | Receipt |
| --- | --- | --- |
| `--trigger-timeout 10m` | If no event has been observed by the first poll at or after this time, the default `--on-timeout record` stops the watch. | `timed-out` with no action |
| `--trigger-timeout 10m --on-timeout evaluate` | Only for approved native cleanup. Treat the earlier deadline as the event, then wait for safe conditions. | The timeout event, any wait and the actual cleanup outcomes or refusal |
| `--expires-in 2h` | Brot checks expiry before delivery and at native cleanup gates. Default 1 hour, maximum 24 hours. A check or operation already underway may finish later. | `expired` before delivery, or the actual outcome of work already started |
| `--timeout 30s` | Callback runtime only. Default 30 seconds, maximum 10 minutes. | `failed` with callback exit `timeout` and captured output, or a specific termination error |

Use positive whole seconds or durations such as `30s`, `10m` or `2h`.
A trigger timeout must precede expiry. Expiry wins if both have elapsed.
Once the event is observed, waiting for conditions continues until expiry.
For example, to allow evaluation after ten minutes even if the original
process still exists, include the following options in **both** preview
and authorization.

```text
--trigger-timeout 10m --on-timeout evaluate --expires-in 2h
```

**Leave `--on-timeout` at its default when the event is required.**
With `evaluate`, a process still running elsewhere can outlive cleanup.
A live owner session or shell in the tree still delays the archive. At
expiry the receipt retains the last observation. A timeout never forces a
branch deletion or starts a callback.

## What can be approved in advance

By default, creation returns an immediate error for an objection that
needs resolution. Expected use is a reason to wait. A second preliminary
check runs when conditions allow delivery, before claiming the action.

| `--check-at` | At creation | Before claiming | Equivalent shorthand |
| --- | --- | --- | --- |
| `both` (default) | Yes | Yes | Omit the option |
| `create` | Yes | No | `--no-check-on-trigger` |
| `trigger` | No | Yes | `--no-check-on-create` |
| `never` | No | No | Both shorthand flags |

These switches control **preliminary feedback**. Binding the owner,
targets, review evidence and plan at registration is mandatory. A skipped
registration check can defer an eligible objection. A skipped trigger
check moves the decision into the mandatory native pipeline. In that
case the watch may already have claimed delivery when a refusal occurs.

The only eligible objection in this release is `BROT506:escaping-symlink`.
It identifies a link pointing outside the tree. Review all link paths
and exact target bytes in `watch.action.pair.links`, including links beyond
the normal diagnostic example limit. `rel` encodes a path relative to the
root. `u:` introduces UTF-8 and `b:` introduces hexadecimal bytes.
`link_target_hex` contains the target bytes in hexadecimal. Use
`--dry-run --no-check-on-create` to inspect the objection without clearing
it. To propose an exception, preview again with the exception itself.

```sh
brot watch create --action clean --object obj_12 --dry-run \
  --force --override BROT506:escaping-symlink \
  --reason 'Reviewed the tracked link to the shared tools directory'
```

For approval keep the same exception and reason, replacing `--dry-run`
with `--yes --expect-plan "$fingerprint"` from that new preview. A person
uses `--force` at a terminal. An authorized owner agent uses `--force-agent`
with a reason under the same native policy. An unused exception is rejected.
A changed target, new refusal or different link requires fresh review.
The exception covers removal of the link itself. Brot never follows it to
delete the external target.

### Mandatory checks

* Brot binds each validated object, lifetime, revision and ownership set.
  The reviewed directory, Git administrative directories, branch name,
  exact merged commit, content hashes and policy must still match.
* The caller must be outside the tree. `K305` is Brot's current-directory
  protection. The runner also checks the directory and its descendants
  for other processes. Active owners, verified successors and sessions
  started inside the tree must explicitly end.
* The native planner checks blockers, pins, validation, protected paths,
  other checkouts, dirty and untracked content, ignored files, nested
  repositories and merge evidence. Ignored files, including allowlisted
  files, prevent this deferred archive. Unknown safety or drift holds it.
* The worktree must be an attached, linked worktree. Brot projects the
  branch preview only when the sole checkout is the exact target.
  It archives the worktree through the ordinary quarantine pipeline first.
  After recording success, it verifies the archive state and checks the
  real branch again. Only then can it create the backup ref and remove the
  local branch. No remote branch is deleted.

The existing ownership and cleanup policy still applies. A worker relying
on delegated handoff authority must use the existing targeted cleanup flow.
Watches cannot expand disposal authority, bypass an active hold, select
future objects by pattern or disable native checks.

## Authorize a callback

A human at a terminal outside an agent session can authorize a program.
An agent, hook, noninteractive caller or project file cannot register a
future callback. `--as-human` does not clear ambient agent identity.

```sh
brot watch create --pid 12345 --exec /usr/bin/printf \
  --timeout 15s --yes --detach -- '%s\n' 'Process ended'
```

Brot resolves a relative program against the registration directory,
binds its content digest, and saves literal arguments after `--`. It
uses no implicit shell. The working directory defaults to `/`. Use
`--cwd DIR` to select an existing directory. The environment starts with
only `PATH=/usr/bin:/bin` and `LC_ALL=C`. Standard input is closed by
default. With `--event-stdin`, the program receives one JSON line with
`v`, `watch`, `event`, `trigger` and `path`. Event values never become
arguments or instructions. For example, this callback records that JSON
line in its captured standard output.

```sh
brot watch create --session-ended ses_2 --exec /bin/cat \
  --event-stdin --yes --no-start
```

The action log includes the argument vector, program, working directory,
duration, exit or termination reason, and up to 4096 bytes each of stdout
and stderr. The output is never interpreted. **Keep secrets out of
arguments and output.** Audit records can appear in database exports.
A callback runs with the user's operating-system permissions. Use a
trusted executable and dependencies. An interpreter's other input files
and libraries are outside the executable digest. Timeout termination
targets the process group. Descendants that leave it may survive.

## Inspect, recover or cancel

Use the ID returned by creation in place of `watch_1`. The default list
includes pending, running and held watches. `--all` includes finished
watches. `--pid` filters the registered trigger, so it cannot find a
shell discovered later during a directory scan. These commands show saved
evidence. They do not perform a fresh process scan.

```sh
brot watch list
brot watch list --all --object obj_12
brot watch list --state waiting --pid 12345
brot watch view watch_1
brot watch history watch_1 -o json
brot watch history --outcome expired --since 24h
```

`show` aliases `view`. A single JSON response has `v: 1` and `watch`.
Lists have `watches` and history has `history`. Use `-o jsonl` for one
record per line or `-o name` for watch IDs. `object view` shows associated
watches. `status` includes them on objects already in scope. Watch
receipts report progress without changing cleanup eligibility. Native
effects update ordinary object status and history.

To resume, choose one command. `--once` can execute an action.

```sh
brot watch run watch_1 --once
```

```sh
brot watch run watch_1 --detach
```

The creator or a human outside an agent session can cancel before the delivery claim.

```sh
brot watch cancel watch_1
```

| State | Meaning and recovery |
| --- | --- |
| `armed`, `waiting` | Saved or awaiting a condition. Check the reason and deadline. Resume or cancel. |
| `held` | Facts changed, evidence is missing or a guard refused. Inspect history. Only unclaimed native cleanup can be reapproved. |
| `running` | One runner committed a delivery claim. A second runner cannot repeat it. |
| `completed`, `failed` | Read the recorded result. No automatic retry. A failed callback may have had side effects. |
| `partial` | The archive succeeded but a later step stopped. Inspect both objects and quarantine. The branch requires separate review. |
| `uncertain` | A runner disappeared after claiming delivery. Inspect effects and logs before taking manual action. Never replay this watch. |
| `timed-out`, `expired`, `cancelled` | Delivery stopped. See history for the deadline or cancellation. |

For an unclaimed hold, inspect the fresh proposal. The original caller can
approve its new `watch.plan_fingerprint` as another revision with the same
targets, owner and deadline. Approval saves the revision without running it.

```sh
brot watch review watch_1 -o json
```

```sh
brot watch approve watch_1 --expect-plan "$fingerprint" --yes
```

`watch run` records a lost claim as `uncertain` when the recorded runner
has exited. A claim and the external effect cannot be made atomic. This is
at-most-once delivery. A crash may leave no effect, a partial effect or a
completed effect without a final receipt. Check `brot quarantine list`,
`brot object view` and the external program's records as applicable.

Inspection and successful execution return 0. A pending `--once` also
returns 0. Failed or partial delivery returns 1. Usage, missing records and
trust errors use Brot's normal exits 2, 3 and 4. Held, uncertain, expired
and timed-out execution returns 5 with the watch result on stdout.

## Limits and extension points

The macOS probe uses `lsof` with a positive control. Linux checks visible
same-user processes through `/proc`, including working directories,
executables and open descriptors. Incomplete probes fail closed. Visibility
depends on OS permissions, namespaces and the tool's reporting. A snapshot
cannot exclude a process entering immediately after the last check.
PID start times have the precision supplied by `ps`. A same-second reuse
may delay delivery. Use a trusted local database and a stable environment.
Checksums detect changed records. They do not authenticate another writer
with the same account's access.

Future event sources could report Git changes or blocker clearance.
Successful build completion requires a trusted exit-status source.
Notifications, automatic retries, recurring schedules and external event
integrations are outside this release. Any future trigger must preserve
explicit authorization, fresh native checks, recorded outcomes and the
separation of event data from executable instructions.
