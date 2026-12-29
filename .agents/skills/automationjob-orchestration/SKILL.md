---
name: automationjob-orchestration
description: >-
  Cold-orchestrate background coding, research, or automation jobs via the local
  automationjob MCP server without burning frontier tokens while local Pi runs.
  Use when delegating isolated tasks to local agents (cinis, argus, sisyphus),
  checking detached job status/handoffs, inspecting logs or diffs, or
  cancelling/resuming runs.
---

# Automationjob Cold Orchestration

Use this exact 4-step loop so zero frontier tokens are burned while local `pi` executes:

1. **Validate first**: Call `automationjob_validate_job` with an inline `spec` (or existing `job` name/path). The target repository must be a top-level git repo with a clean working tree and non-detached `HEAD`.
2. **Submit detached**: Call `automationjob_run_job` with `detach: true` (default) and optional `notify: true`, `sentinel`, `webhook`, or `on_complete`.
3. **End the turn immediately**: Return the `job_id` and `status_path` to the user. Do **not** poll in a loop while the local worker runs.
4. **Inspect on follow-up / wake**:
   - Call `automationjob_status` to check live or finished state.
   - Call `automationjob_get_handoff` to read the compact machine-readable handoff (set `include_markdown: true` only when full prose is needed).
   - Only if needed, call `automationjob_logs`, `automationjob_diff`, `automationjob_cancel`, or `automationjob_resume_job`.

## Key Safety Rules

- Never merge a task flagged `UNSECURE` (edits outside `write_bounds`, out-of-scope path references, or branch/`HEAD` tampering).
- Check both process exit status and parsed worker status (`PASS` / `FAIL` / `BLOCKED` / `UNKNOWN`).
- Use `automationjob_list_agents` or `automationjob_health` before submitting if unsure which agent (`cinis`, `argus`, `sisyphus`) or local model endpoint is ready.
