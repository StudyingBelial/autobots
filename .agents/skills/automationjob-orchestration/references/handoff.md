# Interpreting Handoffs & Next Steps

At the end of every run, `automationjob` automatically writes a compact machine-readable handoff JSON, a Markdown handoff, and `summary.json`. Your job is to **interpret** those artifacts (never create a new handoff), verify safety, and recommend the next step.

## 1. Handoff & Log Locations
- **Preferred (MCP)**: Call `automationjob_get_handoff` with `target` (`job_id` like `demo__run-1`, job name, or log dir). Set `include_markdown: true` only when full prose, attempt history, or diff patches are needed.
- **Files on disk**:
  - Primary markdown: `<handoff_dir>\<job_name>_<YYYY-MM-DD>_run-<N>.md` (defaults to `<job_dir>\hand off\` unless `handoff_dir` is set).
  - Compact JSON: `<handoff_dir>\<job_name>_<YYYY-MM-DD>_run-<N>.compact.json` and `<run_log_dir>\handoff.compact.json`.
  - Log copy: `<run_log_dir>\hand off\<job_name>_<YYYY-MM-DD>_run-<N>.md`.
  - Summary: `<run_log_dir>\summary.json`.
  - Run logs: `<logs_dir>\YYYY\MM\DD\<job_name>\<run_number>\`:
    - `stages\setup\{stdout.log,stderr.log,tmp\}` (if `setup_cmd` ran)
    - `worktrees\<task_name>\` (linked git worktree per task; zero auto-commits)
    - `tasks\<task_name>\{events.jsonl,stderr.log,test_stdout.log,test_stderr.log,session\,tmp\,attempts\attempt-<k>\}`
- Secrets are redacted before writing logs, compact JSON excerpts, and markdown handoffs.

## 2. Execution & Security Semantics
- **Branch hierarchy**: `base_branch` -> `job/<job_name>` -> `task/<job_name>/<task_name>` (separate linked worktree per task).
- **Dependency modes**:
  - `separate`: independent branches; verify cross-task integration before merging.
  - `dependent_auto_merge`: cleanly passed `SECURE` tasks are merged into `job/<job_name>`; `merge_failed` flags conflicts or blocked dependents.
- **Exit codes & `UNSECURE`**:
  - `automationjob` returns deterministic non-zero exit codes when setup fails, tasks/tests fail, merges fail, or any task is `UNSECURE`.
  - **No auto-commits and no auto-reversion**: flagged branches are preserved for reference. **Never merge any `UNSECURE` branch.**
  - `Process` exit code (`exit 0`, `exit N`, `timeout`) is separate from parsed `Worker Status` (`PASS`, `FAIL`, `BLOCKED`, `UNKNOWN`). Catch silent exit-`0` failures using `Worker Status`.
  - `UNSECURE` indicates changed files outside `write_bounds`, tool path references outside the tightened `allowed_roots` (worktree, `<project_dir>\.git\worktrees\<wt>`, task log dir, task temp dir), or branch/`HEAD` tampering. If `HEAD` changed, check the `### Commit diff (HEAD changed)` section in the markdown handoff.
  - When `handoff_include_patch: true` is configured, markdown handoffs also contain a capped `### Diff patch` block.
- **Resume / reuse**: Tasks reused from a previous run via `automationjob_resume_job` / `automationjob resume` are marked `reused: true` with `reused_from_run`.

## 3. Inspect Handoff & Logs
- Check `overall_status`, `exit_code`, `security`, `setup_failed`, `counts` (`passed`/`failed`/`skipped`/`reused`/`unsecure`/`merge_failed`), `base_branch` -> `job_branch`, and `dependency_mode`.
- Review each task for mismatches: `exit 0` with `Worker Status: FAIL/BLOCKED`, `timeout`, failed `test_cmd`, `merge_failed`, or `UNSECURE`.
- For failed, timed-out, or `UNSECURE` tasks, call:
  - `automationjob_logs` (`task`, `stream`: `events|stderr|test|test-stdout|test-stderr|all`, `tail`)
  - `automationjob_diff` (`task`, `stat`, `max_lines`)

## 4. Run a Full Test Sweep (Safety Net)
- Before recommending merge, run the target project's full test/lint suite on each candidate `SECURE` task branch worktree (or merged `job/<job_name>` branch for `dependent_auto_merge`).
- Record exact commands, exit codes, pass/fail counts, and any discrepancy vs. the handoff's `test_result`.

## 5. Decide Next Steps
Do **not** merge, delete branches/worktrees, revert files, or launch a new job without asking the user first.

Choose one primary recommendation:
1. **Ready to accept / merge** — `SECURE`, `exit 0`, `Worker Status: PASS`, task test and full sweep passed.
2. **Run a quality sweep (`references/inspect.md`)** — tests pass or mostly pass, but implementation looks brittle, contains unwanted docs/comments, or may have hidden defects.
3. **Resume or create a targeted fix / v2 job** — use `automationjob_resume_job` for bounded failed/blocked tasks, or create a tightened v2 job (`references/create.md`) for `UNSECURE` bounds mistakes.
4. **Manual fix / unblock** — setup failure, timeout, missing dependency, `BLOCKED:` outside scope, or environment/model failure.

## 6. Output Format
1. **Run Summary**: `job_id`, run number, agent/model, `base_branch` -> `job_branch`, dependency mode, overall status/exit code, security, retries, duration/telemetry, and handoff path.
2. **Task Table**: task, branch, attempts, process/timeout, worker status, security (`SECURE`/`UNSECURE`), test result, merge/reuse state, and key flags.
3. **Full Test Sweep Results**: exact commands, pass/fail summary, and discrepancies vs. handoff.
4. **Recommended Next Step**: one primary recommendation with concrete actions for approval.
