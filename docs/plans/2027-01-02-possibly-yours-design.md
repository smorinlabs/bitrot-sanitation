# Design: show a session the worktrees and branches it may have created

| | |
|---|---|
| **Status** | Approved 2027-01-02, with the four choices in §8. Built as P54 in two pull requests (§6). |
| **Date** | 2027-01-02 |
| **Written against** | `main` at `92b20f5` (schema 16) |
| **Issue** | #95, the first gap: worktrees that a script creates |

## 1. Purpose

A hook sees the command that an agent ran, not what happened inside it:

```text
agent runs:   python3 spinoff.py
hook sees:    python3 spinoff.py              -> nothing to track
script runs:  git worktree add -b fix ../app  -> brot never learns about it
```

`brot doctor --discover` already finds such worktrees and branches. It cannot say who made them, and nobody runs it at the right moment.

**This design:** `brot session report` and `brot status` compare the creation time of each unregistered worktree and branch with the calling session's own commands. What was created while one of them ran is listed as *possibly yours*, with the command that registers it. `brot` registers nothing by itself.

```text
Possibly yours (created while one of your commands ran, not tracked):
  worktree  ~/c/app          brot object register --type worktree ...
  branch    fix (in app)     brot object register --type branch ...
If you created them, register them. Otherwise leave them.
```

## 2. Why `brot` asks instead of registering

The alternative is to register an item automatically when exactly one session had a command running. I tested both on one real database: 41 days of hook events, with several agents often working at once.

| Question | Result |
|---|---|
| How often is another session's command also running during a command? | 50% of 1,500 sampled commands |
| 15 worktrees with a known owner, still on disk: was the owner's command running when they were created? | 11 of 15 |
| Was the owner's the *only* command running? | 6 of 15 |
| Was only a wrong session's command running? | 0 of 15 |
| If something unrelated is created within 10 minutes of agent activity, how often is exactly one session's command running? | 21% of 3,000 sampled moments |

The last row decides it. A worktree that a person creates in a terminal would be credited to an innocent agent about one time in five, and ownership lets that agent validate and clean it.

| | Register automatically | Ask (recommended) |
|---|---|---|
| Finds, in the 15 known cases | 6 | 11 |
| Cost of a wrong match | A wrong owner | Extra lines, which the agent has to ignore (measured in §9) |
| Two sessions match | Neither gets it | Both are asked, and only the creator knows it is theirs |
| FR-STAT-3, "never auto-registered" | Has to change | Stays |
| Database migration, background process | Probably both | Neither |

**The case from #95, repeated** in a throwaway setup on `brot` 0.13.0. A script ran `git worktree add -b` inside one recorded command:

| Event | Time |
|---|---|
| Command starts (`pre-tool`) | 07:45:38.600 |
| Worktree folder created | 07:45:38.671 |
| Command ends (`post-tool-use`) | 07:45:38.756 |

`brot session report` said `0 outstanding`. `brot doctor --discover --all` listed both the worktree and the branch, without naming a session.

**What it costs:** an agent has to read the report and act on it. An agent that never runs `session report` or `status` registers nothing.

The sample of 15 is small, and the worktrees in it were created by commands that hooks could read. The repeated case above and the first test in §5 cover script-created ones.

## 3. Behavior

**Creation time**

| Item | Read from | Fallback |
|---|---|---|
| Worktree | Creation time of its folder in `<repo>/.git/worktrees/` | First entry of its `logs/HEAD` file, in whole seconds |
| Local branch | Creation time of its reflog file, when it is in the same second as the first entry and that entry is a creation | That first entry, in whole seconds. Without one, the item is not listed |

Git writes reflog entries in whole seconds, and a command can be shorter than that. So a time in whole seconds matches when any part of that second is inside the command's period.

**Command times.** A command runs from its `pre-tool` event to its `post-tool-use` or `post-tool-use-failure` event in `hook_events`. Calls that overlap are one period. An end without a start is not used. A start without an end counts up to the end of the agent's turn or session, and for at most one hour: a command that was denied or killed has no end either. Events of subagents and compactions do not end a command.

The commands of sessions that the calling session spawned or continued as count too, as in the rest of the report. A subagent is usually gone when its parent writes the report.

**Which repositories.** Every repository that holds a registered object, plus the one in the current directory. Looking only at the session's own repositories would have missed the case in #95, because that session had no object there. The cost is in §9.

**Where it shows.** In `session report` and `status` when they run for one session. Not for a person without a session, and not with `--repo` or `--all`. Also not with `--session`, because the printed command would register for the caller. JSON output gets a `possibly_yours` list, which is absent when empty. `status -o jsonl` stays one line per object.

**Limits on the work.** The search runs after the safety checks and counts against the same 25 s reporting budget of `status`. If it cannot finish, the report says so instead of showing nothing. It is local only. It reads creation times from Git's own files first, and runs `git` only in repositories with a match, so it compares no file content and runs no repository filter.

Both commands stay strictly read-only.

## 4. One change to the hook

`brot` can only use a start time that names a session. Today, with `[guard] mode = "off"`, which is the default, a `pre-tool` event is stored as `ignored` without its session. In the tested database that affected 51% of Codex's start events and 86% of Antigravity's.

The change: store the session when `brot` already knows it. The event stays `ignored`, creates no session, and prints nothing. This adds one lookup by key to a hook that must stay under 100 ms at the 95th percentile.

Agents whose setup sends no `pre-tool` event get no list.

## 5. Tests

Written first, in this order:

1. A real script that runs `git worktree add -b` inside one recorded command: the worktree and the branch are listed for that session, and the printed commands register both.
2. Two sessions with overlapping commands: both are asked. A third session is not.
3. Created between commands, before the session started, or by a person: not listed.
4. Already registered, or cleaned and recorded as gone: not listed.
5. Missing creation time, missing or expired reflog, renamed branch: the fallback is used, or the item is left out. Never a guess.
6. The database and the repositories are byte for byte the same after both commands.
7. Guard off: a known session is stored with the event, an unknown one is not created, and the hook's output does not change.
8. The measured time of both commands with 100 candidates, before and after.

## 6. Delivery

One project, two pull requests:

| Pull request | Contents |
|---|---|
| 1 | The hook change in §4. Useful only with the second, but it has to run for a while before there is data |
| 2 | The list in `session report` and `status`, the agent guide, FR-STAT-1 and FR-STAT-3 |

## 7. Not included

- Files, cloud resources and pull requests. They have no list that `brot` could compare.
- Repositories where `brot` has no object and the session is not working.
- The branch that the main checkout has out, for example after `git switch -c`, and the local default branch. `doctor --discover` leaves them out too.
- Branches in repositories that use Git's reftable format. Their creation times cannot be read from files, and the report says so.
- Commands that keep running in the background after their `post-tool-use` event.
- The other two gaps in #95: branches registered only by half, and leaked test folders.

## 8. Approved choices

| # | Choice | Main cost |
|---|---|---|
| 1 | Ask, never register automatically | Depends on the agent acting on the report |
| 2 | Ask every session whose command was running, not only a single match | Some lines go to a session that did not create the item. Measured after approval, in §9: more than expected |
| 3 | Search every repository where `brot` has an object | 0.03 s more per report without a match, and about 0.5 s with 11 matches. The approved text said 0.3 s (§9) |
| 4 | Store the session of `pre-tool` events while the guard is off | One more lookup in that hook |

## 9. Measured after building

On the same real database, with 28 repositories, 65 worktrees and 131 branches, of which 108 items were unregistered and had a usable creation time.

**Time**, median of 9 runs with `--offline`, on a busy computer:

| Command | Before | After |
|---|---|---|
| `brot status`, a session with no match | 0.12 s | 0.15 s |
| `brot status`, a session with 11 matches | 0.47 s | 0.99 s |
| `brot session report`, a session with 11 matches | 0.52 s | 1.05 s |

**How many lines.** Of about 780 sessions, 21 would be shown a list: 132 lines in total, half of them 2 lines or fewer, and at most 27.

**Why so many.** A long command, such as a test run of some minutes, overlaps whatever other agents create meanwhile. An agent that prepares five repositories at once adds ten lines to the list of every session with a command running. In the session that built this feature, all 11 lines belonged to other agents.

So the list finds what it should, and most of its lines are not for the reader. The guide therefore tells an agent to register an item only if it knows that its own command created it.

**Leaving out long commands** would remove much of this. On the same database, with 21 worktrees whose owner is known:

| Commands counted | Owner found | Sessions with a list | Lines in total | Median lines |
|---|---|---|---|---|
| All (as built) | 17 of 21 | 21 | 132 | 2 |
| Up to 10 minutes | 17 of 21 | 14 | 100 | 2 |
| Up to 1 minute | 17 of 21 | 8 | 62 | 2 |

The 17 creating commands took 0.2 s to 9.8 s. The sample is small and has no slow setup script, which is what a limit would miss. No limit is built.
