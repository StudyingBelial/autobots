# Creating & Validating Jobs

Use this guide when breaking requirements into small, isolated, **named** tasks for low-context (64k-token) local `pi` agents on native Windows via `automationjob`.

## 1. Inspect Before Creating
- Inspect the target repository (structure, module directories, build/test/lint commands, conventions, entry points) and any requirements or prior handoff/inspection files.
- Never guess paths, test commands, or interfaces. Verify every path and command against the actual repository.
- Confirm the target repository:
  - Is a valid **top-level git repository root**
  - Has a **non-detached `HEAD`**
  - Has a **clean working tree**
  - Satisfies `root_sandbox_dir` if configured in `%USERPROFILE%\.automationjob\config.json`
- Run `automationjob_list_agents` or `automationjob_health` if unsure which agent or local model endpoint is ready.

## 2. Preferred Path: Inline `spec` (MCP)
Pass an inline `spec` directly to `automationjob_validate_job` and `automationjob_run_job` (or `automationjob_init_job` if you want to scaffold it on disk without running). No manual folder authoring is needed; do **not** generate `handoff.sh`, `handoff.ps1`, `execution_order.sh`, or `write_permission.txt`.

```json
{
  "name": "auth-refactor",
  "project_dir": "C:/path/to/repo",
  "agent": "cinis",
  "base_branch": "main",
  "setup_cmd": "",
  "test_cmd": "cargo test",
  "task_timeout_secs": 600,
  "max_retries": 1,
  "stop_on": ["unsecure", "blocked"],
  "continue_session": true,
  "dependency_mode": "separate",
  "tasks": [
    {
      "name": "auth-parser",
      "instructions": "...",
      "write_bounds": ["src/auth"]
    },
    {
      "name": "cli-wiring",
      "instructions": "...",
      "write_bounds": ["src/cli", "src/main.rs"],
      "depends_on": "auth-parser",
      "agent": "cinis",
      "model": "",
      "test_cmd": "cargo test --bin myapp",
      "task_timeout_secs": 600,
      "max_retries": 2
    },
    {
      "name": "security-review",
      "instructions": "...",
      "write_bounds": ["."],
      "depends_on": "cli-wiring",
      "agent": "argus",
      "test_cmd": ""
    }
  ]
}
```

### Field Rules
- `name`: job identifier matching `^[A-Za-z0-9][A-Za-z0-9._-]*$`.
- `project_dir`: required absolute Windows path to the top-level git repository root.
- `base_branch`: optional; falls back to `config.json`'s `base_branch` (default `main`).
- `handoff_dir`: optional override for automatic handoff output location.
- `setup_cmd`: optional PowerShell command run once on `project_dir` before tasks execute (if it fails, tasks are skipped and the job exits non-zero).
- `test_cmd`: optional PowerShell command run inside each task worktree after the task finishes. Setting a task's `test_cmd` to `""` disables the inherited job `test_cmd` (useful for read-only `argus` review tasks).
- `task_timeout_secs`: optional positive integer (alias: `timeout` / `timeout_secs`; default from `config.json`, `600`).
- `max_retries`: optional non-negative integer; on failure, feeds failure output, diff, and audit violations back into the next attempt.
- `stop_on`: optional array of stop conditions (e.g. `unsecure`, `blocked`, `timeout`, `test_failed`, `process_failed`, `worker_failed`, or `none`).
- `continue_session`: optional bool; when `true`, retries resume the existing `pi` session directory with `--continue`.
- `dependency_mode`:
  - `"separate"` (default): independent task worktrees branched from `job/<job_name>` (or from `depends_on` task branch).
  - `"dependent_auto_merge"`: implemented; merges each cleanly passed, `SECURE` task branch into `job/<job_name>` before dependent tasks branch off it. Failed or `UNSECURE` tasks block dependents.
- `tasks` (alias `execution_order`): required non-empty array executed in order:
  - `name`: must match `^[A-Za-z0-9][A-Za-z0-9._-]*$`, must be descriptive, **must not be purely numeric**, no duplicates.
  - `instructions` (or `instructions_file`): non-empty self-contained prompt.
  - `write_bounds`: relative paths inside `project_dir` (use `"."` only when genuinely required). Forward or backslashes allowed; no leading `/`, no drive letters, no `..`.
  - `depends_on`: optional name of an earlier task in `tasks`.
  - Per-task overrides: `agent`, `provider`, `model`, `test_cmd`, `task_timeout_secs`, `max_retries`, `stop_on`.

### Legacy On-Disk Layout (CLI Fallback)
When authoring on disk instead of inline `spec`, create `<job_dir>/job.json` (using `execution_order` instead of `tasks`) plus `<job_dir>/<task_name>/instructions.txt`. Every subdirectory containing `instructions.txt` must appear in `execution_order` (unreferenced folders fail validation).

CLI equivalents:
- `automationjob init --spec -` (or `--spec <file>`)
- `automationjob validate --spec -` (or `--job <name_or_path>`)
- `automationjob run --spec - --detach --json` (or `--job <name_or_path>`)

## 3. Execution, Isolation & Prompt Rules
- **Git branching**: `automationjob` never switches your active `HEAD` and never auto-commits. It creates `job/<job_name>` from `base_branch`, then creates a linked `git worktree` + branch `task/<job_name>/<task_name>` per task.
- **Windows sandboxing & `UNSECURE` audit**:
  - Process containment uses a Win32 Job Object (`KILL_ON_JOB_CLOSE`, `DIE_ON_UNHANDLED_EXCEPTION`, active-process cap), isolated per-task `TEMP`/`TMP`/`TMPDIR`, stripped secret environment variables, and a restricted non-admin token when `automationjob` is run elevated.
  - `allowed_roots` includes only the task worktree, `<project_dir>\.git\worktrees\<wt>`, task log dir, and isolated task temp dir (not the full `project_dir`).
  - Any edit outside `write_bounds`, out-of-scope path reference, or branch/`HEAD` change flags `UNSECURE` (and captures a `commit_diff` if `HEAD` changed). No auto-reversion occurs; never merge `UNSECURE` branches.
  - Secrets (configured `model_api_key` and common token/key/bearer patterns) are redacted before writing logs and handoffs.
- **Self-contained prompts**: Because workers are small 64k-context models, every task prompt must state:
  - Exact allowed `write_bounds` and explicitly forbid editing outside them.
  - Exact contracts/interfaces and required behavior.
  - Exact verification commands (functional checks first, then lint checks) and `BLOCKED:` stop conditions.
  - Instruction to end with `STATUS: PASS`, `STATUS: FAIL`, or `STATUS: BLOCKED`.
  - Reminder to write **no documentation, READMEs, docstrings, or explanatory comments** justifying code — only brief section-header comments highlighting major code sections (unless the task explicitly asks for docs/`.md`).
- **Model lifecycle**: Optional `model_unload_cmd` runs after a job finishes (skipped if `--no-model-start` / `no_model_start: true`). Optional `handoff_include_patch: true` adds capped diff patches to markdown handoffs.

## 4. Pre-Run Agent Selection
- `cinis`: coding tasks (`read,edit,write,powershell,grep,find,ls`)
- `argus`: research / review tasks (read-only repo + web/extensions/MCP; `edit,write,powershell,bash` excluded)
- `sisyphus`: automation tasks (`read,edit,write,powershell,grep,find,ls`)

## 5. Output Format After Submission
1. **Job ID & target**: `job_id`, `status_path`, `project_dir`, `base_branch` -> `job_branch`.
2. **Execution plan**: ordered tasks with `agent`, `write_bounds`, optional `depends_on`, retries, and `setup_cmd`/`test_cmd`.
3. **Pre-run checks**: validation result (clean repo, root, branch, `root_sandbox_dir`).
4. **End turn**: do not poll; inform the user you will inspect with `automationjob_status` / `automationjob_get_handoff` on follow-up or wake.
