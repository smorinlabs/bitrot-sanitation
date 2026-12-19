# Blockers

A blocker records what must happen before an object may be cleaned. Any object
with an unresolved blocker has status `blocked`, and `brot object clean` refuses
it (`BROT503`).

## Checked blockers (evaluated by `brot`)

```sh
brot blocker add <obj> --condition pr-merged-or-closed --ref https://github.com/owner/repo/pull/1
brot blocker add <obj> --condition path-absent --ref ./tmp/artifact.log
brot blocker add <obj> --condition branch-merged --ref feat/topic --base main
brot blocker add <obj> --condition object-cleaned --ref <obj>
brot blocker add <obj> --condition cloud-gone --ref gcp/proj/us-central1/run.service/demo
```

Run `brot blocker evaluate` to re-check open checked blockers in scope (add
`--all` for the whole machine). Pull-request conditions call `gh`, and
`cloud-gone` conditions run the object's stored check command. `object clean`
never runs cloud check commands.

## Agent blockers (free text, never auto-evaluated)

Use an agent blocker when readiness depends on human or agent judgment:

```sh
brot blocker add <obj> --text "keep until the user reviews the benchmark output"
```

Resolve it once the condition holds:

```sh
brot blocker resolve <blk> --note "user reviewed the output"
```

## Listing

```sh
brot blocker list
brot blocker list --all -o json
```

`brot blocker list` shows unresolved blockers in scope (agent blockers first)
plus objects awaiting validation (`needs_validation`). After compaction on
Claude Code, Codex, Muse, and OpenCode, hooks re-inject bounded tracked objects
and open blockers from stored rows without starting a background refresh.

## See also

- `brot skill view registration` — attaching blockers during `brot object register`
- `brot skill view cleanup` — resolving `BROT503` clean refusals
- `brot blocker --help` — full flag reference
