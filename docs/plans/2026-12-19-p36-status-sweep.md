# Project P36 — Front-Door `brot status`, `brot sweep`, and `brot check` Registry

> **Repo:** `bitrot-sanitation` (`feat/p36-status-sweep`, branched cleanly from `origin/main` `73ac9bd`)
> **Schema:** Migration 14 (`014_status_sweep_provenance.sql`, strictly additive nullable `objects` columns + index; cleanly rebaseable to `015` if `P34` merges first)
> **CLI Standard:** Pinned to **CLI Design Standard v1.4.15** (`standard` tier, Standard noun-verb profile; `CONFORMANCE.md`)
> **Workspace invariants:** Rust MSRV 1.96, `unsafe_code = "forbid"`, zero `tokio`, bundled `rusqlite`, `workspace_edges` intact, zero stdout/stderr/network regressions on `brot hook`

---

## 1. Goal & Locked Design Decisions

Provide a safe, trustworthy, LLM- and human-friendly front door for understanding tracked state (`brot status`), cleaning everything provably safe in one command (`brot sweep`), and inspecting the fixed read-only safety check taxonomy (`brot check list|view`), backed by a hardened safety bar and a single shared eligibility evaluator shared with `brot object clean`.

### Locked Decisions (Q1–Q4 + Follow-Ups)

1. **Provenance & Validation (`Q1 = Option 2`, amending `FR-OBJ-5b`):**
   - Explicit `validation_reason` (`hook-capture | unattributed | imported | recovered | revived`) alongside `needs_validation` for full backward compatibility.
   - Always strictly gated (never auto-swept): `unattributed`, `imported`, `recovered`, `revived`, and all hook-captured `file`/`directory` items (no `/tmp` prefix exemption).
   - Auto-reconciled safely (zero deletion): already-merged/closed PRs, confirmed-absent items, already-deleted remote branches.
   - Hook-captured Git artifacts (`worktree` and `branch`) are auto-eligible without manual `validate` ONLY when ALL 5 hold:
     1. Creation-proving capture (`C102`/`C103`–`C105`/`C108`, including `git worktree add -b` paired with `C102`; NOT `C101` on an existing branch/detached HEAD, NOT plain `C106` push-to-existing).
     2. Positive end-of-life proof beyond mere ancestry (exact merged PR `headRefOid == tip`, or verified local merge past `creation_sha`).
     3. Disposal authority (inactive; not owned by a live subagent or other active session).
     4. All safety checks pass at `low` risk (failing closed when offline/inconclusive).
     5. Reversible effect (`archive` / `backup-ref` / `quarantine` / `trash` / `MarkOnly`; never `hard`).
   - One shared evaluator across `status`, `sweep`, and `object clean` (Stage 3 + Step 10b): `sweep` never bypasses checks `object clean` enforces. Exact proof (`pr_url`, `headRefOid`, `tip_sha`, `creation_sha`) is recorded in `action_log` without flipping `objects.needs_validation` on the row so restored objects never masquerade as human-validated.
   - Multi-ID `brot object validate <id>…`.

2. **Safety Bar (`Q2 = Rung 4 Hardened + B1 + Local Merges`):**
   - **Pushed ≠ Done:** Remove blanket remote-ref acceptance in `branch.rs` and extend `BROT504:pr-open` and end-of-life checks across worktrees and local branches (`worktree_checks.rs`, `branch.rs`). Detached HEAD and legacy branches without `creation_sha` fail safe to `review`. Local-only merges qualify ONLY when `tip != creation_sha` AND `is_ancestor(tip, base)` AND no open PR (if a GitHub remote exists and `gh` is offline/failing, fail closed as `unknown`). Record `creation_sha` at branch/worktree capture/registration going forward.
   - **In-use & ordering:** Refuse cleaning caller's `cwd` (and descendants) as hard-stop `BROT505`. Clean worktrees (borrowers-first) before their checked-out local branches and **re-evaluate the branch live** after worktree removal; a skipped/raced worktree reports its dependent branch cleanly as `blocked by obj_X`.
   - **Gitignored worktree files (`B1`):** Fail-closed, recursively verified build-cache allow-list (`target/`, `node_modules/`, `.venv/`, `__pycache__/`, `.build/`, `.DS_Store` + user-config additions via `[sweep] ignored-allowlist`; project `.brot/brot_config.toml` can only *tighten* to a subset, never add patterns). Recursively inspect matched cache dirs for hidden nested git repos (`P25`), unreadable entries, and stateful files (`.env*`, `*.sqlite*`, `*.db`, `*.pem`). Non-allowlisted / stateful / unknown ignored files ALWAYS block into `Data at risk` — never silently deleted, never copied into quarantine.
   - **Remote branches (`Rung 4`, on by default, hardened):**
     - Read-only `ls-remote` reconciles already-deleted remote branches (`MarkOnly` + stale tracking ref prune, zero pushes).
     - Live merged remote branches auto-delete in `sweep` (forcing `backup-ref` + `--force-with-lease`, never `hard`, ignoring `--override`) ONLY when ALL 6 hold:
       1. Default-branch hard stop (local + live `ls-remote --symref`).
       2. Long-lived branch guards: refuse if `> 1` merged PR has ever used that head branch name; verify GitHub branch protection and repository rulesets (failing closed to `unknown`); enforce `[sweep] protected-branches` globs (`main`, `master`, `develop`, `staging`, `release/*`, etc.; project config may only add patterns).
       3. Stacked-PR check: `gh pr list --base <branch> --state open` must be empty.
       4. Creation-proving capture or explicit registration/validation (`C106` push-to-existing stays gated).
       5. Same-repo head identity (`isCrossRepository == false` and matching `headRepositoryOwner`), paginated PR lookup with truncation refusal (replacing `--limit 10`), and `pushurl` verification (`git remote get-url --push --all`, rejecting multiple push URLs or URL drift).
       6. Non-interactive SSH (`BatchMode=yes` without clobbering user `core.sshCommand`), merged PR URL printed alongside `brot object restore <id>`, `--local-only` flag, and user-config opt-out (`[sweep] remote-branches = "off"`, `UserOrSystemOnly`).
   - **Policy ceiling:** `[clean] policy` governs consent only; it never widens the safety ceiling.

3. **Scope, Session Detection & Orphans (`Q3 = Option B + 3a`):**
   - Always print a `Scope:` header (and matching JSON `scope` object) showing resolved scope, detection source (`via CLAUDE_CODE_SESSION_ID`, `via cwd`, etc.), and distinguishing `NOT REGISTERED (0 evaluated)` vs `0 outstanding`.
   - **Agent (`Source::Agent`):** Sees full D-21 walk + fork-parent hint + 1-line same-repo footer (unowned/orphaned count). Sweeps ONLY own session + verified continuations (`link_source != inferred`) + *ended* subagents (never live subagents, `inferred`-only `/clear` links, `forked_from` parents, or others' orphans). Incidental actions (`object note`, etc.) no longer silently upgrade `inferred`-only links (`scope.rs`). `--session <id>` passed on the CLI by an agent is view-only (`sweep` refuses `BROT402`, exit `4`).
   - **Human (`Source::Human`, TTY):** Defaults to current Git common repository (outside Git requires `--repo`/`--session`/`--all`; `--all` sweep requires explicit TTY confirmation). Sweeps ALL "no live owner" objects (`ended` + `presumed-dead`/orphaned after a fresh liveness pass + in-transaction recheck; live sessions and caller's `cwd` protected). Human `--session <id>` at a TTY can target that session directly.
   - **`Unattributed` (no session, no TTY):** Report-only; `sweep` refuses (`BROT402`, exit `4`).
   - Record `repo_common_dir` at registration going forward; derive from Git locators / PR slugs / path containment for existing rows; show count of outside-repo items with `--all` hint.

4. **Front-Door CLI, Check Registry, Output & Exit Codes (`Q4 + Follow-Ups`):**
   - `brot status`: 100% strictly read-only (`open_read_only`/`open_unmigrated`, `allow_background: false`, in-memory liveness only, no Git index refresh writes, skips cloud `--check-command` as `skip: external check command`). Missing DB → `NOT REGISTERED (0 evaluated)`, exit `0`; behind-schema DB → `DB BEHIND`, exit `5` (`run 'brot doctor --fix'`).
   - `brot sweep`: acts under `[clean] policy` (human TTY prompts unless `-y`; non-TTY agents act under `auto`/`auto-low-risk`/`direct`; `confirm-batch` refuses `BROT205` exit `2` with preview + `--on-behalf-of user --yes` hint; `confirm-each` stays report-only for non-TTY agents; `--dry-run` previews identically to `status`; NEVER accepts `--force`, `--override`, or `--force-agent`).
   - 4-state safety-direction checks: `pass | block | unknown | skip` (`unknown` always fails closed). Bounded network concurrency (`std::thread::scope`, zero `tokio`), per-probe timeout, deduplicated PR lookups, circuit breaker on rate limit (`unknown: rate-limited`).
   - Dedicated read-only `brot check list` and `brot check view <code|id>` with fixed codes (`K1xx` git, `K2xx` github, `K3xx` fs, `K4xx` session/provenance/blockers) and descriptive safety-direction slugs mapping `block` → existing `RefusalKey` / `ErrorCode`.
   - Output: compact LLM-friendly 1-row-per-object `table` default (`[K###]` inline, `--details` / `--explain <id>`, no ANSI/wrapping on non-TTY) + `--json` / `-o jsonl` / `-o name` / `BROT_OUTPUT=json`.
   - Flags: `--offline`, `--local-only`, opt-in `brot sweep --fetch` (single non-interactive `git fetch --no-prune`, `BatchMode=yes`, updates `refs/remotes/*` only, never fast-forwards local `main`, conflicts with `--offline`/`--local-only`), `--fail-fast`.
   - Exit codes: `0` findings / clean sweeps with leftovers / `raced` rechecks; `1` mid-execution git/fs error; `2` usage/config/consent (`BROT205`); `3` explicit scope not found; `4` unattributed or agent `--session` sweep (`BROT402`); `5` behind-schema DB.
   - Built-in `brot skill` guide updated to make `brot status` and `brot sweep` the primary front door, plus `CAPABILITIES` tokens (`"status-sweep"`, `"check-registry"`).

---

## 2. Schema Migration (v14)

`src/migrations/014_status_sweep_provenance.sql` (strictly additive, `ROWS_FIT_FROM = 1`):

```sql
ALTER TABLE objects ADD COLUMN validation_reason TEXT
  CHECK (validation_reason IN ('hook-capture','unattributed','imported','recovered','revived'));
ALTER TABLE objects ADD COLUMN creation_sha TEXT;
ALTER TABLE objects ADD COLUMN repo_common_dir TEXT;
ALTER TABLE objects ADD COLUMN creation_proving INTEGER NOT NULL DEFAULT 0
  CHECK (creation_proving IN (0,1));

CREATE INDEX objects_repo_common_dir ON objects(repo_common_dir);
```

- Existing v1–v13 exports import unchanged (nullable / defaulted columns).
- Legacy rows with `needs_validation = 1` and `validation_reason IS NULL` derive their reason deterministically from registrations/import provenance.

---

## 3. Check Registry (`K101`–`K405`)

| Code | Slug | Category | Maps `block` to |
|---|---|---|---|
| `K101` | `git.worktree-clean` | `git` | `BROT504:dirty-tree` / `BROT504:hidden-changes` |
| `K102` | `git.worktree-unblocked` | `git` | `BROT504:locked` / `unborn-head` / `operation-in-progress` / `submodules` / `submodule-unpushed-commits` / `partial-clone` |
| `K103` | `git.branch-not-checked-out` | `git` | `BROT504:checked-out` / `BROT504:symbolic-ref` |
| `K104` | `git.branch-merged` | `git` | `BROT504:unmerged` / `BROT504:unpushed-commits` |
| `K105` | `git.attached-branch` | `git` | `BROT504:unmerged` |
| `K106` | `git.not-default-branch` | `git` | `BROT504:default-branch` |
| `K107` | `git.not-protected-branch` | `git` | `BROT504:default-branch` (protected glob) |
| `K108` | `git.remote-url-matches` | `git` | `BROT507` / `BROT504:partial-clone` |
| `K201` | `github.no-open-pr` | `github` | `BROT504:pr-open` |
| `K202` | `github.pr-merged-at-tip` | `github` | `BROT504:pr-closed-unmerged` / `BROT504:unmerged` |
| `K203` | `github.pr-terminal` | `github` | `BROT504:pr-open` |
| `K204` | `github.no-stacked-prs` | `github` | `BROT504:pr-open` (stacked PRs) |
| `K205` | `github.single-use-branch` | `github` | `BROT504:unmerged` (reused branch name) |
| `K206` | `github.branch-unprotected` | `github` | `BROT504:default-branch` (GitHub protection/ruleset) |
| `K301` | `fs.ignored-files-safe` | `fs` | `BROT506` (stateful/unknown ignored files) |
| `K302` | `fs.no-nested-repos` | `fs` | `BROT506:ignored-repository` / `BROT506:nested-repository` / `BROT505` |
| `K303` | `fs.no-escaping-symlinks` | `fs` | `BROT506:escaping-symlink` |
| `K304` | `fs.not-deny-listed` | `fs` | `BROT505` |
| `K305` | `fs.not-caller-cwd` | `fs` | `BROT505` |
| `K306` | `fs.target-present` | `fs` | `BROT509` |
| `K401` | `session.disposal-authority` | `session` | `BROT402` |
| `K402` | `provenance.validated-or-proven` | `session` | `BROT503` |
| `K403` | `object.no-open-blockers` | `session` | `BROT503` / `BROT503:unevaluated-blocker` |
| `K404` | `object.cleanable-status` | `session` | `BROT503` / `BROT508` |
| `K405` | `remote.sweep-enabled` | `session` | `BROT503` |

---

## 4. Phased TDD Execution Waves

- **Wave 0 (`[P36-T00]`):** Save this plan and register `Project P36` in `PROJECTS.md`.
- **Wave 1 (`[P36-TS01]` / `[P36-T01]`):** Migration 14, `ValidationReason`, `creation_sha` / `creation_proving` / `repo_common_dir` capture and derivation, `scope.rs` inferred-link upgrade fix, `[sweep]` config section + layer guards, `context::resolve_detailed`.
- **Wave 2 (`[P36-TS02]` / `[P36-T02]`):** `crates/core/src/checks.rs` registry (`K101`–`K405`) and `brot check list|view` CLI (`crates/cli/src/check.rs`).
- **Wave 3 (`[P36-TS03]` / `[P36-T03]`):** Pushed ≠ Done fixes in `branch.rs` and `worktree_checks.rs`, caller `cwd` hard-stop in `sanity.rs`, `B1` recursive ignored-file verifier (`crates/core/src/clean/ignored.rs`), Rung 4 hardenings in `adapters.rs` / `git_run.rs` / `remote.rs` (same-repo PR filter, truncation refusal, stacked PRs, >1 merged PR, branch protection/rulesets, `pushurl`, non-interactive SSH `BatchMode=yes`), and the single shared eligibility evaluator (`crates/core/src/clean/eligibility.rs`) wired into `object clean` Stage 3 + Step 10b.
- **Wave 4 (`[P36-TS04]` / `[P36-T04]`):** `brot status` (100% read-only, bounded concurrency, rate-limit circuit breaker) and `brot sweep` (policy consent, `--fetch`, worktree→branch live re-evaluation, `raced` exit 0, R6.1/R6.3 exit codes, compact LLM-friendly table + JSON/JSONL/Name).
- **Wave 5 (`[P36-TS05]` / `[P36-T05]`):** Update `crates/core/src/skill/`, `CAPABILITIES`, `CONFORMANCE.md`, `docs/design.md`, `docs/requirements.md` (§17 traceability), `README.md`, snapshots, and full verification (`make check`, `just all`, `just check-no-sqlite`, `just msrv`, targeted `just test-slow`).
