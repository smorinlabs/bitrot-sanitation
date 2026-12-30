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
| Observe a registered worktree | `--object-unused obj_12 --unused-for 10s` | Include the private Git directory and owners. Wait through a brief gap between commands. |
| Require an explicit end and a process exit | `--session-ended ses_2 --pid 12345` | The build might outlive the agent, or the session might continue after the build. |
| Wait for a dedicated agent process | `--pid 12345` | You know which process must exit. A long-lived shared server is a poor substitute for one conversation. |
| Wait for two particular processes | `--pid 12345 --pid 67890 --all` | Both original processes must exit. Use `--any` only when either exit is sufficient. |
| Wait for a particular Brot session | `--session-ended ses_2` | The integration reports session ends. One process can host several sessions. |
| Observe an exit and then wait for a directory | `--pid 12345 --path-unused ./build-output` | A shell or editor may still be using the tree after the process exits. A session trigger can also take this condition. |
| Observe a [recorded decision](#watch-a-recorded-decision) | `--blocker-cleared blk_1`, `--handoff-completed obj_1 --worker ses_2` or `--pr-merged obj_3 --head "$head"` | A waiting caller needs evidence of one specific change. Choose one of these standalone triggers. |
| Archive an approved registered worktree | `--action clean --object obj_12` | Native cleanup always checks that tree, its owners and cleanup eligibility. A PID or session trigger is optional. |

A PID group and a session can be required together. `--any` and `--all`
apply only to PIDs. The directory check follows the trigger. With no PID
or session, the first qualifying directory observation is the event.
A bare PID or session watch records the event without inspecting a tree.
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

Use the registered object for this case. A plain path does not identify
the owners or the separate directory Git will also remove. The
[adversarial review](reviews/2026-12-28-p47-watch.md) shows how a shell
in that second directory exposed the problem.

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
brot watch inspect --object obj_12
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
| The owner ended with a shell still inside the checkout | `waiting` · `directory in use by PID 50608 (cwd)` |
| The shell changed directories and stayed alive | `completed` · `ses_1 ended, worktree archived and local branch backed up and removed` |

The object records showed `quarantined` for the worktree and `cleaned` for
the branch. While waiting, `view` shows the latest saved reason.
History records changes in observed users and reasons. Identical samples
are coalesced. In this test the recorded session end was followed by the
shell's working directory (`cwd`), the claim and one receipt per object.
If the result is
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

## Example 3. Let an independent agent wait for a worktree

Use this when an agent can pause a command and decide what to do after
another session finishes. It needs access to the same local Brot database.
The observing agent must be outside the worktree and able to make progress
independently. An owner waiting for its own session to end will block itself.
That owner should detach a watch and report its ID before finishing.

Inspect first. Replace `obj_12` with the registered linked worktree.
This command samples usage without registering a watch or evaluating cleanup.

```sh
brot watch inspect --object obj_12 -o json
```

Create a record-only watch. The example requires ten seconds of repeated
clear samples and lets the background runner operate for up to two hours.
Choose a new request key for each new intent. Keep it for retries.

```sh
brot watch create --object-unused obj_12 --unused-for 10s \
  --idempotency-key build42-tree12 --expires-in 2h --detach -o json
```

The response contains `watch.id`. Substitute it for `watch_1` below.
The waiting command returns control to the caller on a result or after five
minutes. The caller can also start waiting after the watch has finished.

```sh
brot watch wait watch_1 --timeout 5m -o json
```

| Wait exit | Meaning | Next action |
|---|---|---|
| 0 | The watch completed. In this example Brot saw clear samples. | Check the result. If cleanup is wanted, preview a fresh native plan and obtain approval. |
| 124 | Only the caller's timer elapsed. | Inspect progress with `brot watch explain watch_1` and wait again if appropriate. |
| 5 | Held, cancelled, expired, trigger timed out or delivery uncertain. | Read the watch history. Resolve the stated issue before considering another request. |
| 1 | Failed or partial delivery. | Check both targets and any archive before taking action. |

JSON contains `wait.outcome` (`finished` or `timed-out`), `wait.timeout`
and the saved `watch`. Read `watch.state` separately. A caller timeout
does not alter history, cancel the runner or expire the approval. The
default caller limit is five minutes. Valid limits are one second to
24 hours. A watch saved with `--no-start` needs an explicit runner.
`wait` never starts one, runs cleanup or launches an agent. A terminated
agent cannot be woken by this command.

In a disposable repository, a one-second wait returned
`{"outcome":"timed-out","timeout":"1s"}` in the `wait` field while a
shell still occupied the checkout. The shell moved outside and stayed
alive. A second wait saw `completed` after two seconds of clear samples.
Both the checkout and branch were still present. Only a separate approved
native watch archived the checkout and backed up and removed the branch.

For a fresh preview after the owner has ended, omit the already observed
session. Use the normal authorization steps in Example 2 with this exact
set of options. A later user will still block delivery.

```sh
brot watch create --action clean --object obj_12 --object obj_13 \
  --unused-for 10s --expires-in 2h --dry-run -o json
```

## How Brot detects use

### Which process or session is this?

At registration, `--pid` binds the numeric process ID to the start time
reported by `ps` with a fixed locale and time zone. A matching start means
wait. An absent process or a different start means the original exited.
An unreadable identity prevents registration or holds an existing watch.
Exit code and build success remain unknown. Start times have second-level
precision, so a rapid reuse can delay observation.

Linux can still list a child after it exits, until its parent collects
the result. This is called a zombie process. When the PID and start
time still match, Brot can confirm exit with a fresh Linux process
descriptor (`pidfd`). It refuses to register a PID already known to have
exited. A process notification still requires fresh evaluation.

At session start, supported hooks can identify the agent executable from
the parent process or one level above a shell and store a PID and start
time. This information may be absent or shared. Neither `--path-unused`
nor `--session-ended` automatically subscribes to that PID. The latter
observes the session's stored end state. A finished response, a quiet
transcript and `presumed-dead` do not count as explicit ends.

Look for `harness_process` in `brot session view ses_2 -o json` or the
session condition in the watch preview. This is recorded hook evidence.
`shared: true` means another session without an explicit end has the same
PID and start time. False means no such session was found. It cannot prove
exclusive use. Omitted evidence means Brot has no recorded identity pair.
Wait for an explicit session end when a server hosts multiple conversations.

An end and resume between samples can be missed. Once observed, the end
stays in history. Directory and worktree conditions recheck the named
session, including verified continuations. A resume while waiting blocks
cleanup, even for a named session outside the worktree. Native guards
check again before the effects. An end event alone is never a lease.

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
| Brot sessions | Sessions without an explicit end. Brot compares the recorded path, physical paths captured on start or resume and resolved ancestor identities. Worktree watches also check object owners and verified continuations. | A starting directory is historical. A plain path watch has no object ownership graph. |
| macOS | `lsof +D` searches the tree recursively for visible working directories and open resources. Brot includes its own runner PID to check that the tool reports a known process. | Seeing the runner cannot prove every other process is visible. Warnings, timeouts or a missing control cannot establish absence. |
| Linux | For visible same-user processes, Brot checks `/proc/<pid>/cwd`, `exe` and `fd` links for paths inside the tree. | Other users, process namespaces and memory mappings without open descriptors can escape this scan. |

During Linux process exit, the kernel can deny access to the file
descriptor table just before signaling exit. On a scan error, Brot waits
up to 25 milliseconds for that process's exit signal. It skips the process
only if the kernel confirms exit or the process directory has disappeared.
Otherwise, inspection reports `unknown` and the watch holds. Without
`pidfd` support, a PID watch can keep waiting until the parent collects
the child. An unreadable directory inventory still causes a hold.

A worktree watch checks both the checkout and its private administrative
directory (shown by `git rev-parse --absolute-git-dir` in that checkout).
Git can remove both when archiving the tree. Using the shared repository
alone does not block every worktree. A path watch checks only the chosen
directory. A shell can release it with a directory change without any file
modification. File change notifications cannot detect every such release.

For a live sample use `brot watch inspect --path ./build-output` or
`brot watch inspect --object obj_12`. For a saved watch use
`brot watch explain watch_1`. It reports saved state separately from live
evidence, including whether the deadline passed. JSON `usage.status`
is `busy`, `clear` or `unknown` when there is a directory to inspect.
Read `observed_at`, `usage.users` (up to 32 examples) and `usage.omitted`.
Some processes can disappear before a start time is available.
Run inspection from outside the tree. If Brot's own working directory
is inside, a single entry for the observer can establish use immediately.
Success of the query alone does not mean the tree is free. Invalid
targets or identity changes can return an error instead of a report.

A busy tree normally keeps the watch waiting. Unknown safety holds it.
If use returns after the delivery claim, inspect the held or partial result.
An editor can remember a project after closing its files. Another process
can enter after the final scan. Always retain the native checks for cleanup.

By default one clear sample qualifies. `--unused-for 10s` starts the interval
on the first clear sample after any required event. Use a positive interval
shorter than expiry. Observed use, a restart, a backwards clock, or a gap
over three seconds between samples resets the interval. A slow scan may
prevent it from completing. A new `--once` process cannot inherit credit.
Brot measures elapsed time in one continuous runner. Activity entirely
between samples can still go unseen.

## Registration and runner options

Repeat `--pid` for up to 64 distinct live processes. The default `--all`
waits for every original process. With `--any` the first observed exit
suffices. An error checking a PID can still hold the group.

The default `--action record` stores a result. Choose `--action clean`
for one worktree and its optional local branch, or `--exec` for a
human-approved program. The watch saves the creator, session, reviewed
action, eligible exception, preliminary checks, timeout behavior and expiry.
`--name` is a label. Repeating a creation request with the same name
creates another watch. To make retries safe, supply `--idempotency-key KEY`
from the first request, including the preview. Use 1–128 ASCII letters,
digits, dots, underscores or hyphens. Under the same caller source and
session an identical registration returns the original watch, even after
delivery or cancellation. It reports `replayed: true` and starts no worker.
A different intent using the same key is refused. After a lost response
check whether a runner is needed. Without a key inspect `watch list --all`
and history before registering again.

These examples record a process exit in the foreground and save a session
watch without starting it.

```sh
brot watch create --pid 12345 --expires-in 10m
```

```sh
brot watch create --session-ended ses_2 --no-start
```

While waiting for processes, Brot asks macOS for a `kqueue` exit event
or Linux for a pollable process descriptor (`pidfd`). It checks process
identity around registration and again on wake. It waits in slices of up to
one second to check cancellation. After 15 seconds of native waiting it
resamples identity even without a notification. An unsupported or failed
subscription falls back to polling. Session, directory and fallback polls
sleep about one second between evaluations. Large scans can take longer.
A kernel event prompts a new evaluation. It supplies no cleanup authority.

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
The separate [caller timer](#example-3-let-an-independent-agent-wait-for-a-worktree)
applies only to `watch wait`.

For example, to allow evaluation after ten minutes even if the original
process still exists, include the following options in **both** preview
and authorization.

```text
--trigger-timeout 10m --on-timeout evaluate --expires-in 2h
```

**Leave `--on-timeout` at its default when the event is required.**
With `evaluate`, a process still running elsewhere can outlive cleanup.
Combining a session with PIDs rules out this substitution. A named
session or an owner still active can block cleanup from anywhere. A
visible shell in either directory also blocks cleanup. At expiry the
receipt retains the last observation. A timeout never forces a branch
deletion or starts a callback.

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

To resume, choose one command. `--once` can execute an action. If another
runner is evaluating this ID, a single poll returns the saved state
without starting a competing scan. Use `wait` to block for a result.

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

In Linux CI, the integration and diagnostic jobs use
`scripts/linux_test_namespace.sh` for a private process list. This keeps
unrelated runner processes out of the test fixtures. Namespace setup drops
privileges before running tests. Never hide processes to unblock a real
cleanup. Run Brot where it can see the people and programs using the tree.

The macOS probe uses `lsof` with a positive control. Linux checks visible
same-user processes through `/proc`, including working directories,
executables and open descriptors. Incomplete probes fail closed. Visibility
depends on OS permissions, namespaces and the tool's reporting. A snapshot
cannot exclude a process entering immediately after the last check.
PID start times have the precision supplied by `ps`. A same-second reuse
may delay delivery. Use a trusted local database and a stable environment.
Checksums detect changed records. They do not authenticate another writer
with the same account's access.

## Watch a recorded decision

These are three additional **triggers** for `brot watch create`. A trigger
selects the evidence a runner looks for. The only permitted action here,
`--action record`, saves that evidence and finishes the watch. It is the
default. Each example registers a separate watch before the change.
Choose an existing, validated, live object. Use the real IDs from your
registry and start the runner outside the worktree.

| New trigger | Existing command that supplies evidence | What wakes the waiting caller |
|---|---|---|
| `--blocker-cleared blk_1` | `brot blocker resolve` or a successful blocker evaluation | A specific open blocker cleared and still agrees with the decision |
| `--handoff-completed obj_1 --worker ses_2` | `brot handoff complete` by the assigned worker | A new report for the same assignment, even while the worker remains active |
| `--pr-merged obj_3 --head "$head"` | `brot reconcile` with authorized network access | The registered pull request merged at the reviewed source commit |

Do not combine these triggers with one another, a process, a session end,
a directory condition, a callback or cleanup. A waiting agent can inspect
the result and decide whether to propose a separate cleanup. No watch
starts another agent. The runner reads local records. It never evaluates
a check, runs a worker command or makes a network request.

### Wait for one cleanup blocker to clear

Suppose quality assurance (QA) needs to approve worktree `obj_1`.
The owner records that requirement and receives blocker ID `blk_1`.

```sh
brot blocker add obj_1 --text "Wait for QA sign-off" -o name
```

Register the observer while the blocker is open.

```sh
brot watch create --blocker-cleared blk_1 --action record --detach
```

After QA signs off, an authorized caller records the decision.

```sh
brot blocker resolve blk_1 --note "QA approved"
```

The result identifies the blocker and says `resolved`. For a checked
blocker, an independently authorized `brot blocker evaluate --object obj_1`
can record `satisfied`. That command can run checks or contact a forge.
Use it only when those checks are appropriate. Brot requires a recorded
transition and a current positive result. An intervening unknown check
can leave the row marked satisfied and still cause a hold. Another
blocker can still prevent cleanup.

### Wait for an assigned worker to finish

The owner asks session `ses_2` to finish the fix in `obj_1`. The first
command assigns the work. The second observes that particular assignment.

```sh
brot handoff assign obj_1 --to ses_2 --reason "Finish the fix"
brot watch create --handoff-completed obj_1 --worker ses_2 --detach
```

When the work is done, the worker runs this command in its own session.

```sh
brot handoff complete obj_1 --reason "Finished the fix"
```

The result names the worker, assignment and completion receipt. It can
arrive while the worker or a parent shell is still in the tree. A report
by another worker does not qualify. Revocation or reassignment before
delivery holds the watch, even if the same worker is assigned again.
Register a new watch for the new assignment. Repeating the same report
on that assignment returns the same receipt.

### Wait for the reviewed pull request to merge

Here `obj_3` is the registered pull request (PR). Set the shell variable
`head` to the full 40- or 64-digit hexadecimal source commit ID you
reviewed. A branch name, short hash or merge commit cannot identify that
review. Register before the merge.

```sh
brot watch create --pr-merged obj_3 --head "$head" --detach
```

When authorized to refresh the registered objects in scope, use the
existing reconciliation command. It can also update **other** objects in
scope. Check `brot reconcile --help` first. The explicit `--network` option
enables forge and remote-branch checks for this run even when the
configuration normally disables them.

```sh
brot reconcile --network
```

Use `--open-only` to limit the run to outstanding objects, or
`--verify-only` for unverified closes such as a hook observation. A dry
run saves no evidence. Normal scope, network limits and probe failures
can leave a watch waiting. Without a later authorized reconciliation the
watch can time out or expire. It never refreshes GitHub on its own.

Reconciliation uses one `gh pr view` response for the PR URL, state,
source commit and merge time. An open PR with the reviewed head keeps
waiting. A changed head, wrong URL, closure without merging or a close
without proof requires review. Even a temporary observed change of head
counts. A matching verified merge requires a new receipt and a merge
timestamp between registration and observation, compared at whole-second
precision. That precision cannot order changes within one second.
The existing `pr-merged-or-closed` blocker accepts either outcome, so
its clearance alone cannot confirm a merge.

### Read the result and decide what to do next

Use the ID printed at registration in place of `watch_1`. An independent
caller can wait up to five minutes for the saved result.

```sh
brot watch wait watch_1 --timeout 5m -o json
```

Exit 124 ends only this wait. The runner retains its own deadline.
A completed watch has `watch.result.event` and `watch.result.receipt`.
The receipt is the original action ID, for example `act_5`. Inspect
`brot watch history watch_1` for the sequence and any hold or timeout.
`brot watch explain watch_1` compares saved and current facts without
advancing the watch.

Brot records the last object action at registration. A missing starting
record, import, replacement registration, changed identity or incompatible
lifetime requires review. A new check, report or verification must appear
after that starting record. The runner checks the evidence again and
records completion in one database transaction. Cancellation and expiry
can still win before that transaction. Another run cannot deliver twice.

**A receipt records one fact.** If a worktree must become free,
[wait for worktree users](#example-3-let-an-independent-agent-wait-for-a-worktree)
and then [preview the exact cleanup](#preview-the-exact-cleanup). An agent
can finish a handoff, leave its shell in a subdirectory and keep the
worktree busy after the PR merges. The cleanup must wait for that shell.
