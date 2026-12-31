---
name: automationjob-orchestration
description: >-
  Cold-orchestrate isolated background coding, research, and automation jobs on
  native Windows via the local automationjob MCP server (or CLI) without burning
  frontier tokens while local Pi agents run. Use when planning/creating jobs,
  delegating tasks to cinis/argus/sisyphus, checking detached job status or
  handoffs, inspecting diffs/logs/evals, cancelling/resuming runs, or running a
  post-run quality sweep.
---

# Automationjob Orchestration

Single unified skill for cold-orchestrating small-context (64k) local `pi` workers (`cinis`, `argus`, `sisyphus`) through `automationjob`. Keep context light: read the focused reference file for the phase you are in instead of guessing schemas or rules.

## Lean Delegation Loop (Default for Bounded Work)

When running with `automationjob mcp --lean` (or calling the front-door tools in full mode), use the 3-tool loop:

1. **Delegate**: Call `delegate(card, project_dir)` with a strict `TaskCard`. It returns `{ accepted: true, job_id, status_path }` or a one-line refusal.
2. **End the turn immediately**: **Never poll** in a loop while the local worker runs. Reuse detached execution and completion callbacks (`on_complete`, `sentinel`, `webhook`, `notify`).
3. **Read receipt & apply**: On wake/follow-up, call `result(job_id)` to get the compact machine-only receipt (max 5 lines).
   - `PASSED`: review according to the receipt's review level, then call `apply(job_id)`. `apply` refuses dirty trees, `UNSECURE` runs, and conflicting moved bases without switching branches (and returns the branch name if it cannot merge safely).
   - `RETURNED` / `NEEDS_DECISION`: **never repair a returned diff**. Leave the branch unmerged and redo returned work directly on the frontier (or escalate `NEEDS_DECISION` to the user).

### When to Delegate

Default: **keep work with the frontier** unless every check holds:
- `task_type` is allowed: `boilerplate`, `lint_fix`, `tests_from_cases`, or `pattern_edit`.
- There is a concrete machine check in `accept.cmd` (a zero-test filter fails the gate).
- `write_bounds` lists explicit files/dirs within the limit (default: at most 3 files) and does **not** overlap `accept.test_files` or `accept.supplied_tests`.
- No path matches the risk list (`auth`, `concurrency`, `migrations`, `sandbox`, `audit`).

### How to Write a TaskCard

`TaskCard` is strict (`deny_unknown_fields` — extra keys are refused):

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

- Pass `project_dir` as a sibling argument to `delegate`, not inside `card`.
- Keep `goal` and `decisions` short and concrete; the host builds the context packet automatically.
- For `tests_from_cases`, list every required case in `accept.cases` so the gate verifies each case ran and passed.
- For `lint_fix` or `accept.supplied_tests`, the acceptance check must fail before the worker starts and pass after.

## Full Cold-Orchestration Loop (MCP)

Use this 4-step loop so zero frontier tokens are burned while local `pi` executes:

1. **Validate first**: Call `automationjob_validate_job` with an inline `spec` (preferred — no manual folder authoring) or an existing `job` name/path. Confirm the target repo is a top-level git repo with a clean working tree and non-detached `HEAD`.
2. **Submit detached**: Call `automationjob_run_job` with `detach: true` (default) and optional `notify`, `sentinel`, `webhook`, or `on_complete`.
3. **End the turn immediately**: Return `job_id` and `status_path` to the user. Do **not** poll in a loop while the local worker runs.
4. **Inspect on follow-up / wake**:
   - `automationjob_status` for live or finished state.
   - `automationjob_get_handoff` for the compact machine-readable handoff (`include_markdown: true` only when full prose/diff is needed).
   - Only if needed: `automationjob_logs`, `automationjob_diff`, `automationjob_cancel`, `automationjob_resume_job`, `automationjob_eval`, `automationjob_compare`.

Use `automationjob_list_agents` or `automationjob_health` before submitting if unsure which agent or local model endpoint is ready.

## Agent Roster

- `cinis` — coding (`read,edit,write,powershell,grep,find,ls`)
- `argus` — research / review (read-only; `edit,write,powershell,bash` excluded)
- `sisyphus` — automation (`read,edit,write,powershell,grep,find,ls`)

Tasks can override `agent`, `provider`, `model`, `test_cmd`, `task_timeout_secs`, `max_retries`, and `stop_on` individually to run **implement → test → review → fix** loops.

## Safety & Isolation Rules

- **Clean repo, non-mutating HEAD**: `automationjob` creates `job/<job_name>` and linked worktrees `task/<job_name>/<task_name>` without switching your active `HEAD` or auto-committing.
- **Process hardening & redaction**: Tasks run inside a Win32 Job Object (`KILL_ON_JOB_CLOSE`, `DIE_ON_UNHANDLED_EXCEPTION`, active-process cap), with isolated per-task `TEMP`/`TMP`, secret env vars stripped, elevated admin privileges dropped via a restricted token when launched elevated, and secrets redacted from logs, handoffs, and `config show`.
- **Tightened audit bounds**: `allowed_roots` permits only the task worktree, its `<project_dir>\.git\worktrees\<wt>` metadata dir, task log dir, and isolated task temp dir (not the whole `project_dir`).
- **Never merge `UNSECURE`**: Any edit outside `write_bounds`, out-of-scope path reference, or branch/`HEAD` change flags the task `UNSECURE` and exits non-zero. If `HEAD` changes, a `commit_diff` is captured in the handoff. No auto-reversion occurs; inspect before discarding.
- **Check both signals**: Process exit code (`exit 0`, `exit N`, `timeout`) is separate from parsed `Worker Status` (`PASS` / `FAIL` / `BLOCKED` / `UNKNOWN`). Silent exit-`0` failures are caught by `Worker Status` and fail the overall run.
- **No unwanted changes**: Do not merge, delete branches/worktrees, revert files, edit `agents/`, or start a new job without user approval.

## Phase Reference Guides (Read On Demand)

- **Creating / scaffolding jobs (`inline spec`, `job.json`, `write_bounds`, prompt rules, CLI fallback)**: [references/create.md](references/create.md)
- **Reading handoffs & deciding next steps (compact JSON, markdown, test sweep, merge/retry/resume)**: [references/handoff.md](references/handoff.md)
- **Post-run quality sweep (`UNSECURE`, small-model defects, `lint_rules.md`, `orchestrator_v2_brief.md`, skill upgrades)**: [references/inspect.md](references/inspect.md)

## Quick MCP Tool Index

- Lean Front Door (`automationjob mcp --lean`): `delegate`, `result`, `apply`
- Discovery: `automationjob_list_jobs`, `automationjob_list_agents`, `automationjob_health`, `automationjob_history`
- Lifecycle: `automationjob_init_job`, `automationjob_validate_job`, `automationjob_run_job`, `automationjob_resume_job`, `automationjob_cancel`
- Inspection: `automationjob_status`, `automationjob_get_handoff`, `automationjob_logs`, `automationjob_diff`
- Improvement: `automationjob_eval`, `automationjob_compare`
