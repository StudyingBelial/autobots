# Post-Run Quality Sweep & Agent Improvement

Use this guide when auditing outputs produced by unattended, small-context (64k) local `pi` agents (`cinis`, `argus`, `sisyphus`) run on native Windows via `automationjob`. Treat quality skeptically until verified: process hardening and post-hoc auditing do not replace code review.

## 1. Execution Model Primer
- Jobs run via inline `spec` or `<job_dir>/job.json` + `<task_name>/instructions.txt`.
- Branch hierarchy: `base_branch` -> `job/<job_name>` -> `task/<job_name>/<task_name>` linked worktrees (`<run_log_dir>\worktrees\<task_name>`). Zero auto-commits.
- `UNSECURE` flags indicate files modified outside `write_bounds`, tool path references outside the tightened `allowed_roots` (worktree, `<project_dir>\.git\worktrees\<wt>`, task log dir, task temp dir), or branch/`HEAD` tampering. `UNSECURE` branches **must never be merged**.
- Common small-model failure modes:
  - Duplicated helpers, drifted schemas, or broken seams between independent task worktrees.
  - Hardcoded values, stubs, swallowed errors, or special-cased inputs passing narrow tests.
  - Unwanted documentation, READMEs, docstrings, or explanatory prose comments justifying weak code (only brief section-header comments are allowed unless explicitly requested).
  - Exit code `0` despite `Worker Status: FAIL` or `BLOCKED`, or timeouts leaving half-written code.
  - Writing outside `write_bounds` (`UNSECURE`), even when the implementation itself is good.

## 2. Sweep Everything Before Judging
- Read the job definition (`job.json` + every `<task_name>\instructions.txt`, or the submitted inline `spec`).
- Read the handoff via `automationjob_get_handoff` (with `include_markdown: true` if needed) and inspect logs via `automationjob_logs`.
- Inspect `git status` and diffs via `automationjob_diff` (for each task and/or `job/<job_name>`). Read modified files end to end when auditing logic.
- When tracking trends across runs or tuning `AGENTS.md` / skills / models, call `automationjob_eval` and `automationjob_compare` to ground decisions in pass-rate, retry, security, token, tool-call, turn, and duration metrics.
- Run relevant tests/linters where safe.
- **Do not edit module source code** during the sweep. Ask before applying fixes.

## 3. Classify Issues & Spot Recurring Patterns
For each finding record: **file path**, **line/symbol**, **task name**, **category**, and **severity**:
- `CRITICAL`: broken correctness, security/data loss risk, `UNSECURE` out-of-bounds/tampering, stubbed core logic, broken cross-task contract.
- `HIGH`: failing edge cases, swallowed errors, wrong requirement, duplicated/divergent business logic.
- `MEDIUM`: maintainability hazards, dead code, weak validation, unwanted docstrings/comments/docs.
- `LOW`: minor naming, consistency, or style drift.

Separate **one-off bugs** from **recurring agent patterns** that should be encoded as deterministic lint rules or reusable agent skills.

## 4. Conditional Outputs (Only When Justified)
Do **not** generate unnecessary documentation or `.md` files.
- **If clean**: create **no** files. Report the clean sweep directly in chat.
- **If recurring patterns or significant defects exist**, confirm the output path (default `./inspect/<job_name>_run-<N>/` outside module source trees, reminding the user to clean untracked files before the next run):
  1. **`lint_rules.md`** (only if recurring lintable mistakes exist): pattern, evidence, deterministic rule/config snippet, exact failure signal, and enforcement point (`test_cmd` or project linter).
  2. **`orchestrator_v2_brief.md`** (only if defect count/severity warrants a targeted v2 job or full re-run): severity scoreboard, root-cause breakdown, defect register, recommendation (`Targeted Patch` | `Targeted v2 Job` | `Full v2 Re-run`), and ready-to-use inline `spec` / `job.json` blueprint for `references/create.md`.
  3. **Agent skill upgrades** (direct upgrade path): propose concise, reusable skill `.md` additions for `agents/<name>/skills/` (and/or `AGENTS.md` tightening) when the same small-model mistake keeps repeating. Wait for user approval before writing into `agents/`.

## 5. Output Format
1. **Sweep Verdict**: `CLEAN (good practice)` | `MINOR ISSUES` | `BOTCH JOB / NEEDS REFINEMENT`, plus scoreboard (`CRITICAL` / `HIGH` / `MEDIUM` / `LOW` / total), `UNSECURE` task count, and recurring pattern count.
2. **Files Created**: `None (not required)` or links to created files.
3. **Key Findings**: concise bullets covering critical/high/recurring defects (including unwanted docs/comments and `UNSECURE` edits).
4. **Recommendation & Question**: primary next step (`Accept` | `Targeted Patch` | `Targeted v2 Job` | `Full v2 Re-run`) plus any `eval`/`compare` evidence and proposed `agents/<name>/skills/` upgrade, asking how to proceed.
