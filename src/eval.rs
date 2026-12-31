use crate::config::ModelPrice;
use crate::history::{RunSummary, TaskSummary};
use crate::telemetry::{self, FrontierMetricEvent, FrontierMetricKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

// --- grouping & filtering ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GroupBy {
    Agent,
    Model,
    AgentModel,
    All,
}

impl GroupBy {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" => Ok(Self::Agent),
            "model" => Ok(Self::Model),
            "agent-model" | "agent_model" | "agent+model" => Ok(Self::AgentModel),
            "all" | "agent-model-prompt" | "prompt" => Ok(Self::All),
            other => Err(format!(
                "Invalid --group-by '{other}'. Use 'agent', 'model', 'agent-model', or 'all'."
            )),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Model => "model",
            Self::AgentModel => "agent+model",
            Self::All => "agent+model+prompt",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EvalFilter {
    pub job: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub prompt_version: Option<String>,
    pub since: Option<String>,
    pub limit: Option<usize>,
    pub include_reused: bool,
    pub group_by: GroupBy,
}

impl Default for EvalFilter {
    fn default() -> Self {
        Self {
            job: None,
            agent: None,
            model: None,
            prompt_version: None,
            since: None,
            limit: None,
            include_reused: false,
            group_by: GroupBy::All,
        }
    }
}

// --- stats schema ---

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GroupStats {
    pub agent: String,
    pub model: String,
    pub prompt_version: String,
    pub runs: usize,
    pub tasks_total: usize,
    pub tasks_executed: usize,
    pub tasks_passed: usize,
    pub tasks_failed: usize,
    pub tasks_skipped: usize,
    pub tasks_reused: usize,
    pub first_try_passed: usize,
    pub retried_tasks: usize,
    pub total_retries: u32,
    pub unsecure_count: usize,
    pub pass_rate: f64,
    pub first_try_pass_rate: f64,
    pub secure_rate: f64,
    pub retry_rate: f64,
    pub avg_attempts: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub avg_tokens_per_task: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub total_tool_calls: u64,
    pub avg_tool_calls_per_task: f64,
    pub total_turns: u64,
    pub total_duration_ms: u64,
    pub avg_duration_secs: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FrontierMetricsSummary {
    pub total_events: usize,
    pub delegation_calls: u64,
    pub delegations_started: usize,
    pub delegations_refused_or_failed: usize,
    pub accepted_changes: usize,
    pub accepted_changes_source: String,
    pub total_card_chars_est: usize,
    pub total_response_chars_est: usize,
    pub total_receipt_chars_est: usize,
    pub total_chars_est: usize,
    pub total_worker_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_worker_cost_usd: Option<f64>,
    pub takeover_calls: u64,
    pub takeover_chars_est: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars_per_accepted_change_est: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls_per_accepted_change: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_tokens_per_accepted_change: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_accepted_change_usd: Option<f64>,
    pub estimate_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalReport {
    pub group_by: String,
    pub runs_scanned: usize,
    pub runs_matched: usize,
    pub include_reused: bool,
    pub overall: GroupStats,
    pub groups: Vec<GroupStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier: Option<FrontierMetricsSummary>,
}

#[derive(Debug, Default)]
struct Accumulator {
    agent: String,
    model: String,
    prompt_version: String,
    run_keys: BTreeSet<String>,
    tasks_total: usize,
    tasks_executed: usize,
    tasks_passed: usize,
    tasks_failed: usize,
    tasks_skipped: usize,
    tasks_reused: usize,
    first_try_passed: usize,
    retried_tasks: usize,
    total_retries: u32,
    unsecure_count: usize,
    attempts_sum: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    total_tokens: u64,
    cost_usd: Option<f64>,
    total_tool_calls: u64,
    total_turns: u64,
    total_duration_ms: u64,
}

impl Accumulator {
    fn new(agent: String, model: String, prompt_version: String) -> Self {
        Self {
            agent,
            model,
            prompt_version,
            ..Self::default()
        }
    }

    fn record_task(&mut self, run_key: &str, task: &TaskSummary, include_reused: bool) {
        self.tasks_total += 1;
        if task.reused {
            self.tasks_reused += 1;
            if !include_reused {
                return;
            }
        }
        if task.skipped {
            self.tasks_skipped += 1;
            self.tasks_failed += 1;
            self.run_keys.insert(run_key.to_string());
            if !task.security.eq_ignore_ascii_case("SECURE") {
                self.unsecure_count += 1;
            }
            return;
        }

        self.run_keys.insert(run_key.to_string());
        self.tasks_executed += 1;
        let passed = task.passed_cleanly();
        if passed {
            self.tasks_passed += 1;
            if task.attempts <= 1 {
                self.first_try_passed += 1;
            }
        } else {
            self.tasks_failed += 1;
        }
        if !task.security.eq_ignore_ascii_case("SECURE") {
            self.unsecure_count += 1;
        }
        let attempts = task.attempts.max(1);
        self.attempts_sum += u64::from(attempts);
        if attempts > 1 {
            self.retried_tasks += 1;
            self.total_retries = self.total_retries.saturating_add(attempts - 1);
        }

        self.input_tokens = self
            .input_tokens
            .saturating_add(task.telemetry.input_tokens);
        self.output_tokens = self
            .output_tokens
            .saturating_add(task.telemetry.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(task.telemetry.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(task.telemetry.cache_write_tokens);
        self.total_tokens = self
            .total_tokens
            .saturating_add(task.telemetry.total_tokens);
        if let Some(c) = task.telemetry.cost_usd {
            *self.cost_usd.get_or_insert(0.0) += c;
        }
        self.total_tool_calls = self
            .total_tool_calls
            .saturating_add(task.telemetry.tool_calls);
        self.total_turns = self.total_turns.saturating_add(task.telemetry.turns);
        let dur = if task.duration_ms > 0 {
            task.duration_ms
        } else {
            task.telemetry.duration_ms
        };
        self.total_duration_ms = self.total_duration_ms.saturating_add(dur);
    }

    fn finish(self) -> GroupStats {
        let denom = self.tasks_executed as f64;
        let safe_div = |num: f64| if denom > 0.0 { num / denom } else { 0.0 };
        let sec_denom = (self.tasks_executed + self.tasks_skipped) as f64;
        let secure_rate = if sec_denom > 0.0 {
            (sec_denom - self.unsecure_count as f64).max(0.0) / sec_denom
        } else {
            0.0
        };
        GroupStats {
            agent: self.agent,
            model: self.model,
            prompt_version: self.prompt_version,
            runs: self.run_keys.len(),
            tasks_total: self.tasks_total,
            tasks_executed: self.tasks_executed,
            tasks_passed: self.tasks_passed,
            tasks_failed: self.tasks_failed,
            tasks_skipped: self.tasks_skipped,
            tasks_reused: self.tasks_reused,
            first_try_passed: self.first_try_passed,
            retried_tasks: self.retried_tasks,
            total_retries: self.total_retries,
            unsecure_count: self.unsecure_count,
            pass_rate: safe_div(self.tasks_passed as f64),
            first_try_pass_rate: safe_div(self.first_try_passed as f64),
            secure_rate,
            retry_rate: safe_div(self.retried_tasks as f64),
            avg_attempts: safe_div(self.attempts_sum as f64),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            total_tokens: self.total_tokens,
            avg_tokens_per_task: safe_div(self.total_tokens as f64),
            cost_usd: self.cost_usd,
            total_tool_calls: self.total_tool_calls,
            avg_tool_calls_per_task: safe_div(self.total_tool_calls as f64),
            total_turns: self.total_turns,
            total_duration_ms: self.total_duration_ms,
            avg_duration_secs: safe_div(self.total_duration_ms as f64 / 1000.0),
        }
    }
}

fn task_agent<'a>(run: &'a RunSummary, task: &'a TaskSummary) -> &'a str {
    let a = task.agent_name.trim();
    if a.is_empty() {
        let ra = run.agent_name.trim();
        if ra.is_empty() {
            "(unknown)"
        } else {
            ra
        }
    } else {
        a
    }
}

fn task_model<'a>(run: &'a RunSummary, task: &'a TaskSummary) -> &'a str {
    let m = task.model_name.trim();
    if m.is_empty() {
        let rm = run.model_name.trim();
        if rm.is_empty() {
            "(unknown)"
        } else {
            rm
        }
    } else {
        m
    }
}

fn task_prompt_version<'a>(run: &'a RunSummary, task: &'a TaskSummary) -> &'a str {
    let pv = task.prompt_version.trim();
    if pv.is_empty() {
        let rpv = run.prompt_version.trim();
        if rpv.is_empty() {
            "(unversioned)"
        } else {
            rpv
        }
    } else {
        pv
    }
}

fn matches_ci(actual: &str, filter: Option<&str>) -> bool {
    match filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => actual.eq_ignore_ascii_case(f),
        None => true,
    }
}

fn matches_run_meta(run: &RunSummary, filter: &EvalFilter) -> bool {
    if !matches_ci(&run.job_name, filter.job.as_deref()) {
        return false;
    }
    if let Some(ref since) = filter.since {
        let s = since.trim();
        if !s.is_empty() && run.timestamp.as_str() < s {
            return false;
        }
    }
    true
}

fn run_key(run: &RunSummary) -> String {
    if !run.job_id.trim().is_empty() {
        format!("{}@{}", run.job_id, run.timestamp)
    } else {
        format!("{}#{}@{}", run.job_name, run.run_number, run.timestamp)
    }
}

pub fn compute_eval_report(runs: &[RunSummary], filter: &EvalFilter) -> EvalReport {
    let mut eligible_runs: Vec<&RunSummary> = runs
        .iter()
        .filter(|r| matches_run_meta(r, filter))
        .collect();
    if let Some(limit) = filter.limit {
        eligible_runs.truncate(limit);
    }

    let mut overall = Accumulator::new("*".to_string(), "*".to_string(), "*".to_string());
    let mut groups: BTreeMap<(String, String, String), Accumulator> = BTreeMap::new();
    let mut matched_run_keys: BTreeSet<String> = BTreeSet::new();

    for run in &eligible_runs {
        let rk = run_key(run);
        for task in &run.tasks {
            let ag = task_agent(run, task);
            let md = task_model(run, task);
            let pv = task_prompt_version(run, task);
            if !matches_ci(ag, filter.agent.as_deref())
                || !matches_ci(md, filter.model.as_deref())
                || !matches_ci(pv, filter.prompt_version.as_deref())
            {
                continue;
            }
            matched_run_keys.insert(rk.clone());
            overall.record_task(&rk, task, filter.include_reused);

            let key = match filter.group_by {
                GroupBy::Agent => (ag.to_string(), "*".to_string(), "*".to_string()),
                GroupBy::Model => ("*".to_string(), md.to_string(), "*".to_string()),
                GroupBy::AgentModel => (ag.to_string(), md.to_string(), "*".to_string()),
                GroupBy::All => (ag.to_string(), md.to_string(), pv.to_string()),
            };
            groups
                .entry(key.clone())
                .or_insert_with(|| Accumulator::new(key.0, key.1, key.2))
                .record_task(&rk, task, filter.include_reused);
        }
    }

    let mut finished_groups: Vec<GroupStats> =
        groups.into_values().map(Accumulator::finish).collect();
    finished_groups.sort_by(|a, b| {
        b.pass_rate
            .partial_cmp(&a.pass_rate)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.tasks_executed.cmp(&a.tasks_executed))
            .then_with(|| a.agent.cmp(&b.agent))
    });

    EvalReport {
        group_by: filter.group_by.label().to_string(),
        runs_scanned: runs.len(),
        runs_matched: matched_run_keys.len(),
        include_reused: filter.include_reused,
        overall: overall.finish(),
        groups: finished_groups,
        frontier: None,
    }
}

fn estimate_price_from_map(
    prices: &BTreeMap<String, ModelPrice>,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
) -> Option<f64> {
    let target = model.trim();
    if target.is_empty() {
        return None;
    }
    let price = prices
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(target))
        .map(|(_, v)| v)?;
    Some(
        (input_tokens as f64 / 1_000_000.0) * price.input_per_1m_usd
            + (output_tokens as f64 / 1_000_000.0) * price.output_per_1m_usd,
    )
}

pub fn compute_frontier_summary(
    events: &[FrontierMetricEvent],
    prices: &BTreeMap<String, ModelPrice>,
    passed_tasks_fallback: usize,
) -> FrontierMetricsSummary {
    let mut delegation_calls: u64 = 0;
    let mut delegations_started: usize = 0;
    let mut refused_or_failed: usize = 0;
    let mut applied_jobs: BTreeSet<String> = BTreeSet::new();
    let mut saw_apply_event = false;
    let mut card_chars: usize = 0;
    let mut response_chars: usize = 0;
    let mut receipt_chars: usize = 0;
    let mut worker_tokens_by_job: BTreeMap<String, u64> = BTreeMap::new();
    let mut worker_cost_by_job: BTreeMap<String, f64> = BTreeMap::new();
    let mut anonymous_worker_tokens: u64 = 0;
    let mut anonymous_worker_cost: Option<f64> = None;
    let mut takeover_calls: u64 = 0;
    let mut takeover_chars: usize = 0;
    let mut takeover_cost: Option<f64> = None;
    let mut failed_job_ids: BTreeSet<String> = BTreeSet::new();

    for ev in events {
        let ev_cost = ev.estimated_cost_usd.or_else(|| {
            estimate_price_from_map(
                prices,
                &ev.model,
                ev.worker_input_tokens,
                ev.worker_output_tokens,
            )
        });
        match ev.kind {
            FrontierMetricKind::Delegate => {
                delegation_calls = delegation_calls.saturating_add(ev.calls);
                delegations_started += 1;
                card_chars = card_chars.saturating_add(ev.card_chars_est);
                response_chars = response_chars.saturating_add(ev.response_chars_est);
                receipt_chars = receipt_chars.saturating_add(ev.receipt_chars_est);
                if !ev.accepted {
                    refused_or_failed += 1;
                }
            }
            FrontierMetricKind::Result => {
                delegation_calls = delegation_calls.saturating_add(ev.calls);
                response_chars = response_chars.saturating_add(ev.response_chars_est);
                receipt_chars = receipt_chars.saturating_add(ev.receipt_chars_est);
                if let Some(ref outcome) = ev.outcome {
                    if matches!(outcome.as_str(), "RETURNED" | "NEEDS_DECISION") {
                        if let Some(ref jid) = ev.job_id {
                            failed_job_ids.insert(jid.to_ascii_lowercase());
                        } else {
                            refused_or_failed += 1;
                        }
                    }
                }
            }
            FrontierMetricKind::Apply => {
                saw_apply_event = true;
                delegation_calls = delegation_calls.saturating_add(ev.calls);
                response_chars = response_chars.saturating_add(ev.response_chars_est);
                if ev.accepted {
                    if let Some(ref jid) = ev.job_id {
                        applied_jobs.insert(jid.to_ascii_lowercase());
                    }
                }
            }
            FrontierMetricKind::Takeover => {
                takeover_calls = takeover_calls.saturating_add(ev.calls);
                takeover_chars = takeover_chars
                    .saturating_add(ev.card_chars_est)
                    .saturating_add(ev.response_chars_est)
                    .saturating_add(ev.receipt_chars_est);
                if let Some(c) = ev_cost {
                    *takeover_cost.get_or_insert(0.0) += c;
                }
            }
        }

        if ev.kind != FrontierMetricKind::Takeover && ev.worker_tokens > 0 {
            if let Some(ref jid) = ev.job_id {
                let key = jid.to_ascii_lowercase();
                let entry = worker_tokens_by_job.entry(key).or_insert(0);
                *entry = (*entry).max(ev.worker_tokens);
            } else {
                anonymous_worker_tokens = anonymous_worker_tokens.saturating_add(ev.worker_tokens);
            }
        }
        if ev.kind != FrontierMetricKind::Takeover {
            if let Some(c) = ev_cost {
                if let Some(ref jid) = ev.job_id {
                    let key = jid.to_ascii_lowercase();
                    let entry = worker_cost_by_job.entry(key).or_insert(0.0);
                    if c > *entry {
                        *entry = c;
                    }
                } else {
                    *anonymous_worker_cost.get_or_insert(0.0) += c;
                }
            }
        }
    }

    refused_or_failed += failed_job_ids.len();

    let total_worker_tokens = worker_tokens_by_job
        .values()
        .copied()
        .sum::<u64>()
        .saturating_add(anonymous_worker_tokens);
    let total_worker_cost_usd = if !worker_cost_by_job.is_empty() || anonymous_worker_cost.is_some()
    {
        Some(worker_cost_by_job.values().sum::<f64>() + anonymous_worker_cost.unwrap_or(0.0))
    } else {
        None
    };

    let (accepted_changes, accepted_changes_source) = if saw_apply_event || !applied_jobs.is_empty()
    {
        (applied_jobs.len(), "applied".to_string())
    } else {
        (passed_tasks_fallback, "passed_tasks".to_string())
    };

    let total_chars_est = card_chars
        .saturating_add(response_chars)
        .saturating_add(receipt_chars);
    let all_chars_est = total_chars_est.saturating_add(takeover_chars);
    let all_calls = delegation_calls.saturating_add(takeover_calls);
    let all_cost = match (total_worker_cost_usd, takeover_cost) {
        (Some(a), Some(b)) => Some(a + b),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let denom = (accepted_changes > 0).then_some(accepted_changes as f64);

    FrontierMetricsSummary {
        total_events: events.len(),
        delegation_calls,
        delegations_started,
        delegations_refused_or_failed: refused_or_failed,
        accepted_changes,
        accepted_changes_source,
        total_card_chars_est: card_chars,
        total_response_chars_est: response_chars,
        total_receipt_chars_est: receipt_chars,
        total_chars_est,
        total_worker_tokens,
        total_worker_cost_usd,
        takeover_calls,
        takeover_chars_est: takeover_chars,
        takeover_cost_usd: takeover_cost,
        chars_per_accepted_change_est: denom.map(|d| all_chars_est as f64 / d),
        calls_per_accepted_change: denom.map(|d| all_calls as f64 / d),
        worker_tokens_per_accepted_change: denom.map(|d| total_worker_tokens as f64 / d),
        cost_per_accepted_change_usd: denom.and_then(|d| all_cost.map(|c| c / d)),
        estimate_note: "Character counts are estimates (not exact tokenizer tokens). Add frontier takeover usage as kind='takeover' rows in frontier_metrics.jsonl (see docs/frontier_accounting.md).".to_string(),
    }
}

pub fn compute_eval_report_with_frontier(
    runs: &[RunSummary],
    filter: &EvalFilter,
    events: &[FrontierMetricEvent],
    prices: &BTreeMap<String, ModelPrice>,
) -> EvalReport {
    let mut report = compute_eval_report(runs, filter);
    // Include fallback worker cost from RunSummary when events don't carry cost.
    let mut summary = compute_frontier_summary(events, prices, report.overall.tasks_passed);
    if summary.total_worker_cost_usd.is_none() && !prices.is_empty() {
        let mut run_cost = 0.0;
        let mut saw_any = false;
        for run in runs {
            for t in &run.tasks {
                if t.reused && !filter.include_reused {
                    continue;
                }
                if let Some(c) = t.telemetry.cost_usd.or_else(|| {
                    estimate_price_from_map(
                        prices,
                        task_model(run, t),
                        t.telemetry.input_tokens,
                        t.telemetry.output_tokens,
                    )
                }) {
                    run_cost += c;
                    saw_any = true;
                }
            }
        }
        if saw_any {
            summary.total_worker_cost_usd = Some(run_cost);
            if summary.accepted_changes > 0 {
                let total_cost = run_cost + summary.takeover_cost_usd.unwrap_or(0.0);
                summary.cost_per_accepted_change_usd =
                    Some(total_cost / summary.accepted_changes as f64);
            }
        }
    }
    report.frontier = Some(summary);
    report
}

// --- compare ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricDelta {
    pub metric: String,
    pub a: f64,
    pub b: f64,
    pub delta: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSide {
    pub status: String,
    pub agent: String,
    pub model: String,
    pub attempts: u32,
    pub security: String,
    pub tokens: u64,
    pub tool_calls: u64,
    pub duration_ms: u64,
    pub reused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskComparison {
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a: Option<TaskSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<TaskSide>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareReport {
    pub mode: String, // "runs" | "cohorts"
    pub label_a: String,
    pub label_b: String,
    pub stats_a: GroupStats,
    pub stats_b: GroupStats,
    pub deltas: Vec<MetricDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_diffs: Vec<TaskComparison>,
}

fn make_delta(metric: &str, a: f64, b: f64) -> MetricDelta {
    MetricDelta {
        metric: metric.to_string(),
        a,
        b,
        delta: b - a,
    }
}

fn build_deltas(a: &GroupStats, b: &GroupStats) -> Vec<MetricDelta> {
    vec![
        make_delta("pass_rate", a.pass_rate, b.pass_rate),
        make_delta(
            "first_try_pass_rate",
            a.first_try_pass_rate,
            b.first_try_pass_rate,
        ),
        make_delta("secure_rate", a.secure_rate, b.secure_rate),
        make_delta("retry_rate", a.retry_rate, b.retry_rate),
        make_delta("avg_attempts", a.avg_attempts, b.avg_attempts),
        make_delta("total_tokens", a.total_tokens as f64, b.total_tokens as f64),
        make_delta(
            "avg_tokens_per_task",
            a.avg_tokens_per_task,
            b.avg_tokens_per_task,
        ),
        make_delta(
            "total_tool_calls",
            a.total_tool_calls as f64,
            b.total_tool_calls as f64,
        ),
        make_delta("total_turns", a.total_turns as f64, b.total_turns as f64),
        make_delta(
            "total_duration_ms",
            a.total_duration_ms as f64,
            b.total_duration_ms as f64,
        ),
        make_delta(
            "avg_duration_secs",
            a.avg_duration_secs,
            b.avg_duration_secs,
        ),
    ]
}

fn task_side_from(run: &RunSummary, t: &TaskSummary) -> TaskSide {
    let status = if t.skipped {
        "SKIPPED"
    } else if t.passed_cleanly() {
        "PASS"
    } else {
        "FAIL"
    };
    TaskSide {
        status: status.to_string(),
        agent: task_agent(run, t).to_string(),
        model: task_model(run, t).to_string(),
        attempts: t.attempts,
        security: t.security.clone(),
        tokens: t.telemetry.total_tokens,
        tool_calls: t.telemetry.tool_calls,
        duration_ms: if t.duration_ms > 0 {
            t.duration_ms
        } else {
            t.telemetry.duration_ms
        },
        reused: t.reused,
    }
}

pub fn compare_runs(a: &RunSummary, b: &RunSummary, include_reused: bool) -> CompareReport {
    let label_a = if !a.job_id.trim().is_empty() {
        a.job_id.clone()
    } else {
        format!("{}__run-{}", a.job_name, a.run_number)
    };
    let label_b = if !b.job_id.trim().is_empty() {
        b.job_id.clone()
    } else {
        format!("{}__run-{}", b.job_name, b.run_number)
    };

    let stats_a = single_run_stats(a, include_reused);
    let stats_b = single_run_stats(b, include_reused);

    let mut names = BTreeSet::new();
    let map_a: BTreeMap<&str, &TaskSummary> =
        a.tasks.iter().map(|t| (t.name.as_str(), t)).collect();
    let map_b: BTreeMap<&str, &TaskSummary> =
        b.tasks.iter().map(|t| (t.name.as_str(), t)).collect();
    for k in map_a.keys().chain(map_b.keys()) {
        names.insert(*k);
    }

    let task_diffs = names
        .into_iter()
        .map(|name| TaskComparison {
            task: name.to_string(),
            a: map_a.get(name).map(|t| task_side_from(a, t)),
            b: map_b.get(name).map(|t| task_side_from(b, t)),
        })
        .collect();

    let deltas = build_deltas(&stats_a, &stats_b);
    CompareReport {
        mode: "runs".to_string(),
        label_a,
        label_b,
        stats_a,
        stats_b,
        deltas,
        task_diffs,
    }
}

fn single_run_stats(run: &RunSummary, include_reused: bool) -> GroupStats {
    let mut acc = Accumulator::new(
        run.agent_name.clone(),
        run.model_name.clone(),
        run.prompt_version.clone(),
    );
    let rk = run_key(run);
    for t in &run.tasks {
        acc.record_task(&rk, t, include_reused);
    }
    acc.finish()
}

pub fn compare_cohorts(
    runs: &[RunSummary],
    label_a: &str,
    filter_a: &EvalFilter,
    label_b: &str,
    filter_b: &EvalFilter,
) -> CompareReport {
    let rep_a = compute_eval_report(runs, filter_a);
    let rep_b = compute_eval_report(runs, filter_b);
    let deltas = build_deltas(&rep_a.overall, &rep_b.overall);
    CompareReport {
        mode: "cohorts".to_string(),
        label_a: label_a.to_string(),
        label_b: label_b.to_string(),
        stats_a: rep_a.overall,
        stats_b: rep_b.overall,
        deltas,
        task_diffs: Vec::new(),
    }
}

pub fn resolve_run_selector(runs: &[RunSummary], selector: &str) -> Option<RunSummary> {
    let trimmed = selector.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }

    // Direct path to summary.json or run directory.
    let p = Path::new(trimmed);
    if p.is_file() {
        if let Ok(raw) = fs::read_to_string(p) {
            if let Ok(s) = serde_json::from_str::<RunSummary>(&raw) {
                return Some(s);
            }
        }
    } else if p.is_dir() && p.join("summary.json").is_file() {
        if let Ok(raw) = fs::read_to_string(p.join("summary.json")) {
            if let Ok(s) = serde_json::from_str::<RunSummary>(&raw) {
                return Some(s);
            }
        }
    }

    // Exact job_id match (e.g. demo__run-2).
    if let Some(found) = runs.iter().find(|r| r.job_id.eq_ignore_ascii_case(trimmed)) {
        return Some(found.clone());
    }

    // <job>:<run> or <job>__run-<run> syntax.
    if let Some((job, run_str)) = trimmed
        .rsplit_once("__run-")
        .or_else(|| trimmed.rsplit_once(':'))
    {
        if let Ok(rn) = run_str.parse::<u32>() {
            if let Some(found) = runs
                .iter()
                .find(|r| r.job_name.eq_ignore_ascii_case(job) && r.run_number == rn)
            {
                return Some(found.clone());
            }
        }
    }

    // 1-based history index (e.g. "1" or "#1").
    let idx_str = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if let Ok(idx) = idx_str.parse::<usize>() {
        if idx >= 1 && idx <= runs.len() {
            return Some(runs[idx - 1].clone());
        }
    }

    None
}

// --- rendering ---

fn pct(v: f64) -> String {
    format!("{:.1}%", v * 100.0)
}

fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_len.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

pub fn print_eval_report(report: &EvalReport) {
    println!("=== AGENT EVAL / STATS (group by: {}) ===", report.group_by);
    println!(
        "Runs: {}/{} matched | Include reused: {}",
        report.runs_matched, report.runs_scanned, report.include_reused
    );
    if report.overall.tasks_total == 0 {
        println!("No matching task records found.");
        return;
    }

    let o = &report.overall;
    println!(
        "Overall: {}/{} passed ({}) | 1st-try {} | secure {} | avg tries {:.2} | retries {} | tokens {} ({:.0}/task) | tools {} | turns {} | dur {}",
        o.tasks_passed,
        o.tasks_executed,
        pct(o.pass_rate),
        pct(o.first_try_pass_rate),
        pct(o.secure_rate),
        o.avg_attempts,
        o.total_retries,
        telemetry::format_tokens_compact(o.total_tokens),
        o.avg_tokens_per_task,
        o.total_tool_calls,
        o.total_turns,
        telemetry::format_duration_ms(o.total_duration_ms)
    );

    println!(
        "\n{:<12} {:<20} {:<18} {:<5} {:<7} {:<7} {:<7} {:<7} {:<7} {:<9} {:<7} {}",
        "Agent",
        "Model",
        "Prompt",
        "Runs",
        "Tasks",
        "Pass%",
        "1st%",
        "Sec%",
        "Retry",
        "Tokens",
        "Tools",
        "AvgDur"
    );
    println!("{}", "-".repeat(124));
    for g in &report.groups {
        println!(
            "{:<12} {:<20} {:<18} {:<5} {:<7} {:<7} {:<7} {:<7} {:<7} {:<9} {:<7} {}",
            truncate_str(&g.agent, 12),
            truncate_str(&g.model, 20),
            truncate_str(&g.prompt_version, 18),
            g.runs,
            format!("{}/{}", g.tasks_passed, g.tasks_executed),
            pct(g.pass_rate),
            pct(g.first_try_pass_rate),
            pct(g.secure_rate),
            format!("{:.0}%", g.retry_rate * 100.0),
            telemetry::format_tokens_compact(g.total_tokens),
            g.total_tool_calls,
            format!("{:.1}s", g.avg_duration_secs)
        );
    }

    if let Some(ref f) = report.frontier {
        println!(
            "\n--- Frontier Delegation Cost (est. chars; includes failed/refused/takeover) ---"
        );
        println!(
            "Calls: {} delegation + {} takeover | Delegations: {} started, {} refused/failed | Accepted: {} ({})",
            f.delegation_calls,
            f.takeover_calls,
            f.delegations_started,
            f.delegations_refused_or_failed,
            f.accepted_changes,
            f.accepted_changes_source
        );
        println!(
            "Size (est. chars): {} total (card {}, response {}, receipt {}, takeover {}) | Worker tokens: {}",
            f.total_chars_est + f.takeover_chars_est,
            f.total_card_chars_est,
            f.total_response_chars_est,
            f.total_receipt_chars_est,
            f.takeover_chars_est,
            telemetry::format_tokens_compact(f.total_worker_tokens)
        );
        let per_acc_chars = f
            .chars_per_accepted_change_est
            .map(|v| format!("{v:.0} est. chars"))
            .unwrap_or_else(|| "n/a".to_string());
        let per_acc_calls = f
            .calls_per_accepted_change
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "n/a".to_string());
        let per_acc_cost = f
            .cost_per_accepted_change_usd
            .map(|v| format!("${v:.4}"))
            .unwrap_or_else(|| "n/a".to_string());
        println!("Per accepted change: {per_acc_chars} | {per_acc_calls} calls | {per_acc_cost}");
        println!("Note: {}", f.estimate_note);
    }
}

fn fmt_metric_value(metric: &str, v: f64) -> String {
    match metric {
        "pass_rate" | "first_try_pass_rate" | "secure_rate" | "retry_rate" => pct(v),
        "avg_attempts" => format!("{v:.2}"),
        "total_tokens" | "total_tool_calls" | "total_turns" => format!("{v:.0}"),
        "avg_tokens_per_task" => format!("{v:.0}"),
        "total_duration_ms" => telemetry::format_duration_ms(v.max(0.0) as u64),
        "avg_duration_secs" => format!("{v:.1}s"),
        _ => format!("{v:.2}"),
    }
}

fn fmt_metric_delta(metric: &str, d: f64) -> String {
    let sign = if d > 0.0 { "+" } else { "" };
    match metric {
        "pass_rate" | "first_try_pass_rate" | "secure_rate" | "retry_rate" => {
            format!("{sign}{:.1}pp", d * 100.0)
        }
        "avg_attempts" => format!("{sign}{d:.2}"),
        "total_tokens" | "avg_tokens_per_task" | "total_tool_calls" | "total_turns" => {
            format!("{sign}{d:.0}")
        }
        "total_duration_ms" => {
            let secs = d / 1000.0;
            format!("{sign}{secs:.1}s")
        }
        "avg_duration_secs" => format!("{sign}{d:.1}s"),
        _ => format!("{sign}{d:.2}"),
    }
}

pub fn print_compare_report(report: &CompareReport) {
    println!("=== COMPARE ({}) ===", report.mode);
    println!(
        "A: {} ({} run(s), {} task(s))",
        report.label_a, report.stats_a.runs, report.stats_a.tasks_executed
    );
    println!(
        "B: {} ({} run(s), {} task(s))",
        report.label_b, report.stats_b.runs, report.stats_b.tasks_executed
    );
    println!(
        "\n{:<22} {:>14} {:>14} {:>14}",
        "Metric", "A", "B", "Delta (B-A)"
    );
    println!("{}", "-".repeat(68));
    for d in &report.deltas {
        println!(
            "{:<22} {:>14} {:>14} {:>14}",
            d.metric,
            fmt_metric_value(&d.metric, d.a),
            fmt_metric_value(&d.metric, d.b),
            fmt_metric_delta(&d.metric, d.delta)
        );
    }

    if !report.task_diffs.is_empty() {
        println!("\n{:<18} {:<24} {:<24}", "Task", "A", "B");
        println!("{}", "-".repeat(70));
        for td in &report.task_diffs {
            let fmt_side = |s: &Option<TaskSide>| match s {
                Some(x) => format!(
                    "{} ({}t, {} tok, {})",
                    x.status,
                    x.attempts,
                    telemetry::format_tokens_compact(x.tokens),
                    telemetry::format_duration_ms(x.duration_ms)
                ),
                None => "-".to_string(),
            };
            println!(
                "{:<18} {:<24} {:<24}",
                truncate_str(&td.task, 18),
                fmt_side(&td.a),
                fmt_side(&td.b)
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::Telemetry;

    fn sample_task(
        name: &str,
        agent: &str,
        model: &str,
        pv: &str,
        passed: bool,
        attempts: u32,
        secure: bool,
        reused: bool,
        tokens: u64,
        tools: u64,
        dur_ms: u64,
    ) -> TaskSummary {
        TaskSummary {
            name: name.to_string(),
            agent_name: agent.to_string(),
            model_name: model.to_string(),
            prompt_version: pv.to_string(),
            process: if passed {
                "exit 0 (1s)".to_string()
            } else {
                "exit 1 (1s)".to_string()
            },
            process_ok: passed,
            worker_status: if passed {
                "PASS".to_string()
            } else {
                "FAIL".to_string()
            },
            security: if secure {
                "SECURE".to_string()
            } else {
                "UNSECURE".to_string()
            },
            test_result: "exit 0 (1s)".to_string(),
            branch: format!("task/j/{name}"),
            base_ref: "job/j".to_string(),
            attempts,
            retried: attempts > 1,
            duration_ms: dur_ms,
            telemetry: Telemetry {
                input_tokens: tokens / 2,
                output_tokens: tokens - tokens / 2,
                total_tokens: tokens,
                tool_calls: tools,
                turns: 2,
                duration_ms: dur_ms,
                duration_secs: dur_ms / 1000,
                ..Telemetry::default()
            },
            attempt_history: Vec::new(),
            stopped_reason: None,
            merge_failed: false,
            merge_note: None,
            skipped: false,
            reused,
            reused_from_run: reused.then_some(1),
        }
    }

    fn sample_run(job: &str, run_no: u32, ts: &str, tasks: Vec<TaskSummary>) -> RunSummary {
        RunSummary {
            job_id: format!("{job}__run-{run_no}"),
            job_name: job.to_string(),
            job_dir: String::new(),
            run_number: run_no,
            timestamp: ts.to_string(),
            agent_name: "cinis".to_string(),
            model_name: "m1".to_string(),
            prompt_version: "fnv1a:aaa".to_string(),
            project_dir: String::new(),
            base_branch: "main".to_string(),
            job_branch: "job/j".to_string(),
            dependency_mode: "Separate".to_string(),
            handoff_dir: String::new(),
            resumed_from_run: None,
            resumed_from_log_dir: None,
            total_retries: 0,
            duration_ms: 0,
            telemetry: Telemetry::default(),
            overall_status: "PASS".to_string(),
            exit_code: 0,
            security: "SECURE".to_string(),
            task_failures: 0,
            test_failures: 0,
            merge_failures: 0,
            setup_failed: false,
            root_sandbox_dir: String::new(),
            log_dir: String::new(),
            handoff_path: String::new(),
            compact_handoff_path: String::new(),
            tasks,
        }
    }

    #[test]
    fn eval_groups_and_excludes_reused_by_default() {
        let runs = vec![
            sample_run(
                "demo",
                2,
                "2026-12-29 12:00:00",
                vec![
                    sample_task(
                        "t1", "cinis", "m1", "fnv1a:v2", true, 1, true, false, 1000, 3, 2000,
                    ),
                    sample_task(
                        "t2", "cinis", "m1", "fnv1a:v2", true, 2, true, true, 5000, 9, 9000,
                    ),
                ],
            ),
            sample_run(
                "demo",
                1,
                "2026-12-28 12:00:00",
                vec![
                    sample_task(
                        "t1", "cinis", "m1", "fnv1a:v1", false, 2, false, false, 2000, 5, 4000,
                    ),
                    sample_task(
                        "t2", "argus", "m2", "fnv1a:r1", true, 1, true, false, 800, 2, 1500,
                    ),
                ],
            ),
        ];

        let rep = compute_eval_report(&runs, &EvalFilter::default());
        assert_eq!(rep.groups.len(), 3);
        assert_eq!(rep.overall.tasks_executed, 3);
        assert_eq!(rep.overall.tasks_reused, 1);
        assert_eq!(rep.overall.tasks_passed, 2);
        assert_eq!(rep.overall.total_tokens, 3800);
        assert_eq!(rep.overall.unsecure_count, 1);

        let with_reused = compute_eval_report(
            &runs,
            &EvalFilter {
                include_reused: true,
                group_by: GroupBy::Agent,
                ..EvalFilter::default()
            },
        );
        assert_eq!(with_reused.groups.len(), 2);
        assert_eq!(with_reused.overall.tasks_executed, 4);
    }

    #[test]
    fn compare_runs_and_cohorts_compute_deltas() {
        let r1 = sample_run(
            "demo",
            1,
            "2026-12-28 10:00:00",
            vec![sample_task(
                "t1", "cinis", "m1", "fnv1a:v1", false, 2, true, false, 2000, 6, 4000,
            )],
        );
        let r2 = sample_run(
            "demo",
            2,
            "2026-12-29 10:00:00",
            vec![sample_task(
                "t1", "cinis", "m1", "fnv1a:v2", true, 1, true, false, 1000, 3, 2000,
            )],
        );

        let cmp = compare_runs(&r1, &r2, false);
        assert_eq!(cmp.mode, "runs");
        assert_eq!(cmp.task_diffs.len(), 1);
        let pr = cmp.deltas.iter().find(|d| d.metric == "pass_rate").unwrap();
        assert!((pr.delta - 1.0).abs() < 1e-6);
        let tok = cmp
            .deltas
            .iter()
            .find(|d| d.metric == "total_tokens")
            .unwrap();
        assert!((tok.delta - (-1000.0)).abs() < 1e-6);

        let runs = vec![r2.clone(), r1.clone()];
        assert!(resolve_run_selector(&runs, "demo__run-1").is_some());
        assert!(resolve_run_selector(&runs, "demo:2").is_some());
        assert!(resolve_run_selector(&runs, "#1").is_some());

        let fa = EvalFilter {
            prompt_version: Some("fnv1a:v1".to_string()),
            ..EvalFilter::default()
        };
        let fb = EvalFilter {
            prompt_version: Some("fnv1a:v2".to_string()),
            ..EvalFilter::default()
        };
        let coh = compare_cohorts(&runs, "v1", &fa, "v2", &fb);
        assert_eq!(coh.mode, "cohorts");
        assert_eq!(coh.stats_a.tasks_passed, 0);
        assert_eq!(coh.stats_b.tasks_passed, 1);
    }

    #[test]
    fn frontier_summary_counts_failed_refused_and_takeover_per_accepted_change() {
        let mut prices = BTreeMap::new();
        prices.insert(
            "local-coder".to_string(),
            ModelPrice {
                input_per_1m_usd: 1.0,
                output_per_1m_usd: 2.0,
            },
        );
        prices.insert(
            "frontier".to_string(),
            ModelPrice {
                input_per_1m_usd: 3.0,
                output_per_1m_usd: 15.0,
            },
        );

        let events = vec![
            // Refused delegation (no job_id)
            FrontierMetricEvent {
                timestamp: "2026-12-31 10:00:00".to_string(),
                kind: FrontierMetricKind::Delegate,
                job_id: None,
                task_type: "lint_fix".to_string(),
                model: "local-coder".to_string(),
                accepted: false,
                outcome: Some("REFUSED".to_string()),
                calls: 1,
                card_chars_est: 200,
                response_chars_est: 100,
                receipt_chars_est: 0,
                worker_tokens: 0,
                worker_input_tokens: 0,
                worker_output_tokens: 0,
                estimated_cost_usd: None,
                chars_is_estimate: true,
                note: None,
            },
            // Accepted delegation that passed and was applied
            FrontierMetricEvent {
                timestamp: "2026-12-31 10:01:00".to_string(),
                kind: FrontierMetricKind::Delegate,
                job_id: Some("j__run-1".to_string()),
                task_type: "lint_fix".to_string(),
                model: "local-coder".to_string(),
                accepted: true,
                outcome: Some("ACCEPTED".to_string()),
                calls: 1,
                card_chars_est: 300,
                response_chars_est: 120,
                receipt_chars_est: 0,
                worker_tokens: 0,
                worker_input_tokens: 0,
                worker_output_tokens: 0,
                estimated_cost_usd: None,
                chars_is_estimate: true,
                note: None,
            },
            FrontierMetricEvent {
                timestamp: "2026-12-31 10:02:00".to_string(),
                kind: FrontierMetricKind::Result,
                job_id: Some("j__run-1".to_string()),
                task_type: "lint_fix".to_string(),
                model: "local-coder".to_string(),
                accepted: true,
                outcome: Some("PASSED".to_string()),
                calls: 1,
                card_chars_est: 0,
                response_chars_est: 150,
                receipt_chars_est: 80,
                worker_tokens: 1_500_000,
                worker_input_tokens: 1_000_000,
                worker_output_tokens: 500_000,
                estimated_cost_usd: None, // estimated from prices: 1.0 + 1.0 = 2.0
                chars_is_estimate: true,
                note: None,
            },
            FrontierMetricEvent {
                timestamp: "2026-12-31 10:03:00".to_string(),
                kind: FrontierMetricKind::Apply,
                job_id: Some("j__run-1".to_string()),
                task_type: "lint_fix".to_string(),
                model: "local-coder".to_string(),
                accepted: true,
                outcome: Some("APPLIED".to_string()),
                calls: 1,
                card_chars_est: 0,
                response_chars_est: 90,
                receipt_chars_est: 0,
                worker_tokens: 0,
                worker_input_tokens: 0,
                worker_output_tokens: 0,
                estimated_cost_usd: None,
                chars_is_estimate: true,
                note: None,
            },
            // Failed delegation that required takeover
            FrontierMetricEvent {
                timestamp: "2026-12-31 10:04:00".to_string(),
                kind: FrontierMetricKind::Result,
                job_id: Some("j__run-2".to_string()),
                task_type: "pattern_edit".to_string(),
                model: "local-coder".to_string(),
                accepted: false,
                outcome: Some("RETURNED".to_string()),
                calls: 1,
                card_chars_est: 0,
                response_chars_est: 200,
                receipt_chars_est: 160,
                worker_tokens: 500_000,
                worker_input_tokens: 400_000,
                worker_output_tokens: 100_000,
                estimated_cost_usd: None, // 0.4 + 0.2 = 0.6
                chars_is_estimate: true,
                note: None,
            },
            FrontierMetricEvent {
                timestamp: "2026-12-31 10:05:00".to_string(),
                kind: FrontierMetricKind::Takeover,
                job_id: Some("j__run-2".to_string()),
                task_type: "pattern_edit".to_string(),
                model: "frontier".to_string(),
                accepted: false,
                outcome: Some("TAKEN_OVER".to_string()),
                calls: 2,
                card_chars_est: 0,
                response_chars_est: 1000,
                receipt_chars_est: 0,
                worker_tokens: 0,
                worker_input_tokens: 1_000_000,
                worker_output_tokens: 0,
                estimated_cost_usd: None, // 3.0
                chars_is_estimate: true,
                note: None,
            },
        ];

        let summary = compute_frontier_summary(&events, &prices, 0);
        assert_eq!(summary.delegation_calls, 5);
        assert_eq!(summary.takeover_calls, 2);
        assert_eq!(summary.delegations_started, 2);
        assert_eq!(summary.delegations_refused_or_failed, 2); // 1 refused + 1 RETURNED
        assert_eq!(summary.accepted_changes, 1);
        assert_eq!(summary.accepted_changes_source, "applied");
        assert_eq!(summary.total_card_chars_est, 500);
        assert_eq!(summary.total_response_chars_est, 660);
        assert_eq!(summary.total_receipt_chars_est, 240);
        assert_eq!(summary.takeover_chars_est, 1000);
        assert_eq!(summary.chars_per_accepted_change_est, Some(2400.0));
        assert_eq!(summary.calls_per_accepted_change, Some(7.0));
        assert_eq!(summary.total_worker_tokens, 2_000_000);
        assert!((summary.total_worker_cost_usd.unwrap() - 2.6).abs() < 1e-6);
        assert!((summary.takeover_cost_usd.unwrap() - 3.0).abs() < 1e-6);
        assert!((summary.cost_per_accepted_change_usd.unwrap() - 5.6).abs() < 1e-6);
        assert!(summary.estimate_note.contains("estimates"));
    }
}
