# Delegation Baseline Notes (v0.5.1)

Prepared for roadmap Step 0.1 by reading the actual Rust source at commit `f64924d` (`automationjob` v0.5.1).

## 1. How Tasks Run

- **Entry & pre-flight (`src/runner.rs`, `run_job`)**:
  - Loads config, syncs Pi `models.json`, resolves the job directory and parses `job.json` (`job::load_job`), and resolves default/per-task agents (`resolve_task_agents`).
  - Runs `git::verify_clean_repo` (`src/git.rs`): requires a top-level git repository root, non-detached `HEAD`, and a clean working tree.
  - Resolves `base_branch` and `handoff_dir`, probes/starts the local model server (`ensure_model_ready`), allocates `<logs_dir>/YYYY/MM/DD/<job_name>/<run_number>/`, and creates `job/<job_name>` (or `job/<job_name>-run-<N>`) from `base_branch` **without** switching `HEAD`.
  - In detached mode (`detach_run` / `detach_resume`), the parent allocates the run directory, writes `status.json` with `state: "queued"`, spawns a detached child (`automationjob run ... --worker-run-dir ... --worker-run-number ...`), writes the child `pid`, and returns `JobState` immediately.
- **Setup stage (`src/runner.rs`, `execute_job`)**:
  - If `setup_cmd` is configured, runs it via `sandbox::run_powershell_cmd` with `cwd = project_dir` and temp dir `<run_log_dir>/stages/setup/tmp`.
  - If `setup_cmd` fails, no tasks execute and overall status is `SETUP_FAILED` (exit `4`).
- **Task loop (`src/runner.rs`, `execute_job`)**:
  - Tasks run sequentially in `execution_order`.
  - `base_ref`:
    - No `depends_on` → `job_branch`.
    - `depends_on` succeeded + `DependencyMode::DependentAutoMerge` → `job_branch` (dependency already merged into it).
    - `depends_on` succeeded + `DependencyMode::Separate` → dependency's `task_branch`.
    - `depends_on` did not finish cleanly → task is skipped, marked `BLOCKED`, `merge_failed = true`.
  - `git::create_task_worktree` creates a linked worktree at `<worktrees_root>/<task_name>` on branch `task/<job_slug>/<task_name>` (or `...-run-<N>` if it already exists).
  - `initial_before = git::snapshot_worktree(...)` captures branch, `head_sha`, and `changed_files` **once** before the attempt loop.
  - For each attempt `1..=max_attempts` (`max_attempts = max_retries.saturating_add(1)`):
    1. Updates `status.json` (`orchestrate::write_job_state`).
    2. Runs `sandbox::run_pi_task` in `wt_dir` with `--provider`, `--model`, `--session-dir <task_log_dir>/session`, optional `--continue`, `--append-system-prompt <AGENTS.md>`, `--tools`/`--exclude-tools`/`--extension`/`--skill`, `--mode json --print -- @<instructions> [@<feedback>]`.
    3. Parses `events.jsonl` telemetry (`telemetry::parse_events_telemetry`) and updates `status.json`.
    4. Captures `after = git::snapshot_worktree(...)` and runs `audit::audit_task(...)` comparing `after` to `initial_before` (checks `out_of_bounds_files`, `branch_tampered`, `head_tampered`, and scans `events.jsonl` for `out_of_repo_refs` and `worker_status`).
    5. Captures `git::diff_stat`.
    6. If `task.test_cmd` is set, runs it via `sandbox::run_powershell_cmd` with `cwd = wt_dir`. Note: `test_cmd` runs **after** `audit_task` and runs even if the worker failed, timed out, or was flagged `UNSECURE`.
    7. Calls `classify_failure_kinds` (`timeout`, `process_failed`, `test_failed`, `unsecure`, `worker_fail`, `blocked`).
    8. Appends `AttemptSummary` and (when `max_attempts > 1`) archives `events.jsonl`, `stderr.log`, `test_stdout.log`, and `test_stderr.log` under `attempts/attempt-<N>/`.
    9. Stops the loop immediately if `analysis.kinds.is_empty()`.
- **Post-loop**:
  - Computes `commit_diff` (if `HEAD` moved) and `diff_patch` (only if `cfg.handoff_include_patch` is `true`).
  - Calls `git::finalize_task_dependency`.
  - After all tasks, writes markdown handoff, `handoff.compact.json`, `summary.json`, final `status.json`, runs completion callbacks (`sentinel`, `webhook`, `on_complete`, `notify`), and optionally runs `model_unload_cmd` and schedules shutdown.
- **Exit codes (`src/history.rs`)**:
  - `PASS = 0`, `ERROR = 1`, `FAIL = 2`, `UNSECURE = 3`, `SETUP_FAILED = 4`.

## 2. Retry and `continue_session`

- **Precedence**:
  - `max_retries`: CLI `--max-retries` > `task.max_retries` > `job.max_retries` > `cfg.max_retries` (default `0`, meaning 1 attempt).
  - `stop_on`: CLI `--stop-on` > `task.stop_on` > `job.stop_on` > `cfg.retry_stop_on` (default empty = retry all failure kinds).
- **Stop conditions**:
  - Before writing retry feedback, `matching_stop_condition(&analysis.kinds, &stop_on)` checks whether any failure kind matches. If matched, sets `stopped_reason` and stops retrying.
  - Because `cfg.retry_stop_on` defaults to empty, security violations (`unsecure`) are retried if `max_retries > 0` unless `stop_on` / `retry_stop_on` explicitly includes `unsecure`.
- **Feedback file**:
  - Written to `attempts/attempt-<N+1>/feedback.txt` (secret-redacted).
  - Includes failure reasons, `write_bounds`, security violation instructions (when `!secure`), `git diff --stat`, `git diff` (tail 120 lines), test stdout/stderr (tail 60 lines each), last assistant message (tail 40 lines), and agent stderr (tail 30 lines).
- **`continue_session` behavior**:
  - `ctx.continue_session = loaded.continue_session.unwrap_or(true) && !opts.no_continue_session` — **enabled by default** when unset in `job.json`.
  - `can_continue = ctx.continue_session && sandbox::has_session_files(&session_dir)`.
  - In `sandbox::build_pi_spec`:
    - `continue_session == true` (with feedback): passes `--continue`, **omits** `@instructions.txt`, attaches only `@feedback.txt`.
    - `continue_session == false` (fresh retry): omits `--continue`, attaches both `@instructions.txt` and `@feedback.txt`.
  - The linked worktree is **not** reset between attempts; retries see the prior attempt's dirty working tree, and `audit_task` keeps comparing against `initial_before`.
- **`resume_job`**:
  - Creates a new run directory (reusing `job_branch` if it still exists).
  - Reuses tasks where `TaskSummary::passed_cleanly()` is `true` (unless their branch is missing when needed by dependents in `Separate` mode).
  - Re-runs remaining tasks in a **fresh worktree** with `resume_feedback.txt` and `allow_continue = false` on attempt 1.

## 3. When Task Branches Are Committed and Merged

All commit/merge logic lives in `git::finalize_task_dependency` (`src/git.rs`), called once per task after its retry loop finishes:

| Condition | Committed on `task_branch`? | Merged into `job_branch`? |
| --- | --- | --- |
| `DependencyMode::Separate` and `!has_dependents` (default for single-task / leaf tasks) | **No** (returns `None`; changes remain uncommitted in the worktree) | **No** |
| Task is not `eligible` (any failure kind remained, incl. `UNSECURE`) | **No** | **No** |
| `eligible`, `DependencyMode::Separate`, `has_dependents` | **Yes** (`git add -A && git commit`) | **No** (dependents branch from `task_branch`) |
| `eligible`, `DependencyMode::DependentAutoMerge` | **Yes** (`git add -A && git commit`) | **Yes** (`git merge --no-ff --no-edit` in temporary `<worktrees_root>/_merge` worktree; aborts cleanly on conflict) |

- If git identity (`user.name` / `user.email`) is unset, commits/merges fall back to `automationjob <automationjob@local>`.
- `project_dir`'s active `HEAD` and `base_branch` are **never** switched, committed to, or merged into by `automationjob`.

## 4. Whether `test_cmd` Runs Inside the Sandbox

- **Yes** — `test_cmd` runs via `sandbox::run_powershell_cmd` (`powershell.exe -NoProfile -ExecutionPolicy Bypass -Command <test_cmd>`, `cwd = wt_dir`), which uses the same `spawn_and_capture` path as `run_pi_task`.
- **What `spawn_and_capture` enforces**:
  - Win32 Job Object (`KILL_ON_JOB_CLOSE`, `DIE_ON_UNHANDLED_EXCEPTION`, `ACTIVE_PROCESS_LIMIT = 128`), falling back to `KILL_ON_JOB_CLOSE` only if nested job limits are rejected.
  - Timeout kill (`task_timeout`) and pipe teardown.
  - Sanitized environment: strips env vars matching `redact::is_secret_env_name` and sets `TEMP`, `TMP`, `TMPDIR` to `<task_log_dir>/tmp`.
  - Line-buffered streaming with `redact::redact_secrets` into `test_stdout.log` and `test_stderr.log`.
  - If the current process is elevated, creates a non-admin restricted token (`DISABLE_MAX_PRIVILEGE`, deny `WinBuiltinAdministratorsSid`) and spawns via `CreateProcessAsUserW`. If creating or spawning with the restricted token fails, it logs a warning to stderr and **falls back to the elevated parent token**.
- **What it does NOT enforce**:
  - When **not** elevated, processes spawn via normal `std::process::Command` with the user's full filesystem/network permissions (no OS container/AppContainer/firewall isolation).
  - `test_cmd` runs **after** `audit_task`, so file edits or out-of-repo actions performed by `test_cmd` are not audited.
  - `test_cmd` runs even when `audit_task` flagged the task `UNSECURE`.

## 5. Mismatches and Gaps vs. the Roadmap

1. **Retry default & security stop behavior (Phase 2.5)**:
   - Roadmap: retry once, **fresh** (no `--continue`), and return security violations immediately with no retry.
   - Source: `continue_session` defaults to `true` (`src/runner.rs`), and `cfg.retry_stop_on` defaults to empty (so `unsecure` is retried unless explicitly listed in `stop_on` / `retry_stop_on`).
2. **Uncommitted leaf/single-task branches (Phase 2.1, 4.1)**:
   - Roadmap: Rust commits supplied tests before the worker starts, and `apply(job_id)` merges a `PASSED` result.
   - Source: under the default `DependencyMode::Separate`, leaf/single tasks are **not** committed at all (`finalize_task_dependency` returns `None`). Their edits remain uncommitted in the linked worktree.
3. **`test_cmd` ordering & baseline failure check (Phase 2.1, 2.2)**:
   - Roadmap: run acceptance check before worker (for `lint_fix` / supplied failing test) and after worker, inside the sandbox, never trusting worker claims; protect acceptance test paths.
   - Source: no pre-worker `test_cmd`, no protected-path check, and post-worker `test_cmd` runs after `audit_task` and even on `UNSECURE` runs.
4. **Zero-test filter detection (Phase 2.2)**:
   - Roadmap: a test filter that runs zero tests counts as a failure.
   - Source: `RunResult::success()` only checks `!timed_out && exit_code == Some(0)`.
5. **`UNKNOWN` worker status treated as pass (Phase 2.4)**:
   - Source: `classify_failure_kinds` (`src/runner.rs`), `TaskSummary::passed_cleanly` (`src/history.rs`), and `task_failures` (`src/handoff.rs`) only fail on `FAIL` or `BLOCKED`; a worker exiting `0` without a `STATUS:` line passes cleanly.
6. **Non-atomic `status.json` replacement (Phase 4.3)**:
   - Confirmed: `orchestrate::write_json_atomic` (`src/orchestrate.rs:47-51`) calls `fs::remove_file(path)` before `fs::rename(&tmp, path)`, leaving a gap where `status.json` does not exist. It also uses a fixed `.tmp` sibling path.
7. **Unknown manifest/spec fields accepted silently (Phase 1.1)**:
   - Roadmap: reject unknown fields in task cards.
   - Source: `JobManifest`, `TaskSpec`, `InlineJobSpec`, and `InlineTaskSpec` do not use `#[serde(deny_unknown_fields)]`.
8. **`audit.rs` path parser gaps (Phase 6 / known limits)**:
   - `scan_events` only inspects JSON keys `path`, `file_path`, `target`, `filePath`, `cwd` and Windows drive-letter paths in `args.command` / `input.command`. Relative traversals (`..\`), UNC paths, and actions inside `test_cmd` are not checked.
9. **Non-elevated sandboxing & elevated fallback (Known limits)**:
   - Confirmed: non-elevated runs have no filesystem/network isolation, and elevated runs fall back to the elevated parent token with a warning on restricted-token failure.
10. **Documentation folder & test count**:
    - Existing project docs live in `markdowns/`, not `docs/`. This file creates `docs/delegation/` per the roadmap.
    - `cargo test` count will be confirmed in Step 0.2 (docs report 42/42).
11. **Live MCP server version check (Phase 0.2)**:
    - `serverInfo.version` comes from `env!("CARGO_PKG_VERSION")` during MCP `initialize` (`src/mcp.rs:614`). None of the 15 MCP tools return the server version directly, so confirming the live server version requires reloading the MCP server / inspecting its `initialize` response.
