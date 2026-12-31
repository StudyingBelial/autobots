---
name: autobots-orchestration
description: >-
  Cold-orchestrate isolated background coding, research, and autobotss on
  native Windows via the local autobots MCP server (or CLI) without burning
  frontier tokens while local Pi agents run. Use when planning/creating jobs,
  delegating tasks to cinis/argus/sisyphus, checking detached job status or
  handoffs, inspecting diffs/logs/evals, cancelling/resuming runs, or running a
  post-run quality sweep.
---

# Autobots Orchestration

Cold-orchestrate small-context (64k) local `pi` workers (`cinis`, `argus`, `sisyphus`) through `autobots`. Keep context light: read the focused reference file on demand instead of guessing schemas.

## Change Routing

The main agent chooses the route; `autobots` keeps its existing eligibility policy and can still refuse a delegation.

| Route | When |
| --- | --- |
| Direct | All tiny conditions below hold |
| `delegate` | One bounded, testable task that is not tiny |
| `drive` | Dependent tasks or a design decision |

**Tiny** (all required):
- Cause is known.
- At most 2 files and 20 changed lines (added + removed).
- No change to a public interface, dependency, migration, security code, test, or CI workflow.
- An existing command can verify it.

User instructions ("fix it yourself", "delegate it") override the route, but never protected paths, approvals, or safety rules.

### Direct Route

1. State the route and reason in one line.
2. Make the edit.
3. Check size with `git diff --numstat`, counting only this change.
4. Run the verifying command and show the diff. Do not push without approval.

If the change outgrows the limit, stop and say so. Keep the partial diff and ask whether to continue directly or delegate; do not discard the user's work.

### Refused Delegation & Limits

- A refusal by the eligibility policy does not make a change tiny. Report the refusal reason and ask the user how to proceed.
- Direct edits have no `autobots` gate, audit, or receipt; CI and user review are the checks.
- For tuning, log per fix: route, files, lines, frontier tokens (if shown), and whether it passed first time. Adjust limits after about 20 fixes.

## Lean Delegation Loop (Default for Bounded Work)

Use the 3-tool loop (`autobots mcp --lean` or full mode):

1. **Delegate**: Call `delegate(card, project_dir)` with a strict `TaskCard`. Pass `wait_secs` (clamped below MCP client timeout) for fast tasks to avoid a separate `result` call; on timeout it returns `{ accepted: true, timed_out: true, job_id }` without losing or duplicating the job.
2. **End the turn immediately** if still running: **never poll** in a loop. Reuse detached execution and completion callbacks (`on_complete`, `sentinel`, `webhook`, `notify`).
3. **Read receipt & act**: On wake, call `result(job_id)` for the compact machine-only receipt (max 5 lines, capped at `max_receipt_chars`, default 2,000).
   - `PASSED`: follow the receipt's review level, then call `apply(job_id)`. `apply` refuses dirty trees, `UNSECURE` runs, and conflicting moved bases without switching `HEAD`.
   - `RETURNED` / `NEEDS_DECISION`: **never repair a returned diff**. Use `code`, `assertion`, `files`, and `next` (`rescope`, `escalate`, `take_over`) to pick the next step without reading logs. Partial work stays off the main tree.

### When NOT to Delegate

Keep work on the frontier by default. **Do not delegate** if any of these hold:
- The change qualifies as tiny under Change Routing (take the direct route instead).
- Requirements are ambiguous, exploratory, or require design judgment / public API or schema changes.
- `task_type` is not allowed (`boilerplate`, `lint_fix`, `tests_from_cases`, `pattern_edit`) or was refused by history policy (use `override_history: true` only intentionally).
- There is no concrete machine check in `accept.cmd` (zero-test filters fail the gate), paths don't exist yet without `allow.new_files: true`, or supplied bug-fix tests don't fail first in the sandbox.
- `write_bounds` exceeds 3 explicit files, overlaps `accept.test_files` / `accept.supplied_tests`, or matches risk paths (`auth`, `concurrency`, `migrations`, `sandbox`, `audit`).

### How to Write a Short TaskCard

`TaskCard` is strict (`deny_unknown_fields`). Keep `goal` and `decisions` to one concrete line each, list only the needed `symbols`, and pass `project_dir` as a sibling argument:

```json
{
  "task_type": "lint_fix",
  "goal": "Clear unused-import warnings in parser.rs",
  "symbols": ["parse_token"],
  "decisions": ["No new modules"],
  "write_bounds": ["src/parser.rs"],
  "accept": { "cmd": "cargo test parser", "test_files": [] },
  "allow": { "new_files": false, "new_dependency": false, "public_api_change": false }
}
```

- For `tests_from_cases`, list every case in `accept.cases`.
- For `lint_fix` or `accept.supplied_tests`, the check must fail before the worker starts and pass after.
- `suggested_companion_files` in `delegate` responses are read-only hints from past `BLOCKED: NEEDS` requests; they never widen write access.

### When to Read a Full Diff

Do **not** read full diffs by default. Open `autobots_diff` (or `partial_diff_path` / logs) only when:
- The receipt asks for review (`review: full`, `sampled (review)`, or `sampled (review: risk)`).
- The receipt reports `public API changed`, `UNSECURE`, or an unverified check.
- You chose `take_over` or `rescope` on a `RETURNED` / `NEEDS_DECISION` task and need the partial diff.

## Full Cold-Orchestration Loop (MCP)

1. **Validate first**: `autobots_validate_job` with inline `spec` (preferred) or existing `job`. Confirm clean git repo and non-detached `HEAD`.
2. **Submit detached**: `autobots_run_job` with `detach: true` (default) and optional `notify`, `sentinel`, `webhook`, or `on_complete`.
3. **End the turn immediately**: Return `job_id` and `status_path`; do **not** poll.
4. **Inspect on wake**: `autobots_status`, then `autobots_get_handoff` (`include_markdown: true` only when needed). Use `autobots_logs`, `autobots_diff`, `autobots_cancel`, `autobots_resume_job`, `autobots_eval`, `autobots_compare` only when needed.

Use `autobots_list_agents` or `autobots_health` if unsure which agent or local model endpoint is ready.

## Agent Roster

- `cinis` — coding (`read,edit,write,powershell,grep,find,ls`)
- `argus` — research / review (read-only; `edit,write,powershell,bash` excluded)
- `sisyphus` — automation (`read,edit,write,powershell,grep,find,ls`)

## Safety & Isolation Rules

- **Clean repo, non-mutating HEAD**: Creates `job/<job_name>` and linked worktrees `task/<job_name>/<task_name>` without switching `HEAD` or auto-committing.
- **Process hardening & redaction**: Win32 Job Object (`KILL_ON_JOB_CLOSE`, `DIE_ON_UNHANDLED_EXCEPTION`, active-process cap), isolated `TEMP`/`TMP`, secret env vars stripped, restricted token when elevated, secrets redacted from logs/handoffs/`config show`.
- **Tightened audit bounds**: `allowed_roots` permits only the task worktree, its `.git\worktrees\<wt>` metadata dir, task log dir, and isolated task temp dir. Detects Windows, extended-length, UNC, MSYS/Cygwin/WSL, and `..` traversal paths (see `docs/audit_blind_spots.md`).
- **Never merge `UNSECURE`**: Out-of-bounds edits, out-of-scope path refs, or branch/`HEAD` changes flag `UNSECURE` and exit non-zero. Check both process exit code and `Worker Status`.
- **Cost accounting**: `autobots eval` reports calls, estimated chars, worker tokens, and cost per accepted change (including failed/refused/takeover work; see `docs/frontier_accounting.md`).
- **No unwanted changes**: Do not merge, delete branches/worktrees, revert files, edit `agents/`, or start a new job without user approval.

## Phase Reference Guides (Read On Demand)

- **Creating / scaffolding jobs**: [references/create.md](references/create.md)
- **Reading handoffs & deciding next steps**: [references/handoff.md](references/handoff.md)
- **Post-run quality sweep**: [references/inspect.md](references/inspect.md)

## Quick MCP Tool Index

- Lean Front Door (`autobots mcp --lean`): `delegate`, `result`, `apply`
- Discovery: `autobots_list_jobs`, `autobots_list_agents`, `autobots_health`, `autobots_history`
- Lifecycle: `autobots_init_job`, `autobots_validate_job`, `autobots_run_job`, `autobots_resume_job`, `autobots_cancel`
- Inspection: `autobots_status`, `autobots_get_handoff`, `autobots_logs`, `autobots_diff`
- Improvement: `autobots_eval`, `autobots_compare`
