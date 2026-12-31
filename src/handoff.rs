use crate::audit::TaskAudit;
use crate::config::DependencyMode;
use crate::git::strip_win_prefix;
use crate::history::{
    compute_overall_status, exit_code_for_status, make_job_id, write_run_summary, AttemptSummary,
    RunSummary, TaskSummary,
};
use crate::sandbox::RunResult;
use crate::telemetry::{self, Telemetry};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

// --- delegation outcome & machine-only receipt (step 2.4) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DelegationOutcome {
    #[serde(rename = "PASSED")]
    Passed,
    #[serde(rename = "RETURNED")]
    Returned,
    #[serde(rename = "NEEDS_DECISION")]
    NeedsDecision,
}

impl DelegationOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Passed => "PASSED",
            Self::Returned => "RETURNED",
            Self::NeedsDecision => "NEEDS_DECISION",
        }
    }
}

pub struct ReceiptInput<'a> {
    pub outcome: DelegationOutcome,
    pub file_count: usize,
    pub tests_passed: Option<u64>,
    pub tests_total: Option<u64>,
    pub public_api_note: &'a str,
    pub review_level: &'a str,
    pub reasons: &'a [String],
    pub unverified_checks: &'a [&'a str],
    pub branch: Option<&'a str>,
}

fn sanitize_single_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_string()
}

pub const DEFAULT_MAX_RECEIPT_CHARS: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NextStep {
    Rescope,
    Escalate,
    TakeOver,
}

impl NextStep {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rescope => "rescope",
            Self::Escalate => "escalate",
            Self::TakeOver => "take_over",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureReceiptInfo {
    pub reason_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_assertion: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_touched: Vec<String>,
    pub next_step: NextStep,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_diff_path: Option<String>,
}

pub fn recommend_next_step(reason_code: &str, outcome: DelegationOutcome) -> NextStep {
    if outcome == DelegationOutcome::NeedsDecision {
        return NextStep::Rescope;
    }
    match reason_code {
        "security_violation" => NextStep::TakeOver,
        "precheck_refused"
        | "worker_blocked"
        | "needs_scope_expansion"
        | "zero_tests"
        | "missing_test_case" => NextStep::Rescope,
        "acceptance_test_failed"
        | "timeout"
        | "missing_status"
        | "arch_violation"
        | "worker_process_error" => NextStep::Escalate,
        _ => NextStep::TakeOver,
    }
}

pub fn extract_failing_assertion(stdout: &str, stderr: &str) -> Option<String> {
    let patterns = [
        "assertion `left == right` failed",
        "assertion failed",
        "assertionerror",
        "panicked at",
        "expected:",
        "expect(",
        "error:",
        "failed:",
    ];
    for stream in [stderr, stdout] {
        for line in stream.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let lower = t.to_ascii_lowercase();
            if patterns.iter().any(|p| lower.contains(p)) {
                return Some(cap_chars(t, 240));
            }
        }
    }
    None
}

fn cap_chars(s: &str, max_chars: usize) -> String {
    let single = sanitize_single_line(s);
    if single.chars().count() <= max_chars {
        return single;
    }
    let keep = max_chars.saturating_sub(3);
    let head: String = single.chars().take(keep).collect();
    format!("{head}...")
}

/// Format a compact receipt strictly from machine results (no worker prose).
/// Enforces `max_chars` (default 2,000) so receipts stay cheap for the frontier model.
pub fn format_receipt(input: &ReceiptInput<'_>) -> String {
    format_receipt_with_limit(input, None, DEFAULT_MAX_RECEIPT_CHARS)
}

pub fn format_receipt_with_limit(
    input: &ReceiptInput<'_>,
    failure_info: Option<&FailureReceiptInfo>,
    max_chars: usize,
) -> String {
    let files_part = if input.file_count == 1 {
        "1 file".to_string()
    } else {
        format!("{} files", input.file_count)
    };
    let tests_part = match (input.tests_passed, input.tests_total) {
        (Some(p), Some(t)) => format!("tests {p}/{t}"),
        _ => "tests n/a".to_string(),
    };
    let api_note = if input.public_api_note.trim().is_empty() {
        "public API unverified"
    } else {
        input.public_api_note.trim()
    };
    let review = if input.review_level.trim().is_empty() {
        "full"
    } else {
        input.review_level.trim()
    };

    let mut lines = vec![format!(
        "{} | {files_part} | {tests_part} | {api_note} | review: {review}",
        input.outcome.as_str()
    )];

    if let Some(info) = failure_info {
        lines.push(format!(
            "code: {} | next: {}",
            sanitize_single_line(&info.reason_code),
            info.next_step.as_str()
        ));
        if let Some(ref assertion) = info.failing_assertion {
            let cleaned = cap_chars(assertion, 240);
            if !cleaned.is_empty() {
                lines.push(format!("assertion: {cleaned}"));
            }
        }
        if !info.files_touched.is_empty() {
            let preview: Vec<String> = info
                .files_touched
                .iter()
                .take(8)
                .map(|f| sanitize_single_line(f))
                .collect();
            let more = if info.files_touched.len() > 8 {
                format!(" (+{} more)", info.files_touched.len() - 8)
            } else {
                String::new()
            };
            lines.push(format!("files: {}{more}", preview.join(", ")));
        }
        let mut ptrs = Vec::new();
        if let Some(ref lp) = info.logs_path {
            let c = sanitize_single_line(lp);
            if !c.is_empty() {
                ptrs.push(format!("logs: {c}"));
            }
        }
        if let Some(ref dp) = info.partial_diff_path {
            let c = sanitize_single_line(dp);
            if !c.is_empty() {
                ptrs.push(format!("diff: {c}"));
            }
        }
        if !ptrs.is_empty() {
            lines.push(ptrs.join(" | "));
        }
    } else {
        for reason in input.reasons.iter().take(2) {
            let cleaned = sanitize_single_line(reason);
            if !cleaned.is_empty() && lines.len() < 5 {
                lines.push(format!("reason: {cleaned}"));
            }
        }
    }

    if !input.unverified_checks.is_empty() && lines.len() < 5 {
        lines.push(format!(
            "unverified: {}",
            input.unverified_checks.join(", ")
        ));
    }

    if let Some(branch) = input
        .branch
        .map(sanitize_single_line)
        .filter(|b| !b.is_empty())
    {
        if lines.len() < 5 {
            lines.push(format!("branch: {branch}"));
        }
    }

    lines.truncate(5);
    let mut out = lines.join("\n");
    let effective_max = max_chars.max(1);
    if out.chars().count() > effective_max {
        if effective_max <= 3 {
            out = out.chars().take(effective_max).collect();
        } else {
            let head: String = out.chars().take(effective_max - 3).collect();
            out = format!("{head}...");
        }
    }
    out
}

// --- report data ---

#[derive(Debug, Clone)]
pub struct StageRecord {
    pub command: String,
    pub result: RunResult,
}

#[derive(Debug, Clone)]
pub struct TaskRecord {
    pub name: String,
    pub agent_name: String,
    pub model_name: String,
    pub prompt_version: String,
    pub branch: String,
    pub base_ref: String,
    pub worktree: PathBuf,
    pub write_bounds: Vec<String>,
    pub depends_on: Option<String>,
    pub attempts: u32,
    pub attempt_history: Vec<AttemptSummary>,
    pub stopped_reason: Option<String>,
    pub merge_note: Option<String>,
    pub merge_failed: bool,
    pub skipped: bool,
    pub reused: bool,
    pub reused_from_run: Option<u32>,
    pub duration_ms: u64,
    pub telemetry: Telemetry,
    pub run_result: RunResult,
    pub audit: TaskAudit,
    pub test_result: Option<RunResult>,
    pub test_result_label: Option<String>,
    pub process_label: Option<String>,
    pub diff_stat: String,
    pub diff_patch: String,
    pub commit_diff: String,
    pub delegation_outcome: Option<DelegationOutcome>,
    pub delegation_receipt: Option<String>,
    pub failure_info: Option<FailureReceiptInfo>,
}

pub struct HandoffReport {
    pub job_name: String,
    pub job_dir: PathBuf,
    pub run_number: u32,
    pub agent_name: String,
    pub model_name: String,
    pub prompt_version: String,
    pub model_base_url: String,
    pub model_status: String,
    pub project_dir: PathBuf,
    pub root_sandbox_dir: String,
    pub base_branch: String,
    pub job_branch: String,
    pub dependency_mode: DependencyMode,
    pub resumed_from_run: Option<u32>,
    pub resumed_from_log_dir: Option<String>,
    pub duration_ms: u64,
    pub run_log_dir: PathBuf,
    pub setup_stage: Option<StageRecord>,
    pub tasks: Vec<TaskRecord>,
    pub extra_secrets: Vec<String>,
}

// --- compact machine-readable handoff ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactCounts {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub reused: usize,
    pub unsecure: usize,
    pub merge_failed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactDiffStat {
    pub task: String,
    pub stat: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactFailingTest {
    pub task: String,
    pub result: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactTaskSummary {
    pub name: String,
    pub agent: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub prompt_version: String,
    pub passed: bool,
    pub process: String,
    pub worker_status: String,
    pub security: String,
    pub test_result: String,
    pub branch: String,
    pub attempts: u32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub telemetry: Telemetry,
    pub reused: bool,
    pub skipped: bool,
    pub merge_failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_bounds_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_info: Option<FailureReceiptInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactHandoff {
    pub schema_version: String,
    pub job_id: String,
    pub job_name: String,
    pub run_number: u32,
    pub timestamp: String,
    pub overall_status: String,
    pub exit_code: u8,
    pub security: String,
    pub base_branch: String,
    pub job_branch: String,
    pub total_retries: u32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub telemetry: Telemetry,
    pub setup_failed: bool,
    pub counts: CompactCounts,
    pub changed_files: Vec<String>,
    pub diff_stats: Vec<CompactDiffStat>,
    pub failing_tests: Vec<CompactFailingTest>,
    pub tasks: Vec<CompactTaskSummary>,
    pub next_step_hints: Vec<String>,
    pub handoff_path: String,
    pub compact_handoff_path: String,
    pub summary_path: String,
    pub log_dir: String,
}

fn build_next_step_hints(summary: &RunSummary, tasks: &[CompactTaskSummary]) -> Vec<String> {
    let mut hints = Vec::new();
    match summary.overall_status.as_str() {
        "PASS" => {
            if !summary.job_branch.trim().is_empty() {
                hints.push(format!(
                    "Review and merge '{}' into '{}' when ready.",
                    summary.job_branch, summary.base_branch
                ));
            }
            hints.push(format!(
                "Inspect markdown handoff at '{}' for full details.",
                summary.handoff_path
            ));
        }
        "SETUP_FAILED" => {
            hints.push(format!(
                "Fix setup_cmd failure in '{}' logs, then re-run: autobots resume {}",
                summary.log_dir, summary.job_id
            ));
        }
        "UNSECURE" => {
            let flagged: Vec<&str> = tasks
                .iter()
                .filter(|t| !t.security.eq_ignore_ascii_case("SECURE"))
                .map(|t| t.name.as_str())
                .collect();
            hints.push(format!(
                "Inspect unsecure task branch(es) [{}] before merging or resuming.",
                flagged.join(", ")
            ));
            hints.push(format!(
                "After resolving bounds violations, resume with: autobots resume {}",
                summary.job_id
            ));
        }
        "FAIL" => {
            let failing: Vec<&str> = tasks
                .iter()
                .filter(|t| !t.passed)
                .map(|t| t.name.as_str())
                .collect();
            if !failing.is_empty() {
                hints.push(format!("Failed/incomplete tasks: {}.", failing.join(", ")));
            }
            hints.push(format!(
                "Re-run only failed/blocked tasks with: autobots resume {}",
                summary.job_id
            ));
        }
        _ => {
            hints.push(format!(
                "Inspect logs in '{}' for error details.",
                summary.log_dir
            ));
        }
    }
    hints
}

fn build_compact_handoff(
    report: &HandoffReport,
    summary: &RunSummary,
    compact_path: &Path,
    summary_path: &Path,
) -> CompactHandoff {
    let mut changed_set = BTreeSet::new();
    let mut diff_stats = Vec::new();
    let mut failing_tests = Vec::new();
    let mut compact_tasks = Vec::new();
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut reused = 0usize;
    let mut unsecure = 0usize;
    let mut merge_failed = 0usize;

    for (task, ts) in report.tasks.iter().zip(summary.tasks.iter()) {
        for f in &task.audit.changed_files {
            changed_set.insert(f.clone());
        }
        let stat_trimmed = task.diff_stat.trim();
        if !stat_trimmed.is_empty() {
            diff_stats.push(CompactDiffStat {
                task: task.name.clone(),
                stat: stat_trimmed.to_string(),
            });
        }
        if let Some(ref tr) = task.test_result {
            if !tr.success() {
                let mut combined = String::new();
                let out_tail = tail_lines(&tr.stdout, 15);
                let err_tail = tail_lines(&tr.stderr, 15);
                if !out_tail.is_empty() {
                    combined.push_str(&out_tail);
                }
                if !err_tail.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&err_tail);
                }
                failing_tests.push(CompactFailingTest {
                    task: task.name.clone(),
                    result: fmt_exit(tr),
                    excerpt: crate::redact::redact_secrets(&combined, &report.extra_secrets),
                });
            }
        }

        let is_passed = ts.passed_cleanly();
        if is_passed {
            passed += 1;
        } else {
            failed += 1;
        }
        if ts.skipped {
            skipped += 1;
        }
        if ts.reused {
            reused += 1;
        }
        if !task.audit.secure {
            unsecure += 1;
        }
        if ts.merge_failed {
            merge_failed += 1;
        }

        compact_tasks.push(CompactTaskSummary {
            name: ts.name.clone(),
            agent: ts.agent_name.clone(),
            model: ts.model_name.clone(),
            prompt_version: ts.prompt_version.clone(),
            passed: is_passed,
            process: ts.process.clone(),
            worker_status: ts.worker_status.clone(),
            security: ts.security.clone(),
            test_result: ts.test_result.clone(),
            branch: ts.branch.clone(),
            attempts: ts.attempts,
            duration_ms: ts.duration_ms,
            telemetry: ts.telemetry.clone(),
            reused: ts.reused,
            skipped: ts.skipped,
            merge_failed: ts.merge_failed,
            stopped_reason: ts.stopped_reason.clone(),
            out_of_bounds_files: task.audit.out_of_bounds_files.clone(),
            outcome: task.delegation_outcome.map(|o| o.as_str().to_string()),
            receipt: task.delegation_receipt.clone(),
            failure_info: task.failure_info.clone(),
        });
    }

    let next_step_hints = build_next_step_hints(summary, &compact_tasks);

    CompactHandoff {
        schema_version: "1".to_string(),
        job_id: summary.job_id.clone(),
        job_name: summary.job_name.clone(),
        run_number: summary.run_number,
        timestamp: summary.timestamp.clone(),
        overall_status: summary.overall_status.clone(),
        exit_code: summary.exit_code,
        security: summary.security.clone(),
        base_branch: summary.base_branch.clone(),
        job_branch: summary.job_branch.clone(),
        total_retries: summary.total_retries,
        duration_ms: summary.duration_ms,
        telemetry: summary.telemetry.clone(),
        setup_failed: summary.setup_failed,
        counts: CompactCounts {
            total: compact_tasks.len(),
            passed,
            failed,
            skipped,
            reused,
            unsecure,
            merge_failed,
        },
        changed_files: changed_set.into_iter().collect(),
        diff_stats,
        failing_tests,
        tasks: compact_tasks,
        next_step_hints,
        handoff_path: summary.handoff_path.clone(),
        compact_handoff_path: strip_win_prefix(compact_path).to_string_lossy().to_string(),
        summary_path: strip_win_prefix(summary_path).to_string_lossy().to_string(),
        log_dir: summary.log_dir.clone(),
    }
}

pub fn write_compact_handoff_file(path: &Path, compact: &CompactHandoff) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(compact)
        .map_err(|e| format!("Failed to serialize compact handoff: {e}"))?;
    fs::write(path, format!("{content}\n"))
        .map_err(|e| format!("Failed to write compact handoff {}: {e}", path.display()))
}

// --- rendering ---

fn tail_lines(text: &str, max_lines: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() <= max_lines {
        trimmed.to_string()
    } else {
        lines[lines.len() - max_lines..].join("\n")
    }
}

fn fmt_exit(res: &RunResult) -> String {
    if res.timed_out {
        format!("timeout ({}s)", res.duration_secs)
    } else {
        match res.exit_code {
            Some(c) => format!("exit {c} ({}s)", res.duration_secs),
            None => format!("terminated ({}s)", res.duration_secs),
        }
    }
}

pub fn write_handoff(
    handoff_dir: &Path,
    run_log_dir: &Path,
    report: &HandoffReport,
) -> Result<(PathBuf, PathBuf, RunSummary), String> {
    let date_str = Local::now().format("%Y-%m-%d").to_string();
    let file_name = format!(
        "{}_{}_run-{}.md",
        report.job_name, date_str, report.run_number
    );

    fs::create_dir_all(handoff_dir).map_err(|e| {
        format!(
            "Failed to create handoff dir {}: {e}",
            handoff_dir.display()
        )
    })?;
    let log_handoff_dir = run_log_dir.join("hand off");
    fs::create_dir_all(&log_handoff_dir).map_err(|e| {
        format!(
            "Failed to create log handoff dir {}: {e}",
            log_handoff_dir.display()
        )
    })?;

    let unsecure_count = report.tasks.iter().filter(|t| !t.audit.secure).count();
    let overall_security = if unsecure_count == 0 {
        "SECURE"
    } else {
        "UNSECURE"
    };
    let setup_failed = report
        .setup_stage
        .as_ref()
        .map(|s| !s.result.success())
        .unwrap_or(false);
    let task_failures = report
        .tasks
        .iter()
        .filter(|t| {
            !t.skipped
                && !t.reused
                && (!t.run_result.success() || !t.audit.worker_status.eq_ignore_ascii_case("PASS"))
        })
        .count();
    let test_failures = report
        .tasks
        .iter()
        .filter(|t| {
            t.test_result
                .as_ref()
                .map(|r| !r.success())
                .unwrap_or(false)
        })
        .count();
    let merge_failures = report.tasks.iter().filter(|t| t.merge_failed).count();
    let total_retries: u32 = report
        .tasks
        .iter()
        .filter(|t| !t.skipped && !t.reused)
        .map(|t| t.attempts.saturating_sub(1))
        .sum();
    let mut run_telemetry = Telemetry::default();
    for t in &report.tasks {
        if !t.skipped && !t.reused {
            run_telemetry.merge_from(&t.telemetry);
        }
    }
    let effective_run_duration_ms = if report.duration_ms > 0 {
        report.duration_ms
    } else {
        run_telemetry.duration_ms
    };
    run_telemetry.duration_ms = effective_run_duration_ms;
    run_telemetry.duration_secs = effective_run_duration_ms / 1000;
    run_telemetry.ensure_totals();

    let mut md = String::new();
    md.push_str(&format!(
        "# Handoff: {} (run-{})\n\n",
        report.job_name, report.run_number
    ));
    md.push_str(&format!(
        "- Date: {}\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    md.push_str(&format!("- Job: {}\n", report.job_name));
    md.push_str(&format!("- Run: {}\n", report.run_number));
    if let Some(prev) = report.resumed_from_run {
        md.push_str(&format!("- Resumed from: run-{prev}\n"));
    }
    md.push_str(&format!("- Agent: {}\n", report.agent_name));
    md.push_str(&format!("- Model: {}\n", report.model_name));
    if !report.prompt_version.is_empty() {
        md.push_str(&format!("- Prompt version: {}\n", report.prompt_version));
    }
    md.push_str(&format!("- Model endpoint: {}\n", report.model_base_url));
    md.push_str(&format!("- Model status: {}\n", report.model_status));
    md.push_str(&format!(
        "- Project: {}\n",
        strip_win_prefix(&report.project_dir).display()
    ));
    md.push_str(&format!(
        "- Root sandbox: {}\n",
        if report.root_sandbox_dir.trim().is_empty() {
            "(none)"
        } else {
            report.root_sandbox_dir.trim()
        }
    ));
    md.push_str(&format!("- Base branch: {}\n", report.base_branch));
    md.push_str(&format!("- Job branch: {}\n", report.job_branch));
    md.push_str(&format!(
        "- Dependency mode: {:?}\n",
        report.dependency_mode
    ));
    md.push_str(&format!(
        "- Overall security: {overall_security} ({unsecure_count} unsecure task(s))\n"
    ));
    md.push_str(&format!("- Total retries: {total_retries}\n"));
    if effective_run_duration_ms > 0 {
        md.push_str(&format!(
            "- Duration: {}\n",
            telemetry::format_duration_ms(effective_run_duration_ms)
        ));
    }
    if !run_telemetry.is_empty() {
        md.push_str(&format!(
            "- Telemetry: {} total tok ({} in / {} out / {} cache_r / {} cache_w), {} tool call(s), {} turn(s)\n",
            run_telemetry.total_tokens,
            run_telemetry.input_tokens,
            run_telemetry.output_tokens,
            run_telemetry.cache_read_tokens,
            run_telemetry.cache_write_tokens,
            run_telemetry.tool_calls,
            run_telemetry.turns
        ));
    }
    md.push_str(&format!("- Task failures: {task_failures}\n"));
    md.push_str(&format!("- Test failures: {test_failures}\n"));
    md.push_str(&format!("- Merge failures: {merge_failures}\n"));
    md.push_str(&format!("- Setup failed: {setup_failed}\n"));
    md.push_str(&format!(
        "- Log directory: {}\n",
        strip_win_prefix(&report.run_log_dir).display()
    ));

    if unsecure_count > 0 {
        md.push_str("\n> UNSECURE changes were detected outside task bounds. No automatic reversion was performed and no branch was auto-merged. Inspect flagged task branches before keeping or discarding.\n");
    }

    if let Some(ref setup) = report.setup_stage {
        md.push_str("\n## Setup Stage\n\n");
        md.push_str(&format!("- Command: `{}`\n", setup.command));
        md.push_str(&format!("- Result: {}\n", fmt_exit(&setup.result)));
        let out_tail = tail_lines(&setup.result.stdout, 40);
        if !out_tail.is_empty() {
            md.push_str("\n### Setup stdout\n\n```text\n");
            md.push_str(&out_tail);
            md.push_str("\n```\n");
        }
        let err_tail = tail_lines(&setup.result.stderr, 40);
        if !err_tail.is_empty() {
            md.push_str("\n### Setup stderr\n\n```text\n");
            md.push_str(&err_tail);
            md.push_str("\n```\n");
        }
    }

    md.push_str("\n## Task Summary\n\n");
    md.push_str(
        "| Task | Agent | Attempts | Process | Worker Status | Security | Test | Branch |\n",
    );
    md.push_str("| --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for task in &report.tasks {
        let sec = if task.audit.secure {
            "SECURE"
        } else {
            "UNSECURE"
        };
        let process_col = task_process_label(task);
        let test_col = task_test_label(task);
        let attempts_col = if task.reused {
            format!("reused (run-{})", task.reused_from_run.unwrap_or(0))
        } else if task.skipped {
            "0".to_string()
        } else {
            task.attempts.to_string()
        };
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | `{}` |\n",
            task.name,
            task.agent_name,
            attempts_col,
            process_col,
            task.audit.worker_status,
            sec,
            test_col,
            task.branch
        ));
    }

    for task in &report.tasks {
        md.push_str(&format!("\n## Task: {}\n\n", task.name));
        md.push_str(&format!("- Agent: `{}`\n", task.agent_name));
        if !task.model_name.is_empty() {
            md.push_str(&format!("- Model: `{}`\n", task.model_name));
        }
        if !task.prompt_version.is_empty() {
            md.push_str(&format!("- Prompt version: `{}`\n", task.prompt_version));
        }
        if task.duration_ms > 0 {
            md.push_str(&format!(
                "- Duration: {}\n",
                telemetry::format_duration_ms(task.duration_ms)
            ));
        }
        if !task.telemetry.is_empty() {
            md.push_str(&format!(
                "- Telemetry: {} total tok ({} in / {} out), {} tool call(s), {} turn(s)\n",
                task.telemetry.total_tokens,
                task.telemetry.input_tokens,
                task.telemetry.output_tokens,
                task.telemetry.tool_calls,
                task.telemetry.turns
            ));
        }
        if !task.base_ref.is_empty() {
            md.push_str(&format!("- Base ref: `{}`\n", task.base_ref));
        }
        md.push_str(&format!("- Branch: `{}`\n", task.branch));
        md.push_str(&format!(
            "- Worktree: `{}`\n",
            strip_win_prefix(&task.worktree).display()
        ));
        if task.reused {
            md.push_str(&format!(
                "- Reused from: run-{}\n",
                task.reused_from_run.unwrap_or(0)
            ));
        } else {
            md.push_str(&format!("- Attempts: {}\n", task.attempts));
        }
        if let Some(ref reason) = task.stopped_reason {
            md.push_str(&format!("- Retry stopped: {reason}\n"));
        }
        md.push_str(&format!(
            "- Write bounds: {}\n",
            task.write_bounds
                .iter()
                .map(|b| format!("`{b}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if let Some(ref dep) = task.depends_on {
            md.push_str(&format!("- Depends on: `{dep}`\n"));
        }
        if let Some(ref note) = task.merge_note {
            md.push_str(&format!("- Dependency merge note: {note}\n"));
        }
        md.push_str(&format!("- Process: {}\n", task_process_label(task)));
        md.push_str(&format!("- Worker status: {}\n", task.audit.worker_status));
        md.push_str(&format!(
            "- Security: {}\n",
            if task.audit.secure {
                "SECURE"
            } else {
                "UNSECURE"
            }
        ));

        if task.attempt_history.len() > 1 {
            md.push_str("\n### Attempt History\n\n");
            md.push_str("| Attempt | Process | Worker | Security | Test | Session | Reasons |\n");
            md.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");
            for a in &task.attempt_history {
                md.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} |\n",
                    a.attempt,
                    a.process,
                    a.worker_status,
                    a.security,
                    a.test_result,
                    if a.resumed_session {
                        "continued"
                    } else {
                        "fresh"
                    },
                    if a.failure_reasons.is_empty() {
                        "-".to_string()
                    } else {
                        a.failure_reasons.join("; ")
                    }
                ));
            }
        }

        if task.audit.branch_tampered {
            md.push_str("- Flag: Branch was changed during task execution.\n");
        }
        if task.audit.head_tampered {
            md.push_str("- Flag: HEAD commit changed during task execution.\n");
        }
        if !task.audit.out_of_bounds_files.is_empty() {
            md.push_str("- Out-of-bounds files:\n");
            for f in &task.audit.out_of_bounds_files {
                md.push_str(&format!("  - `{f}`\n"));
            }
        }
        if !task.audit.out_of_repo_refs.is_empty() {
            md.push_str("- Out-of-repo path references in tool calls:\n");
            for r in &task.audit.out_of_repo_refs {
                md.push_str(&format!("  - `{r}`\n"));
            }
        }
        if !task.audit.changed_files.is_empty() {
            md.push_str("- Changed files:\n");
            for f in &task.audit.changed_files {
                md.push_str(&format!("  - `{f}`\n"));
            }
        }
        if !task.diff_stat.trim().is_empty() {
            md.push_str("\n### Diff stat\n\n```text\n");
            md.push_str(task.diff_stat.trim());
            md.push_str("\n```\n");
        }
        if !task.commit_diff.trim().is_empty() {
            let patch_excerpt: String = task
                .commit_diff
                .lines()
                .take(300)
                .collect::<Vec<_>>()
                .join("\n");
            md.push_str("\n### Commit diff (HEAD changed)\n\n```diff\n");
            md.push_str(patch_excerpt.trim());
            md.push_str("\n```\n");
        }
        if !task.diff_patch.trim().is_empty() {
            let patch_excerpt: String = task
                .diff_patch
                .lines()
                .take(300)
                .collect::<Vec<_>>()
                .join("\n");
            md.push_str("\n### Diff patch\n\n```diff\n");
            md.push_str(patch_excerpt.trim());
            md.push_str("\n```\n");
        }

        let agent_tail = tail_lines(&task.audit.last_message, 30);
        if !agent_tail.is_empty() {
            md.push_str("\n### Agent output excerpt\n\n```text\n");
            md.push_str(&agent_tail);
            md.push_str("\n```\n");
        }
        let err_tail = tail_lines(&task.run_result.stderr, 30);
        if !err_tail.is_empty() {
            md.push_str("\n### Agent stderr excerpt\n\n```text\n");
            md.push_str(&err_tail);
            md.push_str("\n```\n");
        }

        if let Some(ref tr) = task.test_result {
            md.push_str(&format!("\n### Test result ({})\n\n", fmt_exit(tr)));
            let t_out = tail_lines(&tr.stdout, 60);
            if !t_out.is_empty() {
                md.push_str("```text\n");
                md.push_str(&t_out);
                md.push_str("\n```\n");
            }
            let t_err = tail_lines(&tr.stderr, 60);
            if !t_err.is_empty() {
                md.push_str("\n```text\n");
                md.push_str(&t_err);
                md.push_str("\n```\n");
            }
        }
    }

    let md = crate::redact::redact_secrets(&md, &report.extra_secrets);
    let primary_path = handoff_dir.join(&file_name);
    let log_copy_path = log_handoff_dir.join(&file_name);
    fs::write(&primary_path, &md)
        .map_err(|e| format!("Failed to write handoff {}: {e}", primary_path.display()))?;
    fs::write(&log_copy_path, &md).map_err(|e| {
        format!(
            "Failed to write handoff copy {}: {e}",
            log_copy_path.display()
        )
    })?;

    let summary_tasks: Vec<TaskSummary> = report
        .tasks
        .iter()
        .map(|t| TaskSummary {
            name: t.name.clone(),
            agent_name: t.agent_name.clone(),
            model_name: t.model_name.clone(),
            prompt_version: t.prompt_version.clone(),
            process: task_process_label(t),
            process_ok: t.reused || (!t.skipped && t.run_result.success()),
            worker_status: t.audit.worker_status.clone(),
            security: if t.audit.secure {
                "SECURE".to_string()
            } else {
                "UNSECURE".to_string()
            },
            test_result: task_test_label(t),
            branch: t.branch.clone(),
            base_ref: t.base_ref.clone(),
            attempts: t.attempts,
            retried: t.attempts > 1,
            duration_ms: t.duration_ms,
            telemetry: t.telemetry.clone(),
            attempt_history: t.attempt_history.clone(),
            stopped_reason: t.stopped_reason.clone(),
            merge_failed: t.merge_failed,
            merge_note: t.merge_note.clone(),
            skipped: t.skipped,
            reused: t.reused,
            reused_from_run: t.reused_from_run,
        })
        .collect();

    let overall_status = compute_overall_status(
        setup_failed,
        task_failures,
        test_failures,
        merge_failures,
        overall_security,
    );
    let exit_code = exit_code_for_status(&overall_status);

    let job_id = make_job_id(&report.job_name, report.run_number);
    let compact_file_name = format!(
        "{}_{}_run-{}.compact.json",
        report.job_name, date_str, report.run_number
    );
    let compact_log_path = run_log_dir.join("handoff.compact.json");
    let compact_primary_path = handoff_dir.join(&compact_file_name);
    let summary_path = run_log_dir.join("summary.json");

    let summary = RunSummary {
        job_id,
        job_name: report.job_name.clone(),
        job_dir: strip_win_prefix(&report.job_dir)
            .to_string_lossy()
            .to_string(),
        run_number: report.run_number,
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        agent_name: report.agent_name.clone(),
        model_name: report.model_name.clone(),
        prompt_version: report.prompt_version.clone(),
        project_dir: strip_win_prefix(&report.project_dir)
            .to_string_lossy()
            .to_string(),
        base_branch: report.base_branch.clone(),
        job_branch: report.job_branch.clone(),
        dependency_mode: format!("{:?}", report.dependency_mode),
        handoff_dir: strip_win_prefix(handoff_dir).to_string_lossy().to_string(),
        resumed_from_run: report.resumed_from_run,
        resumed_from_log_dir: report.resumed_from_log_dir.clone(),
        total_retries,
        duration_ms: effective_run_duration_ms,
        telemetry: run_telemetry,
        overall_status,
        exit_code,
        security: overall_security.to_string(),
        task_failures,
        test_failures,
        merge_failures,
        setup_failed,
        root_sandbox_dir: report.root_sandbox_dir.clone(),
        log_dir: strip_win_prefix(&report.run_log_dir)
            .to_string_lossy()
            .to_string(),
        handoff_path: strip_win_prefix(&primary_path)
            .to_string_lossy()
            .to_string(),
        compact_handoff_path: strip_win_prefix(&compact_log_path)
            .to_string_lossy()
            .to_string(),
        tasks: summary_tasks,
    };
    write_run_summary(run_log_dir, &summary)?;

    let compact = build_compact_handoff(report, &summary, &compact_log_path, &summary_path);
    write_compact_handoff_file(&compact_log_path, &compact)?;
    write_compact_handoff_file(&compact_primary_path, &compact)?;

    Ok((primary_path, log_copy_path, summary))
}

fn task_process_label(task: &TaskRecord) -> String {
    if let Some(ref lbl) = task.process_label {
        return lbl.clone();
    }
    if task.skipped {
        "skipped".to_string()
    } else {
        fmt_exit(&task.run_result)
    }
}

fn task_test_label(task: &TaskRecord) -> String {
    if let Some(ref lbl) = task.test_result_label {
        return lbl.clone();
    }
    task.test_result
        .as_ref()
        .map(fmt_exit)
        .unwrap_or_else(|| "skipped".to_string())
}

pub fn fmt_exit_pub(res: &RunResult) -> String {
    fmt_exit(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn write_handoff_propagates_summary_write_errors() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("autobots-handoff-{nanos}"));
        let handoff_dir = base.join("handoff");
        let run_log_dir = base.join("run");
        fs::create_dir_all(run_log_dir.join("summary.json")).unwrap();

        let report = HandoffReport {
            job_name: "demo".to_string(),
            job_dir: base.clone(),
            run_number: 1,
            agent_name: "cinis".to_string(),
            model_name: "m".to_string(),
            prompt_version: "fnv1a:000000000001".to_string(),
            model_base_url: "http://127.0.0.1:8080/v1".to_string(),
            model_status: "skipped".to_string(),
            project_dir: base.clone(),
            root_sandbox_dir: String::new(),
            base_branch: "main".to_string(),
            job_branch: "job/demo".to_string(),
            dependency_mode: DependencyMode::Separate,
            resumed_from_run: None,
            resumed_from_log_dir: None,
            duration_ms: 0,
            run_log_dir: run_log_dir.clone(),
            setup_stage: None,
            tasks: Vec::new(),
            extra_secrets: Vec::new(),
        };

        let res = write_handoff(&handoff_dir, &run_log_dir, &report);
        assert!(
            res.is_err(),
            "expected summary.json write error to propagate"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_handoff_records_retries_agents_and_resume_metadata() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("autobots-handoff-retry-{nanos}"));
        let handoff_dir = base.join("handoff");
        let run_log_dir = base.join("run-2");
        fs::create_dir_all(&run_log_dir).unwrap();

        let reused_task = TaskRecord {
            name: "plan".to_string(),
            agent_name: "argus".to_string(),
            model_name: "m-review".to_string(),
            prompt_version: "fnv1a:aaaaaaaaaaaa".to_string(),
            branch: "task/demo/plan".to_string(),
            base_ref: "job/demo".to_string(),
            worktree: PathBuf::new(),
            write_bounds: vec![".".to_string()],
            depends_on: None,
            attempts: 1,
            attempt_history: Vec::new(),
            stopped_reason: None,
            merge_note: None,
            merge_failed: false,
            skipped: false,
            reused: true,
            reused_from_run: Some(1),
            duration_ms: 3000,
            telemetry: Telemetry {
                total_tokens: 999,
                duration_ms: 3000,
                duration_secs: 3,
                ..Telemetry::default()
            },
            run_result: RunResult {
                exit_code: None,
                timed_out: false,
                duration_secs: 0,
                duration_ms: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
            audit: TaskAudit {
                secure: true,
                worker_status: "PASS".to_string(),
                last_message: String::new(),
                out_of_bounds_files: Vec::new(),
                out_of_repo_refs: Vec::new(),
                branch_tampered: false,
                head_tampered: false,
                changed_files: Vec::new(),
            },
            test_result: None,
            test_result_label: Some("skipped".to_string()),
            process_label: Some("exit 0 (3s)".to_string()),
            diff_stat: String::new(),
            diff_patch: String::new(),
            commit_diff: String::new(),
            delegation_outcome: None,
            delegation_receipt: None,
            failure_info: None,
        };

        let retried_task = TaskRecord {
            name: "impl".to_string(),
            agent_name: "cinis".to_string(),
            model_name: "m-code".to_string(),
            prompt_version: "fnv1a:bbbbbbbbbbbb".to_string(),
            branch: "task/demo/impl-run-2".to_string(),
            base_ref: "job/demo".to_string(),
            worktree: base.join("wt"),
            write_bounds: vec!["src".to_string()],
            depends_on: Some("plan".to_string()),
            attempts: 2,
            attempt_history: vec![
                AttemptSummary {
                    attempt: 1,
                    process: "exit 0 (5s)".to_string(),
                    process_ok: true,
                    worker_status: "PASS".to_string(),
                    security: "SECURE".to_string(),
                    test_result: "exit 101 (2s)".to_string(),
                    duration_ms: 5000,
                    telemetry: Telemetry {
                        input_tokens: 500,
                        output_tokens: 100,
                        total_tokens: 600,
                        tool_calls: 2,
                        turns: 1,
                        duration_ms: 5000,
                        duration_secs: 5,
                        ..Telemetry::default()
                    },
                    failure_reasons: vec!["test_cmd failed (exit 101)".to_string()],
                    resumed_session: false,
                },
                AttemptSummary {
                    attempt: 2,
                    process: "exit 0 (4s)".to_string(),
                    process_ok: true,
                    worker_status: "PASS".to_string(),
                    security: "SECURE".to_string(),
                    test_result: "exit 0 (2s)".to_string(),
                    duration_ms: 4000,
                    telemetry: Telemetry {
                        input_tokens: 400,
                        output_tokens: 150,
                        total_tokens: 550,
                        tool_calls: 1,
                        turns: 1,
                        duration_ms: 4000,
                        duration_secs: 4,
                        ..Telemetry::default()
                    },
                    failure_reasons: Vec::new(),
                    resumed_session: true,
                },
            ],
            stopped_reason: None,
            merge_note: None,
            merge_failed: false,
            skipped: false,
            reused: false,
            reused_from_run: None,
            duration_ms: 9000,
            telemetry: Telemetry {
                input_tokens: 900,
                output_tokens: 250,
                total_tokens: 1150,
                tool_calls: 3,
                turns: 2,
                duration_ms: 9000,
                duration_secs: 9,
                ..Telemetry::default()
            },
            run_result: RunResult {
                exit_code: Some(0),
                timed_out: false,
                duration_secs: 4,
                duration_ms: 4000,
                stdout: String::new(),
                stderr: String::new(),
            },
            audit: TaskAudit {
                secure: true,
                worker_status: "PASS".to_string(),
                last_message: "STATUS: PASS".to_string(),
                out_of_bounds_files: Vec::new(),
                out_of_repo_refs: Vec::new(),
                branch_tampered: false,
                head_tampered: false,
                changed_files: vec!["src/main.rs".to_string()],
            },
            test_result: Some(RunResult {
                exit_code: Some(0),
                timed_out: false,
                duration_secs: 2,
                duration_ms: 2000,
                stdout: "ok".to_string(),
                stderr: String::new(),
            }),
            test_result_label: None,
            process_label: None,
            diff_stat: "src/main.rs | 2 +-".to_string(),
            diff_patch: String::new(),
            commit_diff: String::new(),
            delegation_outcome: None,
            delegation_receipt: None,
            failure_info: None,
        };

        let report = HandoffReport {
            job_name: "demo".to_string(),
            job_dir: base.join("job"),
            run_number: 2,
            agent_name: "cinis".to_string(),
            model_name: "m-code".to_string(),
            prompt_version: "fnv1a:bbbbbbbbbbbb".to_string(),
            model_base_url: "http://127.0.0.1:8080/v1".to_string(),
            model_status: "skipped".to_string(),
            project_dir: base.join("proj"),
            root_sandbox_dir: String::new(),
            base_branch: "main".to_string(),
            job_branch: "job/demo".to_string(),
            dependency_mode: DependencyMode::DependentAutoMerge,
            resumed_from_run: Some(1),
            resumed_from_log_dir: Some(base.join("run-1").to_string_lossy().to_string()),
            duration_ms: 11200,
            run_log_dir: run_log_dir.clone(),
            setup_stage: None,
            tasks: vec![reused_task, retried_task],
            extra_secrets: Vec::new(),
        };

        let (md_path, _copy, summary) = write_handoff(&handoff_dir, &run_log_dir, &report).unwrap();
        assert_eq!(summary.overall_status, "PASS");
        assert_eq!(summary.exit_code, 0);
        assert_eq!(summary.total_retries, 1);
        assert_eq!(summary.resumed_from_run, Some(1));
        assert_eq!(summary.duration_ms, 11200);
        assert_eq!(summary.telemetry.total_tokens, 1150);
        assert_eq!(summary.telemetry.tool_calls, 3);
        assert_eq!(summary.telemetry.turns, 2);
        assert!(summary.tasks[0].reused);
        assert_eq!(summary.tasks[0].agent_name, "argus");
        assert_eq!(summary.tasks[1].attempts, 2);
        assert!(summary.tasks[1].retried);
        assert_eq!(summary.tasks[1].attempt_history.len(), 2);

        let md = fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("Resumed from: run-1"));
        assert!(md.contains("Total retries: 1"));
        assert!(md.contains("reused (run-1)"));
        assert!(md.contains("### Attempt History"));
        assert!(md.contains("continued"));
        assert!(md.contains("1150 total tok"));

        assert_eq!(summary.job_id, "demo__run-2");
        let compact_path = Path::new(&summary.compact_handoff_path);
        assert!(compact_path.is_file());
        let compact: CompactHandoff =
            serde_json::from_str(&fs::read_to_string(compact_path).unwrap()).unwrap();
        assert_eq!(compact.schema_version, "1");
        assert_eq!(compact.job_id, "demo__run-2");
        assert_eq!(compact.overall_status, "PASS");
        assert_eq!(compact.counts.total, 2);
        assert_eq!(compact.counts.passed, 2);
        assert_eq!(compact.counts.reused, 1);
        assert_eq!(compact.changed_files, vec!["src/main.rs"]);
        assert_eq!(compact.diff_stats.len(), 1);
        assert!(!compact.next_step_hints.is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_handoff_marks_exit_zero_worker_fail_as_overall_fail() {
        let base = std::env::temp_dir().join(format!(
            "autobots-handoff-worker-fail-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let handoff_dir = base.join("handoff");
        let run_log_dir = base.join("run-1");
        fs::create_dir_all(&handoff_dir).unwrap();
        fs::create_dir_all(&run_log_dir).unwrap();

        let task = TaskRecord {
            name: "t".to_string(),
            agent_name: "cinis".to_string(),
            model_name: "m".to_string(),
            prompt_version: "fnv1a:0123456789ab".to_string(),
            branch: "task/demo/t".to_string(),
            base_ref: "job/demo".to_string(),
            worktree: base.join("wt"),
            write_bounds: vec![".".to_string()],
            depends_on: None,
            attempts: 1,
            attempt_history: Vec::new(),
            stopped_reason: None,
            merge_note: None,
            merge_failed: false,
            skipped: false,
            reused: false,
            reused_from_run: None,
            duration_ms: 1000,
            telemetry: Telemetry::default(),
            run_result: RunResult {
                exit_code: Some(0),
                timed_out: false,
                duration_secs: 1,
                duration_ms: 1000,
                stdout: String::new(),
                stderr: String::new(),
            },
            audit: TaskAudit {
                secure: true,
                worker_status: "FAIL".to_string(),
                last_message: "Pi stream error: ECONNREFUSED".to_string(),
                out_of_bounds_files: Vec::new(),
                out_of_repo_refs: Vec::new(),
                branch_tampered: false,
                head_tampered: false,
                changed_files: Vec::new(),
            },
            test_result: None,
            test_result_label: None,
            process_label: None,
            diff_stat: String::new(),
            diff_patch: String::new(),
            commit_diff: String::new(),
            delegation_outcome: None,
            delegation_receipt: None,
            failure_info: None,
        };

        let report = HandoffReport {
            job_name: "demo".to_string(),
            job_dir: base.join("job"),
            run_number: 1,
            agent_name: "cinis".to_string(),
            model_name: "m".to_string(),
            prompt_version: "fnv1a:0123456789ab".to_string(),
            model_base_url: "http://127.0.0.1:8080/v1".to_string(),
            model_status: "skipped".to_string(),
            project_dir: base.join("proj"),
            root_sandbox_dir: String::new(),
            base_branch: "main".to_string(),
            job_branch: "job/demo".to_string(),
            dependency_mode: DependencyMode::Separate,
            resumed_from_run: None,
            resumed_from_log_dir: None,
            duration_ms: 1000,
            run_log_dir: run_log_dir.clone(),
            setup_stage: None,
            tasks: vec![task],
            extra_secrets: Vec::new(),
        };

        let (_md_path, _copy, summary) =
            write_handoff(&handoff_dir, &run_log_dir, &report).unwrap();
        assert_eq!(summary.task_failures, 1);
        assert_eq!(summary.overall_status, "FAIL");
        assert_ne!(summary.exit_code, 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn format_receipt_matches_contract_and_caps_at_five_lines() {
        let passed = format_receipt(&ReceiptInput {
            outcome: DelegationOutcome::Passed,
            file_count: 2,
            tests_passed: Some(14),
            tests_total: Some(14),
            public_api_note: "no public API change",
            review_level: "full",
            reasons: &[],
            unverified_checks: &[],
            branch: None,
        });
        assert_eq!(
            passed,
            "PASSED | 2 files | tests 14/14 | no public API change | review: full"
        );
        assert_eq!(passed.lines().count(), 1);

        let noisy_reasons = vec![
            "first failure\nwith extra line".to_string(),
            "second failure".to_string(),
            "third failure should be dropped".to_string(),
            "fourth failure should be dropped".to_string(),
        ];
        let returned = format_receipt(&ReceiptInput {
            outcome: DelegationOutcome::Returned,
            file_count: 1,
            tests_passed: Some(1),
            tests_total: Some(3),
            public_api_note: "public API changed",
            review_level: "full",
            reasons: &noisy_reasons,
            unverified_checks: &["module_links"],
            branch: Some("task/demo/t1"),
        });
        assert!(
            returned.lines().count() <= 5,
            "receipt exceeded 5 lines: {returned}"
        );
        assert!(returned
            .starts_with("RETURNED | 1 file | tests 1/3 | public API changed | review: full"));
        assert!(!returned.contains("third failure"));

        // Needs decision variant serializes cleanly.
        assert_eq!(
            serde_json::to_string(&DelegationOutcome::NeedsDecision).unwrap(),
            "\"NEEDS_DECISION\""
        );

        // Existing exit codes remain unchanged.
        assert_eq!(exit_code_for_status("PASS"), 0);
        assert_eq!(exit_code_for_status("ERROR"), 1);
        assert_eq!(exit_code_for_status("FAIL"), 2);
        assert_eq!(exit_code_for_status("UNSECURE"), 3);
        assert_eq!(exit_code_for_status("SETUP_FAILED"), 4);
    }

    #[test]
    fn failure_receipt_includes_structured_fields_and_respects_char_limit() {
        let info = FailureReceiptInfo {
            reason_code: "acceptance_test_failed".to_string(),
            failing_assertion: Some("assertion `left == right` failed: left=1 right=2".to_string()),
            files_touched: vec!["src/parser.rs".to_string(), "src/lexer.rs".to_string()],
            next_step: NextStep::Escalate,
            logs_path: Some("C:/logs/demo/tasks/task".to_string()),
            partial_diff_path: Some("C:/logs/demo/tasks/task/partial.diff".to_string()),
        };
        let receipt = format_receipt_with_limit(
            &ReceiptInput {
                outcome: DelegationOutcome::Returned,
                file_count: 2,
                tests_passed: Some(1),
                tests_total: Some(2),
                public_api_note: "no public API change",
                review_level: "full",
                reasons: &["test failed".to_string()],
                unverified_checks: &[],
                branch: None,
            },
            Some(&info),
            2000,
        );
        assert!(receipt.contains("code: acceptance_test_failed | next: escalate"));
        assert!(receipt.contains("assertion: assertion `left == right` failed"));
        assert!(receipt.contains("files: src/parser.rs, src/lexer.rs"));
        assert!(receipt.contains(
            "logs: C:/logs/demo/tasks/task | diff: C:/logs/demo/tasks/task/partial.diff"
        ));
        assert!(receipt.chars().count() <= 2000);
        assert!(receipt.lines().count() <= 5);

        // Enforce strict configurable limit.
        let capped = format_receipt_with_limit(
            &ReceiptInput {
                outcome: DelegationOutcome::Returned,
                file_count: 1,
                tests_passed: Some(0),
                tests_total: Some(1),
                public_api_note: "no public API change",
                review_level: "full",
                reasons: &[],
                unverified_checks: &[],
                branch: None,
            },
            Some(&info),
            120,
        );
        assert!(capped.chars().count() <= 120);
        assert!(capped.ends_with("..."));

        assert_eq!(
            recommend_next_step("security_violation", DelegationOutcome::Returned),
            NextStep::TakeOver
        );
        assert_eq!(
            recommend_next_step("needs_scope_expansion", DelegationOutcome::NeedsDecision),
            NextStep::Rescope
        );
        assert_eq!(
            recommend_next_step("acceptance_test_failed", DelegationOutcome::Returned),
            NextStep::Escalate
        );
        assert!(extract_failing_assertion(
            "running 1 test\ntest foo ... FAILED\n",
            "thread 'foo' panicked at src/lib.rs:4:5:\nassertion failed: x == 2"
        )
        .unwrap()
        .contains("panicked at"));
    }
}
