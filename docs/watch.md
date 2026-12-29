# One-shot watches

Use `brot watch` to record an event, run a reviewed callback or defer an
approved local cleanup. The default is to record one event and exit.
Only `watch create` and `watch run` start runners. No installation, scheduler,
hook or resident service is involved.

## Defer a merged worktree and its local branch

Suppose the agent process is `12345` and its parent shell is `67890`. The
agent may exit while that shell still has a working directory inside the
worktree. Another editor or a later session can also start using it. **An
exit starts evaluation. It grants no cleanup authority.**

Start outside the worktree as the owner or a human authorized by Brot.
Use `brot status --details` and `brot object view` to identify the worktree
and local branch. These examples use `obj_12` and `obj_13` respectively.
Replace both object IDs and both process IDs with the ones you reviewed.
Use `--object obj_12` alone to leave the branch in place.

First preview both effects without creating a watch.

```sh
brot watch create --pid 12345 --pid 67890 --all \
  --action clean --object obj_12 --object obj_13 \
  --expires-in 2h --dry-run -o json
```

Review `watch.action.pair` for the directory, branch ref, exact tip, owners,
effects and objections. Check the process start identities and the policy.
Set `fingerprint` to the reviewed `watch.plan_fingerprint`. Preserve all
trigger, target, deadline and override options when approving.

```sh
brot watch create --pid 12345 --pid 67890 --all \
  --action clean --object obj_12 --object obj_13 \
  --expires-in 2h --expect-plan "$fingerprint" --yes --detach
```

Save the returned watch ID. A successful detached launch acknowledges
registration. Use `watch history` to see what actually happened. If a
process already exited between preview and approval, make a fresh preview
using the remaining trigger or the worktree itself.

When the set of users is unknown, omit the PIDs. Native cleanup always
requires the worktree to be unused. An explicit `--path-unused` must match
that worktree. For a directory outside Brot, the following watch simply
records when it becomes free.

```sh
brot watch create --path-unused ./build-output --name build-idle --detach
```

## Choose the event, conditions, action and policy

| Component | First release |
| --- | --- |
| Trigger | One or more live process IDs with `--pid`, an explicit `--session-ended ses_2`, or an unused directory. Native cleanup defaults to its own directory. |
| Conditions | Add `--path-unused DIR` to a process or session watch. Cleanup also requires all native safety and ownership checks. |
| Action | `--action record` is the default. Choose `--action clean` with one or two exact IDs, or authorize a fixed program with `--exec`. |
| Policy | The creator, session, reviewed action, eligible exception, preliminary checks, timeout behavior and expiry are saved with the watch. |

Repeat `--pid` up to 64 times. The default `--all` waits for every original
process. With `--any` the first observed exit suffices. Brot compares each
PID with its recorded start time using the session liveness probe. Reuse
with a different start time counts as the original process exiting.
Disappearance says nothing about its exit code. A failed probe holds the
watch. A session trigger requires an existing session and an explicit end.
A presumed-dead session does not establish an end.

These examples record a process exit in the foreground and save a session
watch without starting it.

```sh
brot watch create --pid 12345 --expires-in 10m
```

```sh
brot watch create --session-ended ses_2 --no-start
```

The foreground runner polls about once per second between evaluations.
`--detach` starts an independent process with closed terminal streams.
`--no-start` saves only. After interruption, logout or reboot, resume a
pending watch explicitly. No process starts automatically on boot.
Use `--detach` when the creating session must end before cleanup can proceed.
A watch without a runner cannot observe or log a deadline until its next
run. Read-only commands always show the saved state and absolute deadline.

## Three different time limits

| Option | Effect | Receipt |
| --- | --- | --- |
| `--trigger-timeout 10m` | If no event has been observed by the first poll at or after this time, the default `--on-timeout record` stops the watch. | `timed-out` with no action |
| `--trigger-timeout 10m --on-timeout evaluate` | Only for approved native cleanup. Treat the earlier deadline as the event, then wait for safe conditions. | The timeout event, any wait and the actual cleanup outcomes or refusal |
| `--expires-in 2h` | No new action or cleanup step may start past this hard deadline. Default 1 hour, maximum 24 hours. | `expired` before delivery, or the actual outcome of work already started |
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

Use the ID returned by creation in place of `watch_1`.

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
