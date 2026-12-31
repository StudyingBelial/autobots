use crate::agents::{self, AgentInfo};
use crate::audit::{self, TaskAudit};
use crate::config::{
    effective_base_branch, effective_handoff_dir, effective_worktrees_root, load_config,
    resolve_config_path, sync_pi_models_json_ex, Config, DependencyMode,
};
use crate::context;
use crate::deps;
use crate::folder;
use crate::gate;
use crate::git;
use crate::handoff::{
    self, fmt_exit_pub, DelegationOutcome, HandoffReport, ReceiptInput, StageRecord, TaskRecord,
};
use crate::history::{self, AttemptSummary, RunSummary, TaskSummary};
use crate::job;
use crate::orchestrate::{self, CallbackConfig, JobState};
use crate::policy;
use crate::sandbox::{self, LineCallback, RunResult};
use crate::task_card::TaskCard;
use crate::telemetry::{self, Telemetry};
use crate::trust;
use chrono::Local;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

// --- run options ---

#[derive(Debug, Clone, Default)]
pub struct RunOptions<'a> {
    pub config_override: Option<&'a Path>,
    pub agent_override: Option<&'a str>,
    pub job_override: Option<&'a str>,
    pub branch_override: Option<&'a str>,
    pub handoff_override: Option<&'a str>,
    pub max_retries_override: Option<u32>,
    pub stop_on_override: Option<&'a [String]>,
    pub no_continue_session: bool,
    pub no_model_start: bool,
    pub shutdown_override: Option<bool>,
    pub non_interactive: bool,
    pub json_output: bool,
    pub on_complete_override: Option<&'a str>,
    pub sentinel_override: Option<&'a str>,
    pub webhook_override: Option<&'a str>,
    pub notify_override: Option<bool>,
    pub preallocated_run: Option<(u32, PathBuf)>,
}

#[derive(Debug, Clone, Default)]
pub struct ResumeOptions<'a> {
    pub config_override: Option<&'a Path>,
    pub target: Option<&'a str>,
    pub run_number: Option<u32>,
    pub log_dir_override: Option<&'a Path>,
    pub agent_override: Option<&'a str>,
    pub max_retries_override: Option<u32>,
    pub stop_on_override: Option<&'a [String]>,
    pub no_continue_session: bool,
    pub no_model_start: bool,
    pub shutdown_override: Option<bool>,
    pub non_interactive: bool,
    pub json_output: bool,
    pub on_complete_override: Option<&'a str>,
    pub sentinel_override: Option<&'a str>,
    pub webhook_override: Option<&'a str>,
    pub notify_override: Option<bool>,
    pub preallocated_run: Option<(u32, PathBuf)>,
}

// --- retry feedback helpers ---

#[derive(Debug, Clone)]
struct FailureAnalysis {
    kinds: Vec<&'static str>,
    reasons: Vec<String>,
}

fn classify_failure_kinds(
    run_result: &RunResult,
    test_result: Option<&RunResult>,
    task_audit: &TaskAudit,
) -> FailureAnalysis {
    let mut kinds = Vec::new();
    let mut reasons = Vec::new();

    if run_result.timed_out {
        kinds.push("timeout");
        reasons.push(format!(
            "task process timed out after {}s",
            run_result.duration_secs
        ));
    } else if !run_result.success() {
        kinds.push("process_failed");
        let code = run_result
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "terminated".to_string());
        reasons.push(format!("task process failed (exit {code})"));
    }

    if let Some(tr) = test_result {
        if tr.timed_out {
            if !kinds.contains(&"timeout") {
                kinds.push("timeout");
            }
            kinds.push("test_failed");
            reasons.push(format!("test_cmd timed out after {}s", tr.duration_secs));
        } else if !tr.success() {
            kinds.push("test_failed");
            let code = tr
                .exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "terminated".to_string());
            reasons.push(format!("test_cmd failed (exit {code})"));
        }
    }

    if !task_audit.secure {
        kinds.push("unsecure");
        let mut details = Vec::new();
        if !task_audit.out_of_bounds_files.is_empty() {
            details.push(format!(
                "out-of-bounds files: {}",
                task_audit.out_of_bounds_files.join(", ")
            ));
        }
        if !task_audit.out_of_repo_refs.is_empty() {
            details.push(format!(
                "out-of-repo refs: {}",
                task_audit.out_of_repo_refs.join(", ")
            ));
        }
        if task_audit.branch_tampered {
            details.push("branch tampered".to_string());
        }
        if task_audit.head_tampered {
            details.push("HEAD commit tampered".to_string());
        }
        if details.is_empty() {
            reasons.push("security audit flagged UNSECURE changes".to_string());
        } else {
            reasons.push(format!(
                "security audit flagged UNSECURE ({})",
                details.join("; ")
            ));
        }
    }

    match task_audit.worker_status.as_str() {
        "PASS" => {}
        "FAIL" => {
            kinds.push("worker_fail");
            reasons.push("worker reported STATUS: FAIL".to_string());
        }
        "BLOCKED" => {
            kinds.push("blocked");
            reasons.push("worker reported STATUS: BLOCKED".to_string());
        }
        other => {
            kinds.push("worker_unknown");
            reasons.push(format!("worker did not report STATUS: PASS (got {other})"));
        }
    }

    FailureAnalysis { kinds, reasons }
}

fn should_skip_test_cmd(task_audit: &TaskAudit) -> bool {
    !task_audit.secure
}

fn never_retry_reason(kinds: &[&'static str]) -> Option<&'static str> {
    if kinds.contains(&"unsecure") {
        Some("UNSECURE results are never retried")
    } else {
        None
    }
}

// --- delegated task retry & receipt helpers (step 2.5) ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum DelegatedRetryDecision {
    Passed,
    RetryFresh,
    ReturnNoRetry(Vec<String>),
    ReturnExhausted(Vec<String>),
}

fn single_line_clean(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_string()
}

fn format_two_line_reason(primary: &str, detail: &str) -> Vec<String> {
    let l1 = single_line_clean(primary);
    let l2 = single_line_clean(detail);
    vec![
        if l1.is_empty() {
            "delegated gate failed".to_string()
        } else {
            l1
        },
        if l2.is_empty() {
            "branch left unmerged for frontier review".to_string()
        } else {
            l2
        },
    ]
}

fn decide_delegated_retry_action(
    attempt: u32,
    max_attempts: u32,
    security_or_protected: bool,
    reasons: &[String],
) -> DelegatedRetryDecision {
    if reasons.is_empty() {
        return DelegatedRetryDecision::Passed;
    }
    let first_err = reasons
        .first()
        .map(String::as_str)
        .unwrap_or("gate check failed");
    if security_or_protected {
        return DelegatedRetryDecision::ReturnNoRetry(format_two_line_reason(
            &format!("security violation: {first_err}"),
            "returned immediately with no retry; branch left unmerged",
        ));
    }
    if attempt < max_attempts {
        return DelegatedRetryDecision::RetryFresh;
    }
    DelegatedRetryDecision::ReturnExhausted(format_two_line_reason(
        first_err,
        &format!("failed after {attempt} attempts (1 fresh retry); branch left unmerged"),
    ))
}

fn extract_first_failing_error(test_result: Option<&RunResult>, reasons: &[String]) -> String {
    if let Some(tr) = test_result {
        if !tr.success() {
            for stream in [&tr.stderr, &tr.stdout] {
                for line in stream.lines() {
                    let t = line.trim();
                    let lower = t.to_ascii_lowercase();
                    if lower.starts_with("error")
                        || lower.contains("failed")
                        || lower.contains("assertion")
                        || lower.contains("panicked")
                    {
                        return single_line_clean(t);
                    }
                }
            }
            for stream in [&tr.stderr, &tr.stdout] {
                if let Some(first_non_empty) = stream.lines().map(str::trim).find(|l| !l.is_empty())
                {
                    return single_line_clean(first_non_empty);
                }
            }
        }
    }
    reasons
        .first()
        .map(|s| single_line_clean(s))
        .unwrap_or_else(|| "acceptance check failed".to_string())
}

fn build_delegated_retry_feedback(card: &TaskCard, diff_patch: &str, first_error: &str) -> String {
    let card_json = serde_json::to_string_pretty(card).unwrap_or_else(|_| "{}".to_string());
    let diff_body = tail_lines_capped(diff_patch, 200);
    let mut fb = String::new();
    fb.push_str("# Fresh Retry (Attempt 2 of 2)\n\n");
    fb.push_str("Your previous attempt failed. Start fresh using only the card, current diff, and first failing error below.\n\n");
    fb.push_str("## Task Card\n```json\n");
    fb.push_str(&card_json);
    fb.push_str("\n```\n\n");
    fb.push_str("## Current Diff\n```diff\n");
    if diff_body.is_empty() {
        fb.push_str("(no diff yet)\n");
    } else {
        fb.push_str(&diff_body);
        fb.push('\n');
    }
    fb.push_str("```\n\n");
    fb.push_str("## First Failing Error\n```text\n");
    fb.push_str(first_error);
    fb.push_str("\n```\n\n");
    fb.push_str(
        "Fix the root cause strictly inside `write_bounds` without modifying protected files. ",
    );
    fb.push_str(
        "End your final message with `STATUS: PASS`, `STATUS: FAIL`, or `STATUS: BLOCKED`.\n",
    );
    fb
}

fn matching_stop_condition<'a>(kinds: &[&'static str], stop_on: &'a [String]) -> Option<&'a str> {
    for cond in stop_on {
        if kinds.iter().any(|k| *k == cond.as_str()) {
            return Some(cond.as_str());
        }
    }
    None
}

fn tail_lines_capped(text: &str, max_lines: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() <= max_lines {
        trimmed.to_string()
    } else {
        let omitted = lines.len() - max_lines;
        format!(
            "... ({omitted} earlier line(s) omitted)\n{}",
            lines[lines.len() - max_lines..].join("\n")
        )
    }
}

fn build_retry_feedback(
    task_name: &str,
    next_attempt: u32,
    max_attempts: u32,
    write_bounds: &[String],
    analysis: &FailureAnalysis,
    run_result: &RunResult,
    test_result: Option<&RunResult>,
    task_audit: &TaskAudit,
    diff_stat: &str,
    diff_patch: &str,
) -> String {
    let mut fb = String::new();
    fb.push_str(&format!(
        "# Retry Feedback for Task '{task_name}' (Attempt {next_attempt} of {max_attempts})\n\n"
    ));
    fb.push_str("Your previous attempt did not pass. Fix every issue below.\n\n");
    fb.push_str("## Failure Reasons\n");
    for r in &analysis.reasons {
        fb.push_str(&format!("- {r}\n"));
    }
    fb.push_str(&format!(
        "\n## Allowed Write Bounds\n{}\n",
        write_bounds
            .iter()
            .map(|b| format!("- `{b}`"))
            .collect::<Vec<_>>()
            .join("\n")
    ));

    if !task_audit.secure {
        fb.push_str("\n## Security Violations (MUST FIX)\n");
        if task_audit.branch_tampered {
            fb.push_str("- You changed the git branch. Do not switch branches.\n");
        }
        if task_audit.head_tampered {
            fb.push_str("- You changed HEAD (e.g. committed or reset). Do not modify HEAD.\n");
        }
        for f in &task_audit.out_of_bounds_files {
            fb.push_str(&format!("- Revert/remove out-of-bounds file: `{f}`\n"));
        }
        for r in &task_audit.out_of_repo_refs {
            fb.push_str(&format!("- Do not access out-of-repo path: `{r}`\n"));
        }
    }

    let ds = diff_stat.trim();
    if !ds.is_empty() {
        fb.push_str("\n## Current git diff --stat\n```text\n");
        fb.push_str(ds);
        fb.push_str("\n```\n");
    }

    let dp = tail_lines_capped(diff_patch, 120);
    if !dp.is_empty() {
        fb.push_str("\n## Current git diff (excerpt)\n```diff\n");
        fb.push_str(&dp);
        fb.push_str("\n```\n");
    }

    if let Some(tr) = test_result {
        fb.push_str(&format!("\n## Test Output ({})\n", fmt_exit_pub(tr)));
        let t_out = tail_lines_capped(&tr.stdout, 60);
        if !t_out.is_empty() {
            fb.push_str("### stdout\n```text\n");
            fb.push_str(&t_out);
            fb.push_str("\n```\n");
        }
        let t_err = tail_lines_capped(&tr.stderr, 60);
        if !t_err.is_empty() {
            fb.push_str("### stderr\n```text\n");
            fb.push_str(&t_err);
            fb.push_str("\n```\n");
        }
    }

    let msg_tail = tail_lines_capped(&task_audit.last_message, 40);
    if !msg_tail.is_empty() {
        fb.push_str("\n## Previous Assistant Output (excerpt)\n```text\n");
        fb.push_str(&msg_tail);
        fb.push_str("\n```\n");
    }

    let err_tail = tail_lines_capped(&run_result.stderr, 30);
    if !err_tail.is_empty() {
        fb.push_str("\n## Previous Process stderr (excerpt)\n```text\n");
        fb.push_str(&err_tail);
        fb.push_str("\n```\n");
    }

    fb.push_str("\n## Instructions\n");
    fb.push_str("Fix the root cause while staying strictly inside the allowed write bounds. ");
    fb.push_str("End your final message with exactly one of: `STATUS: PASS`, `STATUS: FAIL`, or `STATUS: BLOCKED`.\n");
    fb
}

fn build_resume_feedback(
    prev_run: u32,
    prev_task: &TaskSummary,
    prev_log_dir: Option<&Path>,
) -> String {
    let mut fb = String::new();
    fb.push_str(&format!(
        "# Resumed Task Context (Previous Run: run-{prev_run})\n\n"
    ));
    fb.push_str("This task is being re-run on a clean worktree because it did not pass cleanly in the previous run.\n\n");
    fb.push_str("## Previous Run Result\n");
    fb.push_str(&format!("- Process: {}\n", prev_task.process));
    fb.push_str(&format!("- Worker status: {}\n", prev_task.worker_status));
    fb.push_str(&format!("- Security: {}\n", prev_task.security));
    fb.push_str(&format!("- Test: {}\n", prev_task.test_result));
    if let Some(ref note) = prev_task.merge_note {
        fb.push_str(&format!("- Dependency note: {note}\n"));
    }
    if let Some(ref reason) = prev_task.stopped_reason {
        fb.push_str(&format!("- Retry stopped: {reason}\n"));
    }

    if let Some(last_attempt) = prev_task.attempt_history.last() {
        if !last_attempt.failure_reasons.is_empty() {
            fb.push_str("\n## Failure Reasons\n");
            for r in &last_attempt.failure_reasons {
                fb.push_str(&format!("- {r}\n"));
            }
        }
    }

    if let Some(log_dir) = prev_log_dir {
        let task_dir = log_dir.join("tasks").join(&prev_task.name);
        for (label, file_name) in [
            ("Previous test stdout", "test_stdout.log"),
            ("Previous test stderr", "test_stderr.log"),
            ("Previous agent stderr", "stderr.log"),
        ] {
            let path = task_dir.join(file_name);
            if let Ok(content) = fs::read_to_string(&path) {
                let tail = tail_lines_capped(&content, 40);
                if !tail.is_empty() {
                    fb.push_str(&format!("\n## {label} (excerpt)\n```text\n{tail}\n```\n"));
                }
            }
        }
    }

    fb.push_str("\n## Instructions\n");
    fb.push_str("Follow the task instructions on this clean worktree, avoid repeating the previous failure, and end with `STATUS: PASS`, `STATUS: FAIL`, or `STATUS: BLOCKED`.\n");
    fb
}

fn archive_file_if_exists(src: &Path, dst: &Path) {
    if src.is_file() {
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::copy(src, dst);
    }
}

fn resolve_agent_by_name(
    list: &[AgentInfo],
    agents_dir: &Path,
    name: &str,
) -> Result<AgentInfo, String> {
    let trimmed = name.trim();
    list.iter()
        .find(|a| a.name.eq_ignore_ascii_case(trimmed))
        .cloned()
        .ok_or_else(|| format!("Agent '{name}' not found in {}", agents_dir.display()))
}

fn ensure_agents_list(
    agents_dir: &Path,
    extra_agents_dirs: &[String],
    quiet: bool,
) -> Result<Vec<AgentInfo>, String> {
    let mut list = agents::list_agents_multi(agents_dir, extra_agents_dirs);
    if list.is_empty() {
        let _ = agents::sync_packaged_agents_ex(agents_dir, false, quiet)?;
        list = agents::list_agents_multi(agents_dir, extra_agents_dirs);
    }
    if list.is_empty() {
        return Err(format!("No agents found in {}", agents_dir.display()));
    }
    Ok(list)
}

fn resolve_provider_and_model(
    cfg_provider: &str,
    cfg_model: &str,
    task_provider: Option<&str>,
    task_model: Option<&str>,
) -> (String, String) {
    let provider = task_provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg_provider)
        .to_string();
    let model = task_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg_model)
        .to_string();
    (provider, model)
}

fn resolve_stop_on<'a>(
    cli_override: Option<&'a [String]>,
    task_override: Option<&'a [String]>,
    job_override: Option<&'a [String]>,
    cfg_default: &'a [String],
) -> Vec<String> {
    if let Some(c) = cli_override {
        return c.to_vec();
    }
    if let Some(t) = task_override {
        return t.to_vec();
    }
    if let Some(j) = job_override {
        return j.to_vec();
    }
    cfg_default.to_vec()
}

fn resolve_task_agents(
    cfg: &Config,
    loaded: &job::LoadedJob,
    cli_agent: Option<&str>,
    non_interactive: bool,
    quiet: bool,
) -> Result<(AgentInfo, BTreeMap<String, AgentInfo>), String> {
    let all_agents = ensure_agents_list(Path::new(&cfg.agents_dir), &cfg.extra_agents_dirs, quiet)?;
    let all_tasks_have_agent = loaded.tasks.iter().all(|t| t.agent.is_some());

    let default_override = cli_agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            loaded
                .agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    let default_agent = if let Some(name) = default_override {
        resolve_agent_by_name(&all_agents, Path::new(&cfg.agents_dir), name)?
    } else if all_tasks_have_agent {
        let first_name = loaded.tasks[0].agent.as_deref().unwrap_or("");
        resolve_agent_by_name(&all_agents, Path::new(&cfg.agents_dir), first_name)?
    } else {
        select_agent(
            Path::new(&cfg.agents_dir),
            &cfg.extra_agents_dirs,
            None,
            non_interactive,
            quiet,
        )?
    };

    let mut per_task = BTreeMap::new();
    for task in &loaded.tasks {
        let agent = match task.agent.as_deref() {
            Some(name) => resolve_agent_by_name(&all_agents, Path::new(&cfg.agents_dir), name)?,
            None => default_agent.clone(),
        };
        per_task.insert(task.name.clone(), agent);
    }
    Ok((default_agent, per_task))
}

fn select_previous_run(
    cfg: &Config,
    target: Option<&str>,
    run_number: Option<u32>,
    log_dir_override: Option<&Path>,
    non_interactive: bool,
) -> Result<(RunSummary, Option<PathBuf>), String> {
    if let Some(dir) = log_dir_override {
        let summary_path = dir.join("summary.json");
        let raw = fs::read_to_string(&summary_path)
            .map_err(|e| format!("Failed to read {}: {e}", summary_path.display()))?;
        let summary: RunSummary = serde_json::from_str(&raw)
            .map_err(|e| format!("Invalid JSON in {}: {e}", summary_path.display()))?;
        return Ok((summary, Some(dir.to_path_buf())));
    }

    if let Some(t) = target {
        let trimmed = t.trim().trim_matches('"');
        let as_path = Path::new(trimmed);
        if as_path.is_dir() && as_path.join("summary.json").is_file() {
            let summary_path = as_path.join("summary.json");
            let raw = fs::read_to_string(&summary_path)
                .map_err(|e| format!("Failed to read {}: {e}", summary_path.display()))?;
            let summary: RunSummary = serde_json::from_str(&raw)
                .map_err(|e| format!("Invalid JSON in {}: {e}", summary_path.display()))?;
            return Ok((summary, Some(as_path.to_path_buf())));
        }
        if as_path.is_file()
            && as_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("summary.json"))
                .unwrap_or(false)
        {
            let raw = fs::read_to_string(as_path)
                .map_err(|e| format!("Failed to read {}: {e}", as_path.display()))?;
            let summary: RunSummary = serde_json::from_str(&raw)
                .map_err(|e| format!("Invalid JSON in {}: {e}", as_path.display()))?;
            return Ok((summary, as_path.parent().map(Path::to_path_buf)));
        }
    }

    let runs = history::collect_runs(Path::new(&cfg.logs_dir));
    if runs.is_empty() {
        return Err("No run history found to resume.".to_string());
    }

    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
        let matching: Vec<&RunSummary> = runs
            .iter()
            .filter(|r| r.job_name.eq_ignore_ascii_case(t))
            .collect();
        if matching.is_empty() {
            return Err(format!("No previous runs found for job '{t}'."));
        }
        let chosen = if let Some(rn) = run_number {
            matching
                .into_iter()
                .find(|r| r.run_number == rn)
                .ok_or_else(|| format!("Run #{rn} not found for job '{t}'."))?
        } else {
            matching[0]
        };
        let log_dir = (!chosen.log_dir.trim().is_empty()).then(|| PathBuf::from(&chosen.log_dir));
        return Ok((chosen.clone(), log_dir));
    }

    if let Some(idx) = run_number {
        let i = idx as usize;
        if i == 0 || i > runs.len() {
            return Err(format!(
                "History index {idx} out of range (1..={}).",
                runs.len()
            ));
        }
        let chosen = runs[i - 1].clone();
        let log_dir = (!chosen.log_dir.trim().is_empty()).then(|| PathBuf::from(&chosen.log_dir));
        return Ok((chosen, log_dir));
    }

    if non_interactive {
        return Err("Missing job name, --run, or --log-dir in non-interactive mode.".to_string());
    }

    println!("\n=== SELECT RUN TO RESUME ===");
    history::print_runs(&runs);
    let choice = prompt_line("Select run number");
    let idx: usize = choice
        .parse()
        .map_err(|_| "Invalid run selection.".to_string())?;
    if idx == 0 || idx > runs.len() {
        return Err("Run selection out of range.".to_string());
    }
    let chosen = runs[idx - 1].clone();
    let log_dir = (!chosen.log_dir.trim().is_empty()).then(|| PathBuf::from(&chosen.log_dir));
    Ok((chosen, log_dir))
}

fn empty_run_result() -> RunResult {
    RunResult {
        exit_code: None,
        timed_out: false,
        duration_secs: 0,
        duration_ms: 0,
        stdout: String::new(),
        stderr: String::new(),
    }
}

fn empty_audit(worker_status: &str) -> TaskAudit {
    TaskAudit {
        secure: true,
        worker_status: worker_status.to_string(),
        last_message: String::new(),
        out_of_bounds_files: Vec::new(),
        out_of_repo_refs: Vec::new(),
        branch_tampered: false,
        head_tampered: false,
        changed_files: Vec::new(),
    }
}

macro_rules! log_line {
    ($quiet:expr, $($arg:tt)*) => {
        if $quiet {
            eprintln!($($arg)*);
        } else {
            println!($($arg)*);
        }
    };
}

// --- interactive helpers ---

fn prompt_line(label: &str) -> String {
    print!("{label}: ");
    let _ = io::stdout().flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
    s.trim().to_string()
}

fn prompt_line_default(label: &str, default_val: &str) -> String {
    if default_val.is_empty() {
        print!("{label}: ");
    } else {
        print!("{label} [{default_val}]: ");
    }
    let _ = io::stdout().flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
    let trimmed = s.trim().trim_matches('"');
    if trimmed.is_empty() {
        default_val.to_string()
    } else {
        trimmed.to_string()
    }
}

fn prompt_yes_no(label: &str, default_yes: bool) -> bool {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{label} {hint}: ");
    let _ = io::stdout().flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
    match s.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        "" => default_yes,
        _ => default_yes,
    }
}

fn select_agent(
    agents_dir: &Path,
    extra_agents_dirs: &[String],
    override_name: Option<&str>,
    non_interactive: bool,
    quiet: bool,
) -> Result<AgentInfo, String> {
    let mut list = agents::list_agents_multi(agents_dir, extra_agents_dirs);
    if list.is_empty() {
        let _ = agents::sync_packaged_agents_ex(agents_dir, false, quiet)?;
        list = agents::list_agents_multi(agents_dir, extra_agents_dirs);
    }
    if list.is_empty() {
        return Err(format!("No agents found in {}", agents_dir.display()));
    }

    if let Some(name) = override_name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return list
                .into_iter()
                .find(|a| a.name.eq_ignore_ascii_case(trimmed))
                .ok_or_else(|| format!("Agent '{name}' not found in {}", agents_dir.display()));
        }
    }

    if non_interactive {
        return Err("Missing required --agent flag in non-interactive mode.".to_string());
    }

    println!("\n=== SELECT AGENT ===");
    for (idx, a) in list.iter().enumerate() {
        println!("{}", agents::format_agent_line(idx, a));
    }
    let choice = prompt_line("Select agent");
    let num: usize = choice
        .parse()
        .map_err(|_| "Invalid agent selection.".to_string())?;
    if num == 0 || num > list.len() {
        return Err("Agent selection out of range.".to_string());
    }
    Ok(list.remove(num - 1))
}

// --- model init and health ---

fn probe_endpoint(url: &str) -> (bool, Option<String>, u128) {
    let start = Instant::now();
    let out = Command::new("curl.exe")
        .args([
            "-sS",
            "-o",
            "NUL",
            "-w",
            "%{http_code}",
            "--max-time",
            "3",
            url,
        ])
        .output();
    let elapsed = start.elapsed().as_millis();
    match out {
        Ok(o) => {
            let code = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let http_ok = code.starts_with('2') || code.starts_with('3');
            let status_code = if code.is_empty() || code == "000" {
                None
            } else {
                Some(code)
            };
            (o.status.success() && http_ok, status_code, elapsed)
        }
        Err(_) => (false, None, elapsed),
    }
}

fn probe_health(url: &str) -> bool {
    probe_endpoint(url).0
}

pub fn check_model_health(cfg: &Config) -> Result<(), String> {
    let model = if cfg.model_name.trim().is_empty() {
        "(unset)"
    } else {
        cfg.model_name.trim()
    };
    println!("Model:     {model}");
    println!("Base URL:  {}", cfg.model_base_url);

    let health_url = cfg.model_health_url.trim();
    if !health_url.is_empty() {
        let (ok, code, ms) = probe_endpoint(health_url);
        if ok {
            println!(
                "Health:    OK (HTTP {}, {}ms) -> {}",
                code.unwrap_or_else(|| "200".to_string()),
                ms,
                health_url
            );
            return Ok(());
        }
        match code {
            Some(c) => println!("Health:    HTTP {c} ({ms}ms) -> {health_url}"),
            None => println!("Health:    UNREACHABLE ({ms}ms) -> {health_url}"),
        }
    }

    let models_url = format!("{}/models", cfg.model_base_url.trim_end_matches('/'));
    let (ok, code, ms) = probe_endpoint(&models_url);
    if ok {
        println!(
            "Models:    OK (HTTP {}, {}ms) -> {}",
            code.unwrap_or_else(|| "200".to_string()),
            ms,
            models_url
        );
        return Ok(());
    }
    match code {
        Some(c) => println!("Models:    HTTP {c} ({ms}ms) -> {models_url}"),
        None => println!("Models:    UNREACHABLE ({ms}ms) -> {models_url}"),
    }

    Err("Model server is not reachable.".to_string())
}

pub fn check_model_health_json(cfg: &Config) -> serde_json::Value {
    let model = if cfg.model_name.trim().is_empty() {
        "(unset)"
    } else {
        cfg.model_name.trim()
    };
    let health_url = cfg.model_health_url.trim();
    if !health_url.is_empty() {
        let (ok, code, ms) = probe_endpoint(health_url);
        if ok {
            return serde_json::json!({
                "ok": true,
                "model": model,
                "base_url": cfg.model_base_url,
                "checked_url": health_url,
                "http_code": code,
                "latency_ms": ms,
            });
        }
    }
    let models_url = format!("{}/models", cfg.model_base_url.trim_end_matches('/'));
    let (ok, code, ms) = probe_endpoint(&models_url);
    serde_json::json!({
        "ok": ok,
        "model": model,
        "base_url": cfg.model_base_url,
        "checked_url": models_url,
        "http_code": code,
        "latency_ms": ms,
    })
}

fn run_model_unload(cfg: &Config, model_status: &str, quiet: bool) {
    let cmd_str = cfg.model_unload_cmd.trim();
    if cmd_str.is_empty() || model_status == "skipped_by_flag" {
        return;
    }
    log_line!(quiet, "Running model_unload_cmd...");
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            cmd_str,
        ])
        .status();
    match status {
        Ok(s) if s.success() => log_line!(quiet, "Model unload command completed."),
        Ok(s) => eprintln!("WARNING: model_unload_cmd exited with code {:?}.", s.code()),
        Err(e) => eprintln!("WARNING: Failed to run model_unload_cmd: {e}"),
    }
}

fn schedule_shutdown(delay_secs: u64, quiet: bool) {
    let status = Command::new("shutdown")
        .args(["/s", "/t", &delay_secs.to_string()])
        .status();
    match status {
        Ok(s) if s.success() => {
            log_line!(
                quiet,
                "System shutdown scheduled in {delay_secs}s. Cancel with: shutdown /a"
            );
        }
        _ => {
            eprintln!("WARNING: Failed to schedule system shutdown.");
        }
    }
}

fn ensure_model_ready(cfg: &Config, skip: bool, quiet: bool) -> Result<String, String> {
    if skip {
        return Ok("skipped_by_flag".to_string());
    }
    let health_url = cfg.model_health_url.trim();
    if health_url.is_empty() {
        return Ok("health_check_skipped".to_string());
    }
    if probe_health(health_url) {
        log_line!(
            quiet,
            "Model server already running at {}",
            cfg.model_base_url
        );
        return Ok("already_running".to_string());
    }
    let loader = cfg.model_load_bat.trim();
    if loader.is_empty() {
        return Err(format!(
            "Model server is not reachable at {health_url} and model_load_bat is not configured."
        ));
    }
    let loader_path = Path::new(loader);
    if !loader_path.is_file() {
        return Err(format!("Model loader not found: {}", loader_path.display()));
    }

    log_line!(quiet, "Launching model loader: {}", loader_path.display());
    let work_dir = loader_path
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());
    let loader_str = loader_path.to_string_lossy().to_string();
    let ps_cmd = "Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','call',('\"' + $env:AUTOBOTS_MODEL_LOADER + '\"')) -WorkingDirectory $env:AUTOBOTS_MODEL_WORKDIR";
    let launched = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", ps_cmd])
        .env("AUTOBOTS_MODEL_LOADER", &loader_str)
        .env("AUTOBOTS_MODEL_WORKDIR", &work_dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !launched {
        return Err("Failed to launch model loader window.".to_string());
    }

    let timeout = Duration::from_secs(cfg.model_start_timeout);
    let start = Instant::now();
    if !quiet {
        print!("Waiting for model server");
        let _ = io::stdout().flush();
    } else {
        eprint!("Waiting for model server");
        let _ = io::stderr().flush();
    }
    while start.elapsed() < timeout {
        if probe_health(health_url) {
            if !quiet {
                println!("\nModel server ready at {}", cfg.model_base_url);
            } else {
                eprintln!("\nModel server ready at {}", cfg.model_base_url);
            }
            return Ok("started_by_orchestrator".to_string());
        }
        if !quiet {
            print!(".");
            let _ = io::stdout().flush();
        } else {
            eprint!(".");
            let _ = io::stderr().flush();
        }
        thread::sleep(Duration::from_secs(2));
    }
    if !quiet {
        println!();
    } else {
        eprintln!();
    }
    Err(format!(
        "Model server startup timed out after {}s.",
        cfg.model_start_timeout
    ))
}

// --- run directory ---

fn allocate_run_dir(logs_root: &Path, job_name: &str) -> Result<(u32, PathBuf), String> {
    let now = Local::now();
    let parent = logs_root
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string())
        .join(job_name);
    fs::create_dir_all(&parent)
        .map_err(|e| format!("Failed to create log parent {}: {e}", parent.display()))?;
    let mut run_number: u32 = 1;
    loop {
        let candidate = parent.join(run_number.to_string());
        if fs::create_dir(&candidate).is_ok() {
            return Ok((run_number, candidate));
        }
        run_number += 1;
    }
}

// --- orchestration ---

pub fn detach_run(opts: &RunOptions<'_>) -> Result<JobState, String> {
    let cfg_path = resolve_config_path(opts.config_override)?;
    let cfg = load_config(&cfg_path)?;

    let job_input = opts
        .job_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Missing required job name, path, or --spec for detached run.".to_string()
        })?;
    let job_dir = job::resolve_job_dir(job_input, Path::new(&cfg.jobs_dir))?;
    let loaded = job::load_job(&job_dir)?;

    let report = orchestrate::validate_job(
        &cfg,
        Some(&job_dir.to_string_lossy()),
        None,
        opts.agent_override,
        opts.branch_override,
        opts.handoff_override,
    );
    if !report.valid {
        return Err(format!(
            "Job validation failed before detach: {}",
            report.errors.join("; ")
        ));
    }

    let has_default_agent = opts
        .agent_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            loaded
                .agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .is_some();
    if !has_default_agent && !loaded.tasks.iter().all(|t| t.agent.is_some()) {
        return Err(
            "Missing required --agent (or per-task agent) for detached non-interactive run."
                .to_string(),
        );
    }

    let (run_number, run_log_dir) = allocate_run_dir(Path::new(&cfg.logs_dir), &loaded.name)?;
    let mut state = JobState::new(
        &loaded.name,
        &loaded.job_dir,
        run_number,
        &run_log_dir,
        loaded.tasks.len(),
    );
    state.pid = None;
    orchestrate::write_job_state(&run_log_dir, &state)?;

    let mut args = Vec::new();
    if let Some(cp) = opts.config_override {
        args.push("--config".to_string());
        args.push(cp.to_string_lossy().to_string());
    }
    args.push("run".to_string());
    args.push("--job".to_string());
    args.push(
        git::strip_win_prefix(&loaded.job_dir)
            .to_string_lossy()
            .to_string(),
    );
    args.push("--non-interactive".to_string());
    args.push("--worker-run-dir".to_string());
    args.push(
        git::strip_win_prefix(&run_log_dir)
            .to_string_lossy()
            .to_string(),
    );
    args.push("--worker-run-number".to_string());
    args.push(run_number.to_string());

    if let Some(v) = opts.agent_override {
        args.push("--agent".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.branch_override {
        args.push("--branch".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.handoff_override {
        args.push("--handoff".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.max_retries_override {
        args.push("--max-retries".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.stop_on_override {
        args.push("--stop-on".to_string());
        args.push(if v.is_empty() {
            "none".to_string()
        } else {
            v.join(",")
        });
    }
    if opts.no_continue_session {
        args.push("--no-continue-session".to_string());
    }
    if opts.no_model_start {
        args.push("--no-model-start".to_string());
    }
    match opts.shutdown_override {
        Some(true) => args.push("--shutdown".to_string()),
        Some(false) => args.push("--no-shutdown".to_string()),
        None => {}
    }
    if let Some(v) = opts.on_complete_override {
        args.push("--on-complete".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.sentinel_override {
        args.push("--sentinel".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.webhook_override {
        args.push("--webhook".to_string());
        args.push(v.to_string());
    }
    match opts.notify_override {
        Some(true) => args.push("--notify".to_string()),
        Some(false) => args.push("--no-notify".to_string()),
        None => {}
    }

    match orchestrate::spawn_detached_worker(&args, &run_log_dir) {
        Ok(pid) => {
            state.pid = Some(pid);
            state.touch();
            orchestrate::write_job_state(&run_log_dir, &state)?;
            Ok(state)
        }
        Err(e) => {
            state.state = "error".to_string();
            state.error = Some(e.clone());
            state.exit_code = Some(history::EXIT_ERROR);
            state.touch();
            let _ = orchestrate::write_job_state(&run_log_dir, &state);
            Err(e)
        }
    }
}

pub fn detach_resume(opts: &ResumeOptions<'_>) -> Result<JobState, String> {
    let cfg_path = resolve_config_path(opts.config_override)?;
    let cfg = load_config(&cfg_path)?;
    let (prev_summary, prev_log_dir) = select_previous_run(
        &cfg,
        opts.target,
        opts.run_number,
        opts.log_dir_override,
        true,
    )?;

    let job_input =
        if !prev_summary.job_dir.trim().is_empty() && Path::new(&prev_summary.job_dir).is_dir() {
            prev_summary.job_dir.clone()
        } else {
            prev_summary.job_name.clone()
        };
    let job_dir = job::resolve_job_dir(&job_input, Path::new(&cfg.jobs_dir))?;
    let loaded = job::load_job(&job_dir)?;

    let (run_number, run_log_dir) = allocate_run_dir(Path::new(&cfg.logs_dir), &loaded.name)?;
    let mut state = JobState::new(
        &loaded.name,
        &loaded.job_dir,
        run_number,
        &run_log_dir,
        loaded.tasks.len(),
    );
    state.pid = None;
    orchestrate::write_job_state(&run_log_dir, &state)?;

    let mut args = Vec::new();
    if let Some(cp) = opts.config_override {
        args.push("--config".to_string());
        args.push(cp.to_string_lossy().to_string());
    }
    args.push("resume".to_string());
    if let Some(ref pld) = prev_log_dir {
        args.push("--log-dir".to_string());
        args.push(git::strip_win_prefix(pld).to_string_lossy().to_string());
    } else {
        args.push(prev_summary.job_name.clone());
        args.push("--run".to_string());
        args.push(prev_summary.run_number.to_string());
    }
    args.push("--non-interactive".to_string());
    args.push("--worker-run-dir".to_string());
    args.push(
        git::strip_win_prefix(&run_log_dir)
            .to_string_lossy()
            .to_string(),
    );
    args.push("--worker-run-number".to_string());
    args.push(run_number.to_string());

    if let Some(v) = opts.agent_override {
        args.push("--agent".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.max_retries_override {
        args.push("--max-retries".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.stop_on_override {
        args.push("--stop-on".to_string());
        args.push(if v.is_empty() {
            "none".to_string()
        } else {
            v.join(",")
        });
    }
    if opts.no_continue_session {
        args.push("--no-continue-session".to_string());
    }
    if opts.no_model_start {
        args.push("--no-model-start".to_string());
    }
    match opts.shutdown_override {
        Some(true) => args.push("--shutdown".to_string()),
        Some(false) => args.push("--no-shutdown".to_string()),
        None => {}
    }
    if let Some(v) = opts.on_complete_override {
        args.push("--on-complete".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.sentinel_override {
        args.push("--sentinel".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = opts.webhook_override {
        args.push("--webhook".to_string());
        args.push(v.to_string());
    }
    match opts.notify_override {
        Some(true) => args.push("--notify".to_string()),
        Some(false) => args.push("--no-notify".to_string()),
        None => {}
    }

    match orchestrate::spawn_detached_worker(&args, &run_log_dir) {
        Ok(pid) => {
            state.pid = Some(pid);
            state.touch();
            orchestrate::write_job_state(&run_log_dir, &state)?;
            Ok(state)
        }
        Err(e) => {
            state.state = "error".to_string();
            state.error = Some(e.clone());
            state.exit_code = Some(history::EXIT_ERROR);
            state.touch();
            let _ = orchestrate::write_job_state(&run_log_dir, &state);
            Err(e)
        }
    }
}

pub fn record_worker_error(
    config_override: Option<&Path>,
    run_log_dir: &Path,
    run_number: u32,
    on_complete_override: Option<&str>,
    sentinel_override: Option<&str>,
    webhook_override: Option<&str>,
    notify_override: Option<bool>,
    err: &str,
) {
    let mut state = orchestrate::read_job_state(run_log_dir)
        .unwrap_or_else(|| JobState::new("unknown", run_log_dir, run_number, run_log_dir, 0));
    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    state.state = "error".to_string();
    state.overall_status = Some("ERROR".to_string());
    state.exit_code = Some(history::EXIT_ERROR);
    state.error = Some(err.to_string());
    state.finished_at = Some(now);
    state.stale = false;
    state.touch();

    if let Ok(cfg_path) = resolve_config_path(config_override) {
        if let Ok(cfg) = load_config(&cfg_path) {
            let cb = CallbackConfig::from_sources(
                &cfg,
                on_complete_override,
                sentinel_override,
                webhook_override,
                notify_override,
            );
            if cb.has_any() {
                let payload = serde_json::json!({
                    "schema_version": "1",
                    "job_id": state.job_id,
                    "job_name": state.job_name,
                    "run_number": state.run_number,
                    "overall_status": "ERROR",
                    "exit_code": history::EXIT_ERROR,
                    "error": err,
                    "log_dir": state.log_dir,
                });
                state.callback_results = orchestrate::execute_callbacks(
                    &cb,
                    &payload,
                    &state.job_id,
                    &state.job_name,
                    state.run_number,
                    "ERROR",
                    history::EXIT_ERROR,
                    state.handoff_path.as_deref().unwrap_or(""),
                    state.compact_handoff_path.as_deref().unwrap_or(""),
                    "",
                    &state.log_dir,
                );
            }
        }
    }

    let _ = orchestrate::write_job_state(run_log_dir, &state);
}

pub fn run_job(opts: &RunOptions<'_>) -> Result<RunSummary, String> {
    let quiet = opts.json_output;
    let non_interactive = opts.non_interactive || opts.json_output;

    let tc = deps::ensure_dependencies_ex(false, quiet)?;
    let cfg_path = resolve_config_path(opts.config_override)?;
    let cfg = load_config(&cfg_path)?;
    sync_pi_models_json_ex(&cfg, quiet)?;

    let job_input = match opts.job_override {
        Some(j) if !j.trim().is_empty() => j.to_string(),
        _ if non_interactive => {
            return Err("Missing required job name or path in non-interactive mode.".to_string());
        }
        _ => prompt_line("\nEnter job name (in jobs dir) or full job folder / job.json path"),
    };
    let job_dir = job::resolve_job_dir(&job_input, Path::new(&cfg.jobs_dir))?;
    let loaded = job::load_job(&job_dir)?;

    let (default_agent, task_agents) =
        resolve_task_agents(&cfg, &loaded, opts.agent_override, non_interactive, quiet)?;

    let _current_branch = git::verify_clean_repo(&tc.git, &loaded.project_dir)?;

    let cfg_branch = (!cfg.base_branch.trim().is_empty()).then_some(cfg.base_branch.as_str());
    let branch_input = match (opts.branch_override, loaded.base_branch.as_deref()) {
        (Some(b), _) if !b.trim().is_empty() => Some(b.to_string()),
        (_, Some(b)) if !b.trim().is_empty() => Some(b.to_string()),
        _ if non_interactive => cfg_branch.map(str::to_string),
        _ => {
            let default_branch = cfg_branch.unwrap_or("main");
            Some(prompt_line_default("Base branch", default_branch))
        }
    };
    let base_branch = effective_base_branch(
        cfg_branch,
        loaded.base_branch.as_deref(),
        branch_input.as_deref(),
    );

    let cfg_handoff = (!cfg.handoff_dir.trim().is_empty()).then_some(cfg.handoff_dir.as_str());
    let default_handoff = effective_handoff_dir(
        &loaded.job_dir,
        cfg_handoff,
        loaded.handoff_dir.as_deref(),
        None,
    );
    let handoff_input = match (opts.handoff_override, loaded.handoff_dir.as_deref()) {
        (Some(h), _) if !h.trim().is_empty() => Some(h.to_string()),
        (_, Some(h)) if !h.trim().is_empty() => Some(h.to_string()),
        _ if non_interactive => cfg_handoff.map(str::to_string),
        _ => {
            let val = prompt_line_default(
                "Handoff directory (empty = job folder)",
                &default_handoff.to_string_lossy(),
            );
            Some(val)
        }
    };
    let handoff_dir = effective_handoff_dir(
        &loaded.job_dir,
        cfg_handoff,
        loaded.handoff_dir.as_deref(),
        handoff_input.as_deref(),
    );

    let shutdown_after = match opts.shutdown_override {
        Some(v) => v,
        None if non_interactive => false,
        None => prompt_yes_no("Shut down system in 300s after job completes?", false),
    };

    let model_status = ensure_model_ready(&cfg, opts.no_model_start, quiet)?;
    let dep_mode = loaded.dependency_mode.unwrap_or(cfg.dependency_mode);
    let (run_number, run_log_dir) = match opts.preallocated_run {
        Some((rn, ref dir)) => {
            fs::create_dir_all(dir)
                .map_err(|e| format!("Failed to create log dir {}: {e}", dir.display()))?;
            (rn, dir.clone())
        }
        None => allocate_run_dir(Path::new(&cfg.logs_dir), &loaded.name)?,
    };
    let (worktrees_root, effective_root_sandbox) =
        effective_worktrees_root(&cfg, &loaded.name, run_number, &run_log_dir);
    let callbacks = CallbackConfig::from_sources(
        &cfg,
        opts.on_complete_override,
        opts.sentinel_override,
        opts.webhook_override,
        opts.notify_override,
    );

    let job_branch = git::create_job_branch(
        &tc.git,
        &loaded.project_dir,
        &loaded.name,
        &base_branch,
        run_number,
    )?;

    let exec_ctx = ExecutionContext {
        tc: &tc,
        cfg: &cfg,
        loaded: &loaded,
        default_agent,
        task_agents,
        model_status,
        base_branch,
        job_branch,
        handoff_dir,
        dep_mode,
        run_number,
        run_log_dir,
        worktrees_root,
        effective_root_sandbox,
        max_retries_override: opts.max_retries_override,
        stop_on_override: opts.stop_on_override,
        continue_session: loaded.continue_session.unwrap_or(true) && !opts.no_continue_session,
        resume_from: None,
        callbacks,
        shutdown_after,
        quiet,
    };
    execute_job(exec_ctx)
}

pub fn resume_job(opts: &ResumeOptions<'_>) -> Result<RunSummary, String> {
    let quiet = opts.json_output;
    let non_interactive = opts.non_interactive || opts.json_output;

    let tc = deps::ensure_dependencies_ex(false, quiet)?;
    let cfg_path = resolve_config_path(opts.config_override)?;
    let cfg = load_config(&cfg_path)?;
    sync_pi_models_json_ex(&cfg, quiet)?;

    let (prev_summary, prev_log_dir) = select_previous_run(
        &cfg,
        opts.target,
        opts.run_number,
        opts.log_dir_override,
        non_interactive,
    )?;

    if prev_summary.tasks.is_empty() {
        return Err(format!(
            "Run #{} for job '{}' has no task records to resume.",
            prev_summary.run_number, prev_summary.job_name
        ));
    }

    let job_input =
        if !prev_summary.job_dir.trim().is_empty() && Path::new(&prev_summary.job_dir).is_dir() {
            prev_summary.job_dir.clone()
        } else {
            prev_summary.job_name.clone()
        };
    let job_dir = job::resolve_job_dir(&job_input, Path::new(&cfg.jobs_dir))?;
    let loaded = job::load_job(&job_dir)?;

    let any_to_rerun = loaded.tasks.iter().any(|task| {
        !prev_summary
            .tasks
            .iter()
            .any(|pt| pt.name == task.name && pt.passed_cleanly())
    });
    if !any_to_rerun && !prev_summary.setup_failed {
        log_line!(
            quiet,
            "All tasks in {} (run-{}) already passed cleanly; nothing to resume.",
            prev_summary.job_name,
            prev_summary.run_number
        );
        return Ok(prev_summary);
    }

    let agent_fallback = opts
        .agent_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            (!prev_summary.agent_name.trim().is_empty()).then_some(prev_summary.agent_name.as_str())
        });
    let (default_agent, task_agents) =
        resolve_task_agents(&cfg, &loaded, agent_fallback, non_interactive, quiet)?;

    let _current_branch = git::verify_clean_repo(&tc.git, &loaded.project_dir)?;

    let cfg_branch = (!cfg.base_branch.trim().is_empty()).then_some(cfg.base_branch.as_str());
    let prev_branch =
        (!prev_summary.base_branch.trim().is_empty()).then_some(prev_summary.base_branch.as_str());
    let base_branch = effective_base_branch(
        cfg_branch,
        loaded.base_branch.as_deref().or(prev_branch),
        None,
    );

    let cfg_handoff = (!cfg.handoff_dir.trim().is_empty()).then_some(cfg.handoff_dir.as_str());
    let handoff_dir = if !prev_summary.handoff_dir.trim().is_empty() {
        PathBuf::from(&prev_summary.handoff_dir)
    } else {
        effective_handoff_dir(
            &loaded.job_dir,
            cfg_handoff,
            loaded.handoff_dir.as_deref(),
            None,
        )
    };

    let shutdown_after = match opts.shutdown_override {
        Some(v) => v,
        None if non_interactive => false,
        None => prompt_yes_no("Shut down system in 300s after job completes?", false),
    };

    let model_status = ensure_model_ready(&cfg, opts.no_model_start, quiet)?;
    let dep_mode = loaded.dependency_mode.unwrap_or(cfg.dependency_mode);
    let (run_number, run_log_dir) = match opts.preallocated_run {
        Some((rn, ref dir)) => {
            fs::create_dir_all(dir)
                .map_err(|e| format!("Failed to create log dir {}: {e}", dir.display()))?;
            (rn, dir.clone())
        }
        None => allocate_run_dir(Path::new(&cfg.logs_dir), &loaded.name)?,
    };
    let (worktrees_root, effective_root_sandbox) =
        effective_worktrees_root(&cfg, &loaded.name, run_number, &run_log_dir);
    let callbacks = CallbackConfig::from_sources(
        &cfg,
        opts.on_complete_override,
        opts.sentinel_override,
        opts.webhook_override,
        opts.notify_override,
    );

    let job_branch = if !prev_summary.job_branch.trim().is_empty()
        && git::branch_exists(&tc.git, &loaded.project_dir, prev_summary.job_branch.trim())
    {
        log_line!(
            quiet,
            "Reusing job branch: {}",
            prev_summary.job_branch.trim()
        );
        prev_summary.job_branch.trim().to_string()
    } else {
        git::create_job_branch(
            &tc.git,
            &loaded.project_dir,
            &loaded.name,
            &base_branch,
            run_number,
        )?
    };

    let exec_ctx = ExecutionContext {
        tc: &tc,
        cfg: &cfg,
        loaded: &loaded,
        default_agent,
        task_agents,
        model_status,
        base_branch,
        job_branch,
        handoff_dir,
        dep_mode,
        run_number,
        run_log_dir,
        worktrees_root,
        effective_root_sandbox,
        max_retries_override: opts.max_retries_override,
        stop_on_override: opts.stop_on_override,
        continue_session: loaded.continue_session.unwrap_or(true) && !opts.no_continue_session,
        resume_from: Some(ResumeContext {
            prev_summary,
            prev_log_dir,
        }),
        callbacks,
        shutdown_after,
        quiet,
    };
    execute_job(exec_ctx)
}

struct ResumeContext {
    prev_summary: RunSummary,
    prev_log_dir: Option<PathBuf>,
}

struct ExecutionContext<'a> {
    tc: &'a deps::Toolchain,
    cfg: &'a Config,
    loaded: &'a job::LoadedJob,
    default_agent: AgentInfo,
    task_agents: BTreeMap<String, AgentInfo>,
    model_status: String,
    base_branch: String,
    job_branch: String,
    handoff_dir: PathBuf,
    dep_mode: DependencyMode,
    run_number: u32,
    run_log_dir: PathBuf,
    worktrees_root: PathBuf,
    effective_root_sandbox: String,
    max_retries_override: Option<u32>,
    stop_on_override: Option<&'a [String]>,
    continue_session: bool,
    resume_from: Option<ResumeContext>,
    callbacks: CallbackConfig,
    shutdown_after: bool,
    quiet: bool,
}

fn execute_job(ctx: ExecutionContext<'_>) -> Result<RunSummary, String> {
    let quiet = ctx.quiet;
    let tc = ctx.tc;
    let cfg = ctx.cfg;
    let loaded = ctx.loaded;
    let dep_mode = ctx.dep_mode;
    let run_number = ctx.run_number;
    let run_log_dir = ctx.run_log_dir;
    let worktrees_root = ctx.worktrees_root;
    let job_branch = ctx.job_branch;

    log_line!(quiet, "\n=== RUN INITIALIZED ===");
    log_line!(quiet, "Job:          {}", loaded.name);
    log_line!(quiet, "Run:          {}", run_number);
    if let Some(ref rc) = ctx.resume_from {
        log_line!(quiet, "Resumed from: run-{}", rc.prev_summary.run_number);
    }
    log_line!(quiet, "Default agent: {}", ctx.default_agent.name);
    log_line!(quiet, "Base branch:  {}", ctx.base_branch);
    log_line!(quiet, "Job branch:   {}", job_branch);
    if !ctx.effective_root_sandbox.is_empty() {
        log_line!(quiet, "Root sandbox: {}", ctx.effective_root_sandbox);
    }
    log_line!(
        quiet,
        "Handoff dir:  {}",
        git::strip_win_prefix(&ctx.handoff_dir).display()
    );
    log_line!(quiet, "Dep mode:     {:?}", dep_mode);
    log_line!(
        quiet,
        "Tasks:        {}",
        loaded
            .tasks
            .iter()
            .map(|t| {
                let a = ctx
                    .task_agents
                    .get(&t.name)
                    .map(|x| x.name.as_str())
                    .unwrap_or(&ctx.default_agent.name);
                format!("{} ({a})", t.name)
            })
            .collect::<Vec<_>>()
            .join(" -> ")
    );

    let pi_invocation = deps::resolve_pi_invocation(tc);
    let default_task_timeout =
        Duration::from_secs(loaded.task_timeout_secs.unwrap_or(cfg.task_timeout_secs));

    let job_start = Instant::now();
    let default_prompt_version =
        telemetry::compute_prompt_version(&ctx.default_agent.dir, &ctx.default_agent.skill_paths);

    let mut job_state = JobState::new(
        &loaded.name,
        &loaded.job_dir,
        run_number,
        &run_log_dir,
        loaded.tasks.len(),
    );
    job_state.state = "running".to_string();
    job_state.pid = Some(std::process::id());
    let _ = orchestrate::write_job_state(&run_log_dir, &job_state);

    let mut setup_stage = None;
    let mut setup_failed = false;
    let extra_secrets = crate::redact::extra_secrets_from_api_key(&cfg.model_api_key);
    if let Some(ref cmd_str) = loaded.setup_cmd {
        job_state.current_task = Some("setup".to_string());
        job_state.current_attempt = Some(1);
        job_state.touch();
        let _ = orchestrate::write_job_state(&run_log_dir, &job_state);

        log_line!(quiet, "\n--- SETUP: {cmd_str} ---");
        let s_dir = run_log_dir.join("stages").join("setup");
        let setup_tmp = s_dir.join("tmp");
        let res = sandbox::run_powershell_cmd(
            cmd_str,
            &loaded.project_dir,
            default_task_timeout,
            &s_dir.join("stdout.log"),
            &s_dir.join("stderr.log"),
            !quiet,
            Some(&setup_tmp),
            &extra_secrets,
        )?;
        setup_failed = !res.success();
        log_line!(
            quiet,
            "Setup result: {}",
            if setup_failed { "FAILED" } else { "OK" }
        );
        setup_stage = Some(StageRecord {
            command: cmd_str.clone(),
            result: res,
        });
    }

    let tasks_with_dependents: HashSet<String> = loaded
        .tasks
        .iter()
        .filter_map(|t| t.depends_on.clone())
        .collect();
    let mut task_outcomes: BTreeMap<String, (String, bool)> = BTreeMap::new();

    let mut task_records = Vec::new();
    if !setup_failed {
        for task in &loaded.tasks {
            let task_agent = ctx
                .task_agents
                .get(&task.name)
                .unwrap_or(&ctx.default_agent);
            let task_prompt_version =
                telemetry::compute_prompt_version(&task_agent.dir, &task_agent.skill_paths);
            let profile = agents::resolve_profile(cfg, task_agent);
            let (task_provider, task_model) = resolve_provider_and_model(
                &cfg.model_provider,
                &cfg.model_name,
                task.provider.as_deref(),
                task.model.as_deref(),
            );
            let task_timeout = Duration::from_secs(
                task.task_timeout_secs
                    .or(loaded.task_timeout_secs)
                    .unwrap_or(cfg.task_timeout_secs),
            );
            let task_card_opt = task.task_card.as_ref();
            let is_delegated = task_card_opt.is_some();
            let mut effective_write_bounds: Vec<String> = match task_card_opt {
                Some(card) if !card.write_bounds.is_empty() => card.write_bounds.clone(),
                _ => task.write_bounds.clone(),
            };
            let effective_test_cmd: Option<String> = match task_card_opt {
                Some(card) if !card.accept.cmd.trim().is_empty() => {
                    Some(card.accept.cmd.trim().to_string())
                }
                _ => task.test_cmd.clone(),
            };
            let effective_test_files: Vec<String> = match task_card_opt {
                Some(card) => gate::effective_test_files(&card.accept),
                None => Vec::new(),
            };
            let max_retries = if is_delegated {
                1
            } else {
                ctx.max_retries_override
                    .or(task.max_retries)
                    .or(loaded.max_retries)
                    .unwrap_or(cfg.max_retries)
            };
            let stop_on = resolve_stop_on(
                ctx.stop_on_override,
                task.stop_on.as_deref(),
                loaded.stop_on.as_deref(),
                &cfg.retry_stop_on,
            );
            let has_dependents = tasks_with_dependents.contains(&task.name);

            // Reuse cleanly passed task when resuming.
            let prev_task = ctx.resume_from.as_ref().and_then(|rc| {
                rc.prev_summary
                    .tasks
                    .iter()
                    .find(|pt| pt.name == task.name)
                    .map(|pt| (rc.prev_summary.run_number, rc.prev_log_dir.as_deref(), pt))
            });
            if let Some((prev_run_num, _prev_log_dir, pt)) = prev_task {
                if pt.passed_cleanly() {
                    let branch_ok = !has_dependents
                        || dep_mode == DependencyMode::DependentAutoMerge
                        || (!pt.branch.is_empty()
                            && git::branch_exists(&tc.git, &loaded.project_dir, &pt.branch));
                    if branch_ok {
                        log_line!(
                            quiet,
                            "\n=== TASK: {} (reused from run-{prev_run_num}) ===",
                            task.name
                        );
                        task_outcomes.insert(task.name.clone(), (pt.branch.clone(), true));
                        task_records.push(TaskRecord {
                            name: task.name.clone(),
                            agent_name: if pt.agent_name.is_empty() {
                                task_agent.name.clone()
                            } else {
                                pt.agent_name.clone()
                            },
                            model_name: if pt.model_name.is_empty() {
                                task_model.clone()
                            } else {
                                pt.model_name.clone()
                            },
                            prompt_version: if pt.prompt_version.is_empty() {
                                task_prompt_version.clone()
                            } else {
                                pt.prompt_version.clone()
                            },
                            branch: pt.branch.clone(),
                            base_ref: pt.base_ref.clone(),
                            worktree: PathBuf::new(),
                            write_bounds: task.write_bounds.clone(),
                            depends_on: task.depends_on.clone(),
                            attempts: pt.attempts,
                            attempt_history: pt.attempt_history.clone(),
                            stopped_reason: None,
                            merge_note: pt.merge_note.clone(),
                            merge_failed: false,
                            skipped: false,
                            reused: true,
                            reused_from_run: Some(prev_run_num),
                            duration_ms: pt.duration_ms,
                            telemetry: pt.telemetry.clone(),
                            run_result: empty_run_result(),
                            audit: empty_audit(&pt.worker_status),
                            test_result: None,
                            test_result_label: Some(pt.test_result.clone()),
                            process_label: Some(pt.process.clone()),
                            diff_stat: String::new(),
                            diff_patch: String::new(),
                            commit_diff: String::new(),
                            delegation_outcome: None,
                            delegation_receipt: None,
                            failure_info: None,
                        });
                        job_state.tasks_completed = task_records.len();
                        job_state.touch();
                        let _ = orchestrate::write_job_state(&run_log_dir, &job_state);
                        continue;
                    } else {
                        log_line!(
                            quiet,
                            "Previous branch '{}' for passed task '{}' is missing; re-running task.",
                            pt.branch,
                            task.name
                        );
                    }
                }
            }

            log_line!(
                quiet,
                "\n=== TASK: {} (agent={}, model={}, max_retries={}) ===",
                task.name,
                task_agent.name,
                task_model,
                max_retries
            );
            let base_ref = if let Some(ref dep_name) = task.depends_on {
                match task_outcomes.get(dep_name) {
                    Some((dep_branch, true)) => {
                        if dep_mode == DependencyMode::DependentAutoMerge {
                            job_branch.clone()
                        } else {
                            dep_branch.clone()
                        }
                    }
                    _ => {
                        let note = format!(
                            "Blocked: dependency '{dep_name}' did not complete cleanly and securely."
                        );
                        log_line!(quiet, "Task '{}' skipped: {note}", task.name);
                        task_outcomes.insert(task.name.clone(), (String::new(), false));
                        task_records.push(TaskRecord {
                            name: task.name.clone(),
                            agent_name: task_agent.name.clone(),
                            model_name: task_model.clone(),
                            prompt_version: task_prompt_version.clone(),
                            branch: String::new(),
                            base_ref: String::new(),
                            worktree: PathBuf::new(),
                            write_bounds: task.write_bounds.clone(),
                            depends_on: task.depends_on.clone(),
                            attempts: 0,
                            attempt_history: Vec::new(),
                            stopped_reason: None,
                            merge_note: Some(note),
                            merge_failed: true,
                            skipped: true,
                            reused: false,
                            reused_from_run: None,
                            duration_ms: 0,
                            telemetry: Telemetry::default(),
                            run_result: empty_run_result(),
                            audit: empty_audit("BLOCKED"),
                            test_result: None,
                            test_result_label: None,
                            process_label: None,
                            diff_stat: String::new(),
                            diff_patch: String::new(),
                            commit_diff: String::new(),
                            delegation_outcome: None,
                            delegation_receipt: None,
                            failure_info: None,
                        });
                        job_state.tasks_completed = task_records.len();
                        job_state.touch();
                        let _ = orchestrate::write_job_state(&run_log_dir, &job_state);
                        continue;
                    }
                }
            } else {
                job_branch.clone()
            };

            let task_log_dir = run_log_dir.join("tasks").join(&task.name);
            let task_temp_dir = task_log_dir.join("tmp");
            let session_dir = task_log_dir.join("session");
            let events_path = task_log_dir.join("events.jsonl");
            let stderr_path = task_log_dir.join("stderr.log");
            let test_stdout_path = task_log_dir.join("test_stdout.log");
            let test_stderr_path = task_log_dir.join("test_stderr.log");
            fs::create_dir_all(&session_dir)
                .map_err(|e| format!("Failed to create {}: {e}", session_dir.display()))?;
            let _ = fs::create_dir_all(&task_temp_dir);

            let (task_branch, wt_dir) = git::create_task_worktree(
                &tc.git,
                &loaded.project_dir,
                &worktrees_root,
                &job_branch,
                &base_ref,
                &task.name,
                run_number,
            )?;
            log_line!(quiet, "Base ref: {base_ref}");
            log_line!(quiet, "Branch:   {task_branch}");
            log_line!(
                quiet,
                "Worktree: {}",
                git::strip_win_prefix(&wt_dir).display()
            );

            // Pre-worker delegation checks (Steps 1.2, 2.1, 2.2).
            let mut pre_refusal_reasons: Vec<String> = Vec::new();
            if let Some(card) = task_card_opt {
                if let policy::Eligibility::Refused(reason) =
                    policy::check_eligibility(card, &policy::PolicyConfig::default())
                {
                    pre_refusal_reasons.push(reason);
                } else if let Err(reason) =
                    gate::check_test_write_overlap(&effective_write_bounds, &effective_test_files)
                {
                    pre_refusal_reasons.push(reason);
                } else if let Err(e) =
                    gate::stage_supplied_tests(&tc.git, &wt_dir, &card.accept.supplied_tests)
                {
                    pre_refusal_reasons.push(e);
                }
            }

            let agents_md = task_agent.dir.join("AGENTS.md");
            let agents_md_opt = agents_md.is_file().then_some(agents_md.as_path());

            let initial_before = git::snapshot_worktree(&tc.git, &wt_dir)?;
            let base_sha = initial_before.head_sha.clone();

            if is_delegated {
                let idx_status = context::ensure_worktree_index(&wt_dir, None);
                log_line!(
                    quiet,
                    "Worktree index for '{}': {}",
                    task.name,
                    idx_status.as_label()
                );
            }

            let base_access_res =
                folder::load_access_config_from_commit(&tc.git, &loaded.project_dir, &base_sha);
            let base_access_opt = match &base_access_res {
                Ok(opt) => opt.as_ref(),
                Err(e) => {
                    pre_refusal_reasons.push(format!(
                        "refused: failed to load .autobots/access.json from base commit: {e}"
                    ));
                    None
                }
            };

            if pre_refusal_reasons.is_empty() {
                if let Some(card) = task_card_opt {
                    match context::build_context_packet_with_access(
                        &wt_dir,
                        card,
                        &context::ContextConfig::default(),
                        base_access_opt,
                    ) {
                        Ok(packet) => {
                            let packet_path = task_log_dir.join("context_packet.md");
                            let _ = fs::write(&packet_path, &packet.markdown);
                            log_line!(
                                quiet,
                                "Context packet for '{}': ~{}/{} tokens",
                                task.name,
                                packet.estimated_tokens,
                                packet.budget
                            );
                        }
                        Err(reason) => {
                            pre_refusal_reasons.push(reason);
                        }
                    }
                }
            }

            if pre_refusal_reasons.is_empty() {
                if let Some(card) = task_card_opt {
                    if gate::requires_pre_worker_failure(&card.task_type, &card.accept) {
                        log_line!(
                            quiet,
                            "Running pre-worker acceptance check for '{}'...",
                            task.name
                        );
                        let pre_stdout = task_log_dir.join("pre_accept_stdout.log");
                        let pre_stderr = task_log_dir.join("pre_accept_stderr.log");
                        let pre_res = sandbox::run_powershell_cmd(
                            &card.accept.cmd,
                            &wt_dir,
                            task_timeout,
                            &pre_stdout,
                            &pre_stderr,
                            !quiet,
                            Some(&task_temp_dir),
                            &extra_secrets,
                        )?;
                        if let Err(reason) =
                            gate::evaluate_pre_worker(&card.task_type, &card.accept, &pre_res)
                        {
                            pre_refusal_reasons.push(reason);
                        }
                    }
                }
            }

            if !pre_refusal_reasons.is_empty() {
                let review_decision = task_card_opt.map(|card| {
                    trust::compute_review_decision(
                        &trust::ledger_path(cfg),
                        &card.task_type,
                        false,
                        &cfg.trust,
                    )
                });
                let review_label = review_decision
                    .as_ref()
                    .map(|d| d.receipt_label.as_str())
                    .unwrap_or("full");
                let pre_failure_info = handoff::FailureReceiptInfo {
                    reason_code: "precheck_refused".to_string(),
                    failing_assertion: pre_refusal_reasons.first().cloned(),
                    files_touched: Vec::new(),
                    next_step: handoff::NextStep::Rescope,
                    logs_path: Some(
                        git::strip_win_prefix(&task_log_dir)
                            .to_string_lossy()
                            .to_string(),
                    ),
                    partial_diff_path: None,
                };
                let receipt = handoff::format_receipt_with_limit(
                    &ReceiptInput {
                        outcome: DelegationOutcome::Returned,
                        file_count: 0,
                        tests_passed: None,
                        tests_total: None,
                        public_api_note: "no public API change",
                        review_level: review_label,
                        reasons: &pre_refusal_reasons,
                        unverified_checks: &[],
                        branch: Some(&task_branch),
                    },
                    Some(&pre_failure_info),
                    cfg.max_receipt_chars,
                );
                if let Some(card) = task_card_opt {
                    let level_str = review_decision
                        .as_ref()
                        .map(|d| d.level.as_str().to_string())
                        .unwrap_or_else(|| "full".to_string());
                    let _ = trust::append_run(
                        &trust::ledger_path(cfg),
                        trust::RunLedgerEntry {
                            timestamp: String::new(),
                            job_id: history::make_job_id(&loaded.name, run_number),
                            task_name: task.name.clone(),
                            task_type: card.task_type.clone(),
                            model: task_model.clone(),
                            outcome: DelegationOutcome::Returned.as_str().to_string(),
                            retries: 0,
                            worker_tokens: 0,
                            receipt_size: receipt.len(),
                            risk_flag: false,
                            review_level: level_str,
                        },
                    );
                }
                log_line!(
                    quiet,
                    "Delegated task '{}' returned before worker:\n{receipt}",
                    task.name
                );
                let note = pre_refusal_reasons.join("; ");
                task_outcomes.insert(task.name.clone(), (task_branch.clone(), false));
                task_records.push(TaskRecord {
                    name: task.name.clone(),
                    agent_name: task_agent.name.clone(),
                    model_name: task_model,
                    prompt_version: task_prompt_version,
                    branch: task_branch,
                    base_ref,
                    worktree: wt_dir,
                    write_bounds: effective_write_bounds,
                    depends_on: task.depends_on.clone(),
                    attempts: 0,
                    attempt_history: Vec::new(),
                    stopped_reason: Some(note.clone()),
                    merge_note: Some(note),
                    merge_failed: true,
                    skipped: true,
                    reused: false,
                    reused_from_run: None,
                    duration_ms: 0,
                    telemetry: Telemetry::default(),
                    run_result: empty_run_result(),
                    audit: empty_audit("BLOCKED"),
                    test_result: None,
                    test_result_label: None,
                    process_label: None,
                    diff_stat: String::new(),
                    diff_patch: String::new(),
                    commit_diff: String::new(),
                    delegation_outcome: Some(DelegationOutcome::Returned),
                    delegation_receipt: Some(receipt),
                    failure_info: Some(pre_failure_info),
                });
                job_state.tasks_completed = task_records.len();
                job_state.touch();
                let _ = orchestrate::write_job_state(&run_log_dir, &job_state);
                continue;
            }

            let mut max_attempts = max_retries.saturating_add(1);
            let mut scope_expanded = false;
            let mut attempt_history: Vec<AttemptSummary> = Vec::new();
            let mut stopped_reason: Option<String> = None;

            // If resuming a previously failed task, attach prior run feedback on attempt 1.
            let mut pending_feedback: Option<(PathBuf, bool)> =
                if let Some((prev_run_num, prev_log_dir, pt)) = prev_task {
                    let fb_text = crate::redact::redact_secrets(
                        &build_resume_feedback(prev_run_num, pt, prev_log_dir),
                        &extra_secrets,
                    );
                    let fb_path = task_log_dir.join("resume_feedback.txt");
                    fs::write(&fb_path, fb_text)
                        .map_err(|e| format!("Failed to write {}: {e}", fb_path.display()))?;
                    Some((fb_path, false))
                } else {
                    None
                };

            let mut last_run_result = empty_run_result();
            let mut last_audit = empty_audit("UNKNOWN");
            let mut last_test_result: Option<RunResult> = None;
            let mut last_diff_stat = String::new();
            let mut last_eligible = false;
            let mut last_ineligible_reason = String::new();
            let mut last_delegation_outcome: Option<DelegationOutcome> = None;
            let mut last_delegation_reasons: Vec<String> = Vec::new();
            let mut last_arch_report: Option<gate::ArchReport> = None;
            let mut last_accept_outcome: Option<gate::AcceptanceOutcome> = None;
            let mut attempts_done: u32 = 0;
            let mut task_telemetry = Telemetry::default();
            let task_start = Instant::now();

            let mut attempt: u32 = 0;
            while attempt < max_attempts {
                attempt += 1;
                attempts_done = attempt;
                job_state.current_task = Some(task.name.clone());
                job_state.current_attempt = Some(attempt);
                job_state.touch();
                let _ = orchestrate::write_job_state(&run_log_dir, &job_state);

                let (fb_path_opt, use_continue) = match pending_feedback.take() {
                    Some((p, allow_continue)) => (Some(p), allow_continue),
                    None => (None, false),
                };

                if attempt > 1 {
                    log_line!(
                        quiet,
                        "Retrying task '{}' (attempt {attempt}/{max_attempts}, session={})...",
                        task.name,
                        if use_continue { "continue" } else { "fresh" }
                    );
                }

                let live_stdout_cb: Option<LineCallback> = if quiet {
                    None
                } else {
                    Some(Arc::new(|line: &str| {
                        if let Some(formatted) = telemetry::format_live_event(line) {
                            let mut out = io::stdout();
                            let _ = writeln!(out, "{formatted}");
                            let _ = out.flush();
                        }
                    }))
                };

                let run_result = sandbox::run_pi_task(
                    &pi_invocation,
                    &wt_dir,
                    &session_dir,
                    &events_path,
                    &stderr_path,
                    &task_provider,
                    &task_model,
                    agents_md_opt,
                    &profile.tools,
                    &profile.exclude_tools,
                    &profile.extensions,
                    &profile.skills,
                    &task.instructions_path,
                    fb_path_opt.as_deref(),
                    use_continue,
                    task_timeout,
                    live_stdout_cb,
                    !quiet,
                    Some(&task_temp_dir),
                    &extra_secrets,
                )?;
                let attempt_telemetry =
                    telemetry::parse_events_telemetry(&events_path, run_result.duration_ms);
                task_telemetry.merge_from(&attempt_telemetry);
                job_state.telemetry.merge_from(&attempt_telemetry);
                job_state.touch();
                let _ = orchestrate::write_job_state(&run_log_dir, &job_state);

                let after = git::snapshot_worktree(&tc.git, &wt_dir)?;
                let task_audit = audit::audit_task(
                    &initial_before,
                    &after,
                    &effective_write_bounds,
                    &events_path,
                    &wt_dir,
                    &loaded.project_dir,
                    &task_log_dir,
                    Some(&task_temp_dir),
                );
                let (test_result, task_audit) = if should_skip_test_cmd(&task_audit) {
                    if effective_test_cmd.is_some() {
                        log_line!(
                            quiet,
                            "Skipping test_cmd for '{}' because audit flagged UNSECURE.",
                            task.name
                        );
                    }
                    (None, task_audit)
                } else if let Some(ref test_cmd) = effective_test_cmd {
                    log_line!(quiet, "Running test_cmd for '{}'...", task.name);
                    let tr = sandbox::run_powershell_cmd(
                        test_cmd,
                        &wt_dir,
                        task_timeout,
                        &test_stdout_path,
                        &test_stderr_path,
                        !quiet,
                        Some(&task_temp_dir),
                        &extra_secrets,
                    )?;
                    let after_test = git::snapshot_worktree(&tc.git, &wt_dir)?;
                    let re_audit = audit::audit_task(
                        &initial_before,
                        &after_test,
                        &effective_write_bounds,
                        &events_path,
                        &wt_dir,
                        &loaded.project_dir,
                        &task_log_dir,
                        Some(&task_temp_dir),
                    );
                    (Some(tr), re_audit)
                } else {
                    (None, task_audit)
                };
                let diff_stat = git::diff_stat(&tc.git, &wt_dir);

                let mut analysis =
                    classify_failure_kinds(&run_result, test_result.as_ref(), &task_audit);
                let mut protected_violated = false;
                let mut accept_outcome: Option<gate::AcceptanceOutcome> = None;
                let mut arch_report: Option<gate::ArchReport> = None;

                if let Some(card) = task_card_opt {
                    let protected_res = match &base_access_res {
                        Ok(opt) => gate::check_protected_paths_with_access(
                            &tc.git,
                            &wt_dir,
                            &base_sha,
                            &effective_test_files,
                            opt.as_ref(),
                        ),
                        Err(e) => Err(format!(
                            "failed to load .autobots/access.json from base commit: {e}"
                        )),
                    };
                    match protected_res {
                        Ok(violations) if !violations.is_empty() => {
                            protected_violated = true;
                            if !analysis.kinds.contains(&"unsecure") {
                                analysis.kinds.push("unsecure");
                            }
                            let list = violations
                                .iter()
                                .map(|v| format!("{} ({} {})", v.path, v.change, v.category))
                                .collect::<Vec<_>>()
                                .join(", ");
                            analysis
                                .reasons
                                .push(format!("protected path violated: {list}"));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            protected_violated = true;
                            if !analysis.kinds.contains(&"unsecure") {
                                analysis.kinds.push("unsecure");
                            }
                            analysis
                                .reasons
                                .push(format!("protected path check failed: {e}"));
                        }
                    }

                    if let Some(ref tr) = test_result {
                        let ao = gate::evaluate_post_worker(&card.task_type, &card.accept, tr);
                        if !ao.passed {
                            if !analysis.kinds.contains(&"test_failed") {
                                analysis.kinds.push("test_failed");
                            }
                            if let Some(ref r) = ao.reason {
                                if !analysis.reasons.contains(r) {
                                    analysis.reasons.push(r.clone());
                                }
                            }
                        }
                        accept_outcome = Some(ao);
                    }

                    if task_audit.secure && !protected_violated {
                        match gate::check_architecture_worktree(
                            &tc.git,
                            &wt_dir,
                            &base_sha,
                            &card.allow,
                            false,
                        ) {
                            Ok(ar) => {
                                if ar.has_flags() {
                                    if !analysis.kinds.contains(&"arch_violation") {
                                        analysis.kinds.push("arch_violation");
                                    }
                                    analysis.reasons.extend(ar.flag_reasons());
                                }
                                arch_report = Some(ar);
                            }
                            Err(e) => {
                                if !analysis.kinds.contains(&"arch_violation") {
                                    analysis.kinds.push("arch_violation");
                                }
                                analysis
                                    .reasons
                                    .push(format!("architecture check failed: {e}"));
                            }
                        }
                    }
                }

                let eligible = analysis.kinds.is_empty();

                attempt_history.push(AttemptSummary {
                    attempt,
                    process: fmt_exit_pub(&run_result),
                    process_ok: run_result.success(),
                    worker_status: task_audit.worker_status.clone(),
                    security: if task_audit.secure && !protected_violated {
                        "SECURE".to_string()
                    } else {
                        "UNSECURE".to_string()
                    },
                    test_result: test_result
                        .as_ref()
                        .map(fmt_exit_pub)
                        .unwrap_or_else(|| "skipped".to_string()),
                    duration_ms: run_result.duration_ms,
                    telemetry: attempt_telemetry,
                    failure_reasons: analysis.reasons.clone(),
                    resumed_session: use_continue,
                });

                if max_attempts > 1 {
                    let archive_dir = task_log_dir
                        .join("attempts")
                        .join(format!("attempt-{attempt}"));
                    archive_file_if_exists(&events_path, &archive_dir.join("events.jsonl"));
                    archive_file_if_exists(&stderr_path, &archive_dir.join("stderr.log"));
                    archive_file_if_exists(&test_stdout_path, &archive_dir.join("test_stdout.log"));
                    archive_file_if_exists(&test_stderr_path, &archive_dir.join("test_stderr.log"));
                }

                last_eligible = eligible;
                last_ineligible_reason = analysis.reasons.join("; ");
                last_run_result = run_result;
                last_audit = task_audit;
                if protected_violated {
                    last_audit.secure = false;
                }
                last_test_result = test_result;
                last_diff_stat = diff_stat;
                last_arch_report = arch_report;
                last_accept_outcome = accept_outcome;

                if let Some(card) = task_card_opt {
                    let security_or_protected = !last_audit.secure || protected_violated;
                    if !security_or_protected && last_audit.worker_status == "BLOCKED" {
                        if let Some(req_path) =
                            context::parse_blocked_needs(&last_audit.last_message)
                        {
                            match context::evaluate_needs_request(
                                &req_path,
                                &effective_write_bounds,
                                &policy::PolicyConfig::default(),
                                scope_expanded,
                            ) {
                                context::NeedsDecision::Grant { path } => {
                                    let exp_base = if !cfg.base_dir.trim().is_empty() {
                                        PathBuf::from(&cfg.base_dir)
                                    } else {
                                        PathBuf::from(&cfg.logs_dir)
                                    };
                                    let _ = context::record_companion_expansion(
                                        &exp_base,
                                        &context::CompanionExpansionRecord {
                                            timestamp: chrono::Local::now()
                                                .format("%Y-%m-%d %H:%M:%S")
                                                .to_string(),
                                            job_id: history::make_job_id(&loaded.name, run_number),
                                            task_type: card.task_type.clone(),
                                            base_bounds: effective_write_bounds.clone(),
                                            requested_path: path.clone(),
                                            granted: true,
                                        },
                                    );
                                    effective_write_bounds.push(path.clone());
                                    scope_expanded = true;
                                    max_attempts = max_attempts.saturating_add(1);
                                    let next_attempt_dir = task_log_dir
                                        .join("attempts")
                                        .join(format!("attempt-{}", attempt + 1));
                                    fs::create_dir_all(&next_attempt_dir).map_err(|e| {
                                        format!(
                                            "Failed to create {}: {e}",
                                            next_attempt_dir.display()
                                        )
                                    })?;
                                    let fb_path = next_attempt_dir.join("feedback.txt");
                                    let fb_text = format!(
                                        "# Scope Expansion Granted\n\n\
                                        Your request `BLOCKED: NEEDS {path}` was granted (once; no further expansions are allowed).\n\n\
                                        Updated `write_bounds`: {}\n\n\
                                        Complete the task and end with `STATUS: PASS`, `STATUS: FAIL`, or `STATUS: BLOCKED`.\n",
                                        effective_write_bounds.join(", ")
                                    );
                                    fs::write(&fb_path, fb_text).map_err(|e| {
                                        format!("Failed to write {}: {e}", fb_path.display())
                                    })?;
                                    log_line!(
                                        quiet,
                                        "Granted one-time scope expansion '{}' for '{}'.",
                                        path,
                                        task.name
                                    );
                                    pending_feedback = Some((fb_path, false));
                                    continue;
                                }
                                context::NeedsDecision::NeedsDecision { reason } => {
                                    let exp_base = if !cfg.base_dir.trim().is_empty() {
                                        PathBuf::from(&cfg.base_dir)
                                    } else {
                                        PathBuf::from(&cfg.logs_dir)
                                    };
                                    let _ = context::record_companion_expansion(
                                        &exp_base,
                                        &context::CompanionExpansionRecord {
                                            timestamp: chrono::Local::now()
                                                .format("%Y-%m-%d %H:%M:%S")
                                                .to_string(),
                                            job_id: history::make_job_id(&loaded.name, run_number),
                                            task_type: card.task_type.clone(),
                                            base_bounds: effective_write_bounds.clone(),
                                            requested_path: req_path.clone(),
                                            granted: false,
                                        },
                                    );
                                    let two_line = format_two_line_reason(
                                        &format!("BLOCKED: NEEDS {req_path}"),
                                        &reason,
                                    );
                                    stopped_reason = Some(two_line.join(" | "));
                                    last_delegation_outcome =
                                        Some(DelegationOutcome::NeedsDecision);
                                    last_delegation_reasons = two_line;
                                    log_line!(
                                        quiet,
                                        "Delegated task '{}' returned NEEDS_DECISION: {reason}",
                                        task.name
                                    );
                                    break;
                                }
                            }
                        }
                    }

                    match decide_delegated_retry_action(
                        attempt,
                        max_attempts,
                        security_or_protected,
                        &analysis.reasons,
                    ) {
                        DelegatedRetryDecision::Passed => {
                            last_delegation_outcome = Some(DelegationOutcome::Passed);
                            last_delegation_reasons.clear();
                            break;
                        }
                        DelegatedRetryDecision::ReturnNoRetry(two_line) => {
                            stopped_reason = Some(two_line.join(" | "));
                            last_delegation_outcome = Some(DelegationOutcome::Returned);
                            last_delegation_reasons = two_line;
                            log_line!(
                                quiet,
                                "Stopping delegated task '{}' immediately: security violation.",
                                task.name
                            );
                            break;
                        }
                        DelegatedRetryDecision::ReturnExhausted(two_line) => {
                            stopped_reason = Some(two_line.join(" | "));
                            last_delegation_outcome = Some(DelegationOutcome::Returned);
                            last_delegation_reasons = two_line;
                            break;
                        }
                        DelegatedRetryDecision::RetryFresh => {
                            let diff_patch = git::diff_full(&tc.git, &wt_dir);
                            let first_err = extract_first_failing_error(
                                last_test_result.as_ref(),
                                &analysis.reasons,
                            );
                            let fb_text = crate::redact::redact_secrets(
                                &build_delegated_retry_feedback(card, &diff_patch, &first_err),
                                &extra_secrets,
                            );
                            let next_attempt_dir = task_log_dir
                                .join("attempts")
                                .join(format!("attempt-{}", attempt + 1));
                            fs::create_dir_all(&next_attempt_dir).map_err(|e| {
                                format!("Failed to create {}: {e}", next_attempt_dir.display())
                            })?;
                            let fb_path = next_attempt_dir.join("feedback.txt");
                            fs::write(&fb_path, fb_text).map_err(|e| {
                                format!("Failed to write {}: {e}", fb_path.display())
                            })?;
                            // Delegated retries are ALWAYS fresh (no --continue).
                            pending_feedback = Some((fb_path, false));
                            continue;
                        }
                    }
                }

                if eligible {
                    break;
                }

                if attempt < max_attempts {
                    if let Some(reason) = never_retry_reason(&analysis.kinds) {
                        stopped_reason = Some(reason.to_string());
                        log_line!(quiet, "Stopping retries for '{}': {reason}.", task.name);
                        break;
                    }
                    if let Some(cond) = matching_stop_condition(&analysis.kinds, &stop_on) {
                        stopped_reason = Some(format!("stop condition '{cond}' triggered"));
                        log_line!(
                            quiet,
                            "Stopping retries for '{}': stop condition '{cond}' triggered.",
                            task.name
                        );
                        break;
                    }

                    let diff_patch = git::diff_full(&tc.git, &wt_dir);
                    let fb_text = crate::redact::redact_secrets(
                        &build_retry_feedback(
                            &task.name,
                            attempt + 1,
                            max_attempts,
                            &effective_write_bounds,
                            &analysis,
                            &last_run_result,
                            last_test_result.as_ref(),
                            &last_audit,
                            &last_diff_stat,
                            &diff_patch,
                        ),
                        &extra_secrets,
                    );
                    let next_attempt_dir = task_log_dir
                        .join("attempts")
                        .join(format!("attempt-{}", attempt + 1));
                    fs::create_dir_all(&next_attempt_dir).map_err(|e| {
                        format!("Failed to create {}: {e}", next_attempt_dir.display())
                    })?;
                    let fb_path = next_attempt_dir.join("feedback.txt");
                    fs::write(&fb_path, fb_text)
                        .map_err(|e| format!("Failed to write {}: {e}", fb_path.display()))?;

                    let can_continue =
                        ctx.continue_session && sandbox::has_session_files(&session_dir);
                    pending_feedback = Some((fb_path, can_continue));
                }
            }

            let final_after = git::snapshot_worktree(&tc.git, &wt_dir).ok();
            let commit_diff = match final_after {
                Some(ref aft) if aft.head_sha != initial_before.head_sha => {
                    git::diff_range(&tc.git, &wt_dir, &initial_before.head_sha, &aft.head_sha)
                }
                _ => String::new(),
            };
            let diff_patch = if cfg.handoff_include_patch {
                git::diff_full(&tc.git, &wt_dir)
            } else {
                String::new()
            };

            let process_ok = last_run_result.success();
            let merge_outcome = git::finalize_task_dependency(
                &tc.git,
                &loaded.project_dir,
                &worktrees_root,
                &job_branch,
                &task_branch,
                &wt_dir,
                &loaded.name,
                &task.name,
                run_number,
                dep_mode,
                has_dependents,
                last_eligible,
                &last_ineligible_reason,
            );
            let mut merge_failed = merge_outcome.as_ref().map(|m| m.failed).unwrap_or(false);
            let mut merge_note = merge_outcome.map(|m| m.note);

            // Step 2.4: commit PASSED delegated results to the task branch so `apply` can merge them.
            if is_delegated && last_eligible && merge_note.is_none() {
                let commit_msg =
                    format!("autobots: {}/{} (run-{run_number})", loaded.name, task.name);
                match git::commit_worktree_changes(&tc.git, &wt_dir, &commit_msg) {
                    Ok(true) => {
                        merge_note = Some(format!(
                            "Committed PASSED delegated result on '{task_branch}'."
                        ));
                    }
                    Ok(false) => {
                        merge_note = Some(format!(
                            "PASSED delegated result on '{task_branch}' (no uncommitted changes)."
                        ));
                    }
                    Err(e) => {
                        merge_failed = true;
                        last_delegation_outcome = Some(DelegationOutcome::Returned);
                        last_delegation_reasons = format_two_line_reason(
                            &format!("failed to commit PASSED result: {e}"),
                            "branch left unmerged",
                        );
                        merge_note = Some(format!("Commit failed on '{task_branch}': {e}"));
                    }
                }
            }

            let risk_flag = !last_audit.secure
                || last_arch_report
                    .as_ref()
                    .map(|ar| ar.has_flags() || ar.requires_frontier_review)
                    .unwrap_or(false);
            let review_decision = task_card_opt.map(|card| {
                trust::compute_review_decision(
                    &trust::ledger_path(cfg),
                    &card.task_type,
                    risk_flag,
                    &cfg.trust,
                )
            });

            let mut partial_diff_path: Option<String> = None;
            if let Some(outcome) = last_delegation_outcome {
                if outcome != DelegationOutcome::Passed {
                    let pd = git::diff_full(&tc.git, &wt_dir);
                    if !pd.trim().is_empty() {
                        let pd_file = task_log_dir.join("partial.diff");
                        let redacted = crate::redact::redact_secrets(&pd, &extra_secrets);
                        if fs::write(&pd_file, redacted).is_ok() {
                            partial_diff_path = Some(
                                git::strip_win_prefix(&pd_file)
                                    .to_string_lossy()
                                    .to_string(),
                            );
                        }
                    }
                }
            }

            let failure_info: Option<handoff::FailureReceiptInfo> = last_delegation_outcome
                .filter(|o| *o != DelegationOutcome::Passed)
                .map(|outcome| {
                    let raw_reason = last_delegation_reasons
                        .first()
                        .cloned()
                        .or_else(|| stopped_reason.clone())
                        .or_else(|| (!last_audit.secure).then(|| "UNSECURE".to_string()))
                        .unwrap_or_else(|| last_audit.worker_status.clone());
                    let reason_code = if !last_audit.secure {
                        "security_violation".to_string()
                    } else if outcome == DelegationOutcome::NeedsDecision {
                        "needs_scope_expansion".to_string()
                    } else {
                        telemetry::normalize_failure_cause(&raw_reason)
                    };
                    let failing_assertion = last_test_result
                        .as_ref()
                        .and_then(|tr| handoff::extract_failing_assertion(&tr.stdout, &tr.stderr))
                        .or_else(|| {
                            last_delegation_reasons
                                .first()
                                .map(|s| single_line_clean(s))
                        });
                    let next_step = handoff::recommend_next_step(&reason_code, outcome);
                    handoff::FailureReceiptInfo {
                        reason_code,
                        failing_assertion,
                        files_touched: last_audit.changed_files.clone(),
                        next_step,
                        logs_path: Some(
                            git::strip_win_prefix(&task_log_dir)
                                .to_string_lossy()
                                .to_string(),
                        ),
                        partial_diff_path,
                    }
                });

            let delegation_receipt = last_delegation_outcome.map(|outcome| {
                let api_note = last_arch_report
                    .as_ref()
                    .map(|ar| ar.public_api_note())
                    .unwrap_or("public API unverified");
                let unverified: Vec<&str> = last_arch_report
                    .as_ref()
                    .map(|ar| ar.unverified_names())
                    .unwrap_or_default();
                let (tp, tt) = last_accept_outcome
                    .as_ref()
                    .map(|ao| (ao.tests_passed, ao.tests_total))
                    .unwrap_or((None, None));
                let review_label = review_decision
                    .as_ref()
                    .map(|d| d.receipt_label.as_str())
                    .unwrap_or("full");
                handoff::format_receipt_with_limit(
                    &ReceiptInput {
                        outcome,
                        file_count: last_audit.changed_files.len(),
                        tests_passed: tp,
                        tests_total: tt,
                        public_api_note: api_note,
                        review_level: review_label,
                        reasons: &last_delegation_reasons,
                        unverified_checks: &unverified,
                        branch: (outcome == DelegationOutcome::Passed)
                            .then_some(task_branch.as_str()),
                    },
                    failure_info.as_ref(),
                    cfg.max_receipt_chars,
                )
            });
            if let Some(ref receipt) = delegation_receipt {
                log_line!(quiet, "Receipt:\n{receipt}");
            }

            if let Some(ref note) = merge_note {
                log_line!(quiet, "Dependency: {note}");
            }

            let ready_for_dependents = last_eligible && !merge_failed;
            task_outcomes.insert(
                task.name.clone(),
                (task_branch.clone(), ready_for_dependents),
            );

            let task_duration_ms = task_start.elapsed().as_millis() as u64;
            task_telemetry.duration_ms = task_duration_ms;
            task_telemetry.duration_secs = task_duration_ms / 1000;
            task_telemetry.ensure_totals();

            let base_dir_for_meta = if !cfg.base_dir.trim().is_empty() {
                PathBuf::from(&cfg.base_dir)
            } else {
                PathBuf::from(&cfg.logs_dir)
            };
            let base_commit = git::git_cmd(&tc.git, &wt_dir, &["rev-parse", &base_ref])
                .ok()
                .filter(|o| o.success)
                .map(|o| o.stdout.trim().to_string())
                .unwrap_or_default();
            let acceptance_files = task_card_opt
                .map(|c| gate::effective_test_files(&c.accept))
                .unwrap_or_default();
            let conv_dir = base_dir_for_meta.join("conventions");
            let conv_files: Vec<PathBuf> = std::fs::read_dir(&conv_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            let versions_snap = telemetry::VersionSnapshot {
                agent_prompt: task_prompt_version.clone(),
                skills: telemetry::fingerprint_files("skill", &task_agent.skill_paths),
                conventions: telemetry::fingerprint_files("conv", &conv_files),
                model: task_model.clone(),
                settings: telemetry::fingerprint_str(
                    "settings",
                    &format!(
                        "timeout={};retries={}",
                        cfg.task_timeout_secs, cfg.max_retries
                    ),
                ),
                store_version: {
                    let m = crate::versions::load_manifest(&base_dir_for_meta);
                    (m.current_version > 0).then_some(m.current_version)
                },
            };
            let attempts_records: Vec<telemetry::AttemptTelemetryRecord> = attempt_history
                .iter()
                .map(|ah| {
                    let mut checks_passed = Vec::new();
                    let mut checks_failed = Vec::new();
                    if ah.process_ok {
                        checks_passed.push("process".to_string());
                    } else {
                        checks_failed.push("process".to_string());
                    }
                    if ah.security.eq_ignore_ascii_case("SECURE") {
                        checks_passed.push("security".to_string());
                    } else {
                        checks_failed.push("security".to_string());
                    }
                    if ah.worker_status.eq_ignore_ascii_case("PASS") {
                        checks_passed.push("worker_status".to_string());
                    } else {
                        checks_failed.push("worker_status".to_string());
                    }
                    if ah.test_result.starts_with("exit 0 ")
                        || ah.test_result.eq_ignore_ascii_case("skipped")
                    {
                        checks_passed.push("acceptance_test".to_string());
                    } else {
                        checks_failed.push("acceptance_test".to_string());
                    }
                    telemetry::AttemptTelemetryRecord {
                        attempt: ah.attempt,
                        diff: if ah.attempt == attempts_done {
                            diff_patch.clone()
                        } else {
                            String::new()
                        },
                        checks_passed,
                        checks_failed,
                        errors: ah.failure_reasons.clone(),
                        tokens: ah.telemetry.total_tokens,
                        tool_calls: ah.telemetry.tool_calls,
                        duration_ms: ah.duration_ms,
                        worker_status: ah.worker_status.clone(),
                        security: ah.security.clone(),
                        test_result: ah.test_result.clone(),
                    }
                })
                .collect();
            let outcome_str = last_delegation_outcome
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|| {
                    if last_audit.secure
                        && process_ok
                        && last_audit.worker_status.eq_ignore_ascii_case("PASS")
                    {
                        "PASSED".to_string()
                    } else {
                        "RETURNED".to_string()
                    }
                });
            let cause = if outcome_str == "PASSED" {
                None
            } else {
                let raw_reason = stopped_reason
                    .clone()
                    .or_else(|| last_delegation_reasons.first().cloned())
                    .or_else(|| {
                        if !last_audit.secure {
                            Some("UNSECURE".to_string())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| last_audit.worker_status.clone());
                Some(telemetry::normalize_failure_cause(&raw_reason))
            };
            let _ = telemetry::write_job_telemetry(
                &run_log_dir,
                &telemetry::JobTelemetryRecord {
                    job_id: history::make_job_id(&loaded.name, run_number),
                    task_name: task.name.clone(),
                    task_type: task_card_opt
                        .map(|c| c.task_type.clone())
                        .unwrap_or_else(|| "general".to_string()),
                    base_commit,
                    project_dir: loaded.project_dir.to_string_lossy().to_string(),
                    timestamp: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    task_card: task_card_opt.cloned(),
                    acceptance_files,
                    context_packet: String::new(),
                    versions: versions_snap,
                    attempts: attempts_records,
                    overall_status: if outcome_str == "PASSED" {
                        "PASS".to_string()
                    } else if !last_audit.secure {
                        "UNSECURE".to_string()
                    } else {
                        "FAIL".to_string()
                    },
                    security: if last_audit.secure {
                        "SECURE".to_string()
                    } else {
                        "UNSECURE".to_string()
                    },
                    outcome: outcome_str,
                    cause,
                },
            );

            if let (Some(card), Some(outcome), Some(ref receipt)) =
                (task_card_opt, last_delegation_outcome, &delegation_receipt)
            {
                let level_str = review_decision
                    .as_ref()
                    .map(|d| d.level.as_str().to_string())
                    .unwrap_or_else(|| "full".to_string());
                let _ = trust::append_run(
                    &trust::ledger_path(cfg),
                    trust::RunLedgerEntry {
                        timestamp: String::new(),
                        job_id: history::make_job_id(&loaded.name, run_number),
                        task_name: task.name.clone(),
                        task_type: card.task_type.clone(),
                        model: task_model.clone(),
                        outcome: outcome.as_str().to_string(),
                        retries: attempts_done.saturating_sub(1),
                        worker_tokens: task_telemetry.total_tokens,
                        receipt_size: receipt.len(),
                        risk_flag,
                        review_level: level_str,
                    },
                );
            }

            log_line!(
                quiet,
                "Task '{}' finished: attempts={attempts_done} duration={} tokens={} tools={} turns={} process={} worker={} security={}{}",
                task.name,
                telemetry::format_duration_ms(task_duration_ms),
                task_telemetry.total_tokens,
                task_telemetry.tool_calls,
                task_telemetry.turns,
                if process_ok { "ok" } else { "failed" },
                last_audit.worker_status,
                if last_audit.secure { "SECURE" } else { "UNSECURE" },
                if merge_failed { " merge=FAILED" } else { "" }
            );

            task_records.push(TaskRecord {
                name: task.name.clone(),
                agent_name: task_agent.name.clone(),
                model_name: task_model,
                prompt_version: task_prompt_version,
                branch: task_branch,
                base_ref,
                worktree: wt_dir,
                write_bounds: effective_write_bounds,
                depends_on: task.depends_on.clone(),
                attempts: attempts_done,
                attempt_history,
                stopped_reason,
                merge_note,
                merge_failed,
                skipped: false,
                reused: false,
                reused_from_run: None,
                duration_ms: task_duration_ms,
                telemetry: task_telemetry,
                run_result: last_run_result,
                audit: last_audit,
                test_result: last_test_result,
                test_result_label: None,
                process_label: None,
                diff_stat: last_diff_stat,
                diff_patch,
                commit_diff,
                delegation_outcome: last_delegation_outcome,
                delegation_receipt,
                failure_info,
            });
            job_state.tasks_completed = task_records.len();
            job_state.touch();
            let _ = orchestrate::write_job_state(&run_log_dir, &job_state);
        }
    }

    let (resumed_from_run, resumed_from_log_dir) = match ctx.resume_from {
        Some(rc) => (
            Some(rc.prev_summary.run_number),
            rc.prev_log_dir
                .map(|p| git::strip_win_prefix(&p).to_string_lossy().to_string()),
        ),
        None => (None, None),
    };

    let total_job_duration_ms = job_start.elapsed().as_millis() as u64;
    let report = HandoffReport {
        job_name: loaded.name.clone(),
        job_dir: loaded.job_dir.clone(),
        run_number,
        agent_name: ctx.default_agent.name,
        model_name: cfg.model_name.clone(),
        prompt_version: default_prompt_version,
        model_base_url: cfg.model_base_url.clone(),
        model_status: ctx.model_status.clone(),
        project_dir: loaded.project_dir.clone(),
        root_sandbox_dir: ctx.effective_root_sandbox,
        base_branch: ctx.base_branch,
        job_branch,
        dependency_mode: dep_mode,
        resumed_from_run,
        resumed_from_log_dir,
        duration_ms: total_job_duration_ms,
        run_log_dir: run_log_dir.clone(),
        setup_stage,
        tasks: task_records,
        extra_secrets,
    };

    let (handoff_path, handoff_copy, summary) =
        handoff::write_handoff(&ctx.handoff_dir, &run_log_dir, &report)?;

    job_state.state = "finished".to_string();
    job_state.current_task = None;
    job_state.current_attempt = None;
    job_state.tasks_completed = summary.tasks.len();
    job_state.telemetry = summary.telemetry.clone();
    job_state.overall_status = Some(summary.overall_status.clone());
    job_state.exit_code = Some(summary.exit_code);
    job_state.handoff_path = Some(summary.handoff_path.clone());
    job_state.compact_handoff_path = Some(summary.compact_handoff_path.clone());
    job_state.finished_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
    job_state.stale = false;
    job_state.touch();

    if ctx.callbacks.has_any() {
        let payload = fs::read_to_string(&summary.compact_handoff_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .unwrap_or_else(|| serde_json::to_value(&summary).unwrap_or_default());
        let summary_path_str = git::strip_win_prefix(&run_log_dir.join("summary.json"))
            .to_string_lossy()
            .to_string();
        job_state.callback_results = orchestrate::execute_callbacks(
            &ctx.callbacks,
            &payload,
            &summary.job_id,
            &summary.job_name,
            summary.run_number,
            &summary.overall_status,
            summary.exit_code,
            &summary.handoff_path,
            &summary.compact_handoff_path,
            &summary_path_str,
            &summary.log_dir,
        );
        for cb in &job_state.callback_results {
            if !cb.ok {
                log_line!(
                    quiet,
                    "WARNING: Callback {} ({}) failed: {}",
                    cb.kind,
                    cb.target,
                    cb.detail
                );
            }
        }
    }
    let _ = orchestrate::write_job_state(&run_log_dir, &job_state);

    log_line!(quiet, "\n=== JOB FINISHED ===");
    log_line!(quiet, "Job ID:       {}", summary.job_id);
    log_line!(
        quiet,
        "Status:       {} (exit {})",
        summary.overall_status,
        summary.exit_code
    );
    log_line!(
        quiet,
        "Handoff:      {}",
        git::strip_win_prefix(&handoff_path).display()
    );
    log_line!(quiet, "Compact:      {}", summary.compact_handoff_path);
    log_line!(
        quiet,
        "Handoff copy: {}",
        git::strip_win_prefix(&handoff_copy).display()
    );

    run_model_unload(cfg, &ctx.model_status, quiet);
    if ctx.shutdown_after {
        schedule_shutdown(300, quiet);
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_result() -> RunResult {
        RunResult {
            exit_code: Some(0),
            timed_out: false,
            duration_secs: 1,
            duration_ms: 1000,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[test]
    fn classify_failure_kinds_and_stop_conditions() {
        let mut audit = empty_audit("PASS");
        let clean = classify_failure_kinds(&ok_result(), Some(&ok_result()), &audit);
        assert!(clean.kinds.is_empty());

        let timed_out = RunResult {
            exit_code: None,
            timed_out: true,
            duration_secs: 10,
            duration_ms: 10000,
            stdout: String::new(),
            stderr: String::new(),
        };
        let failing_test = RunResult {
            exit_code: Some(101),
            timed_out: false,
            duration_secs: 2,
            duration_ms: 2000,
            stdout: "test failed".to_string(),
            stderr: "assertion error".to_string(),
        };
        audit.secure = false;
        audit.out_of_bounds_files = vec!["README.md".to_string()];
        audit.worker_status = "BLOCKED".to_string();

        let analysis = classify_failure_kinds(&timed_out, Some(&failing_test), &audit);
        assert!(analysis.kinds.contains(&"timeout"));
        assert!(analysis.kinds.contains(&"test_failed"));
        assert!(analysis.kinds.contains(&"unsecure"));
        assert!(analysis.kinds.contains(&"blocked"));

        assert_eq!(
            matching_stop_condition(&analysis.kinds, &["unsecure".to_string()]),
            Some("unsecure")
        );
        assert_eq!(
            matching_stop_condition(&analysis.kinds, &["process_failed".to_string()]),
            None
        );

        let fb = build_retry_feedback(
            "impl",
            2,
            3,
            &["src".to_string()],
            &analysis,
            &timed_out,
            Some(&failing_test),
            &audit,
            "README.md | 1 +",
            "+bad line",
        );
        assert!(fb.contains("Attempt 2 of 3"));
        assert!(fb.contains("README.md"));
        assert!(fb.contains("assertion error"));
        assert!(fb.contains("+bad line"));
    }

    #[test]
    fn resolve_provider_model_and_stop_on_precedence() {
        assert_eq!(
            resolve_provider_and_model("local", "qwen", None, None),
            ("local".to_string(), "qwen".to_string())
        );
        assert_eq!(
            resolve_provider_and_model("local", "qwen", None, Some("org/model")),
            ("local".to_string(), "org/model".to_string())
        );
        assert_eq!(
            resolve_provider_and_model("local", "qwen", Some("openai"), Some("gpt-5")),
            ("openai".to_string(), "gpt-5".to_string())
        );

        let cfg_def = vec!["unsecure".to_string()];
        let job_def = vec!["timeout".to_string()];
        let task_def = vec!["blocked".to_string()];
        let cli_def = vec!["test_failed".to_string()];
        assert_eq!(
            resolve_stop_on(Some(&cli_def), Some(&task_def), Some(&job_def), &cfg_def),
            cli_def
        );
        assert_eq!(
            resolve_stop_on(None, Some(&task_def), Some(&job_def), &cfg_def),
            task_def
        );
        assert_eq!(
            resolve_stop_on(None, None, Some(&job_def), &cfg_def),
            job_def
        );
        assert_eq!(resolve_stop_on(None, None, None, &cfg_def), cfg_def);
    }

    #[test]
    fn missing_status_is_not_a_pass() {
        let audit = empty_audit("UNKNOWN");
        let analysis = classify_failure_kinds(&ok_result(), Some(&ok_result()), &audit);
        assert!(analysis.kinds.contains(&"worker_unknown"));
        assert!(!analysis.reasons.is_empty());
    }

    #[test]
    fn unsecure_skips_test_cmd_and_never_retries() {
        let mut audit = empty_audit("PASS");
        assert!(!should_skip_test_cmd(&audit));
        audit.secure = false;
        audit.out_of_bounds_files = vec!["other.rs".to_string()];
        assert!(should_skip_test_cmd(&audit));

        let analysis = classify_failure_kinds(&ok_result(), None, &audit);
        assert!(analysis.kinds.contains(&"unsecure"));
        assert_eq!(
            never_retry_reason(&analysis.kinds),
            Some("UNSECURE results are never retried")
        );
        assert_eq!(never_retry_reason(&["worker_fail"]), None);
    }

    #[test]
    fn delegated_retry_pass_on_retry() {
        let fail_reasons = vec!["acceptance command failed (exit 101)".to_string()];
        assert_eq!(
            decide_delegated_retry_action(1, 2, false, &fail_reasons),
            DelegatedRetryDecision::RetryFresh
        );
        assert_eq!(
            decide_delegated_retry_action(2, 2, false, &[]),
            DelegatedRetryDecision::Passed
        );

        let card = TaskCard {
            task_type: "pattern_edit".to_string(),
            goal: "Fix parser".to_string(),
            symbols: vec!["parse".to_string()],
            decisions: vec!["No new deps".to_string()],
            write_bounds: vec!["src/parser.rs".to_string()],
            accept: crate::task_card::AcceptSpec {
                cmd: "cargo test parser".to_string(),
                test_files: vec!["tests/parser_test.rs".to_string()],
                supplied_tests: vec![],
                cases: vec![],
            },
            allow: crate::task_card::AllowSpec::default(),
        };
        let fb =
            build_delegated_retry_feedback(&card, "+let x = 1;", "error[E0308]: mismatched types");
        assert!(fb.contains("Fresh Retry (Attempt 2 of 2)"));
        assert!(fb.contains("\"task_type\": \"pattern_edit\""));
        assert!(fb.contains("+let x = 1;"));
        assert!(fb.contains("error[E0308]: mismatched types"));
    }

    #[test]
    fn delegated_retry_fail_on_retry_returns_two_line_reason() {
        let fail_reasons = vec!["acceptance command failed (exit 101)".to_string()];
        assert_eq!(
            decide_delegated_retry_action(1, 2, false, &fail_reasons),
            DelegatedRetryDecision::RetryFresh
        );
        match decide_delegated_retry_action(2, 2, false, &fail_reasons) {
            DelegatedRetryDecision::ReturnExhausted(lines) => {
                assert_eq!(lines.len(), 2);
                assert!(lines[0].contains("exit 101"));
                assert!(lines[1].contains("unmerged"));
            }
            other => panic!("expected ReturnExhausted, got {other:?}"),
        }
    }

    #[test]
    fn delegated_retry_security_violation_returns_immediately() {
        let sec_reasons =
            vec!["protected path violated: Cargo.toml (modified manifest)".to_string()];
        match decide_delegated_retry_action(1, 2, true, &sec_reasons) {
            DelegatedRetryDecision::ReturnNoRetry(lines) => {
                assert_eq!(lines.len(), 2);
                assert!(lines[0].contains("security violation"));
                assert!(lines[1].contains("no retry"));
                assert!(lines[1].contains("unmerged"));
            }
            other => panic!("expected ReturnNoRetry, got {other:?}"),
        }
    }
}
