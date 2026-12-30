# Blockers

A blocker records what must happen before an object may be cleaned. An object
with an open blocker has status `blocked` (unless pinned `keep`, which remains
`keep` while still refusing clean), and `brot object clean` refuses it
(`BROT503`).

## Checked blockers (evaluated by `brot`)

```sh
brot blocker add <blocked-obj> --condition pr-merged-or-closed --ref https://github.com/owner/repo/pull/1
brot blocker add <blocked-obj> --condition path-absent --ref ./tmp/artifact.log
brot blocker add <blocked-obj> --condition branch-merged --ref feat/topic --base main
brot blocker add <blocked-obj> --condition object-cleaned --ref <prereq-obj>
brot blocker add <blocked-obj> --condition cloud-gone --ref gcp/proj/us-central1/run.service/demo
```

Run `brot blocker evaluate` to re-check open checked blockers in scope (add
`--all` for the whole machine). Pull-request conditions call `gh`, and
`cloud-gone` conditions run the named cloud object's stored `--check-command`
(returning `unknown` if the cloud object is out of scope or has no check
command configured). `object clean` never runs cloud check commands.

## Agent blockers (free text, never auto-evaluated)

Use an agent blocker when readiness depends on human or agent judgment:

```sh
brot blocker add <blocked-obj> --text "keep until the user reviews the benchmark output"
```

Resolve it once the condition holds:

```sh
brot blocker resolve <blk> --note "user reviewed the output"
```

## Wait for a decision

If create help lists `--blocker-cleared`, register while the blocker is
open. Use `brot watch create --blocker-cleared blk_1 --detach` with the
actual blocker ID. The watch reads later decisions and never initiates
a check or grants cleanup approval. For a reviewed merge, see the
`--pr-merged` example in `brot skill view cleanup -o table`. The
`pr-merged-or-closed` check also accepts closure without merging.

## Listing

```sh
brot blocker list
brot blocker list --all -o json
```

`brot blocker list` shows unresolved blockers in scope (agent blockers first)
plus objects whose `needs_validation` flag is set. After compaction
(`post-compact` on Claude Code, Codex, Muse, OpenCode, and Pi; `SessionStart`
with `source: "compact"` on Borg One), hooks re-inject bounded tracked objects
and open blockers from stored rows without starting a background refresh.

## See also

- `brot skill view registration -o table` — attaching blockers during `brot object register`
- `brot skill view cleanup -o table` — resolving `BROT503` clean refusals
- `brot blocker --help` — full flag reference
