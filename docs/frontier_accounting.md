# Frontier Token & Cost Accounting

`autobots` tracks delegation calls, estimated character counts, worker tokens, and optional per-model cost in `<base_dir>/frontier_metrics.jsonl`.

## What autobots measures automatically

Every `delegate`, `result`, and `apply` call appends one JSONL record:

```json
{
  "timestamp": "2026-12-31 11:30:00",
  "kind": "delegate",
  "job_id": "sample__run-1",
  "task_type": "lint_fix",
  "model": "qwen3-coder",
  "accepted": true,
  "outcome": "ACCEPTED",
  "calls": 1,
  "card_chars_est": 240,
  "response_chars_est": 148,
  "receipt_chars_est": 0,
  "worker_tokens": 0,
  "worker_input_tokens": 0,
  "worker_output_tokens": 0,
  "estimated_cost_usd": null,
  "chars_is_estimate": true
}
```

- **Character counts are estimates (`*_chars_est`, `chars_is_estimate: true`)**, not exact frontier tokenizer token counts.
- Refused `delegate` calls, `RETURNED` / `NEEDS_DECISION` results, and unapplied jobs are all included in totals and in per-accepted-change denominators in `autobots eval` / `autobots_eval`.
- `accepted_changes` counts distinct `job_id`s with an `apply` record where `accepted: true` (or falls back to `tasks_passed` when no `apply` events exist).

## Configuring per-model prices

Add a `model_prices` map to your `config.json` (USD per 1,000,000 tokens):

```json
{
  "model_prices": {
    "qwen3-coder": {
      "input_per_1m_usd": 0.0,
      "output_per_1m_usd": 0.0
    },
    "claude-sonnet": {
      "input_per_1m_usd": 3.0,
      "output_per_1m_usd": 15.0
    }
  }
}
```

When a worker run does not emit `cost_usd` directly in `events.jsonl`, autobots computes `estimated_cost_usd` from `model_prices` using input and output token counts.

## Adding frontier takeover work

autobots cannot observe frontier tokens spent reading diffs, re-implementing returned work, or debugging failures outside `delegate`/`result`/`apply`. To include that cost in `eval`, append a `kind: "takeover"` line to `<base_dir>/frontier_metrics.jsonl` from your frontier client's usage export:

```json
{
  "timestamp": "2026-12-31 11:45:00",
  "kind": "takeover",
  "job_id": "sample__run-2",
  "task_type": "lint_fix",
  "model": "claude-sonnet",
  "accepted": false,
  "outcome": "TAKEN_OVER",
  "calls": 3,
  "card_chars_est": 0,
  "response_chars_est": 12400,
  "receipt_chars_est": 0,
  "worker_tokens": 0,
  "worker_input_tokens": 4200,
  "worker_output_tokens": 900,
  "estimated_cost_usd": 0.0261,
  "chars_is_estimate": true,
  "note": "From client session usage after RETURNED delegation"
}
```

If you omit `estimated_cost_usd` and configure `model_prices` for the frontier model, `eval` estimates it from `worker_input_tokens` and `worker_output_tokens`.
