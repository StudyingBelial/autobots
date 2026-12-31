use crate::agents;
use crate::config::{Config, DependencyMode};
use crate::deps;
use crate::git;
use crate::handoff::{self, DelegationOutcome, ReceiptInput};
use crate::history::RunSummary;
use crate::orchestrate::{self, InlineJobSpec, InlineTaskSpec};
use crate::policy;
use crate::runner;
use crate::task_card::{self, TaskCard};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

fn format_card_instructions(card: &TaskCard) -> String {
    let mut lines = vec![
        format!("# Task ({})", card.task_type),
        String::new(),
        format!("Goal: {}", card.goal),
        format!("Write bounds: {}", card.write_bounds.join(", ")),
        format!("Acceptance command: `{}`", card.accept.cmd),
    ];
    if !card.symbols.is_empty() {
        lines.push(format!("Symbols: {}", card.symbols.join(", ")));
    }
    if !card.decisions.is_empty() {
        lines.push(String::new());
        lines.push("Decisions:".to_string());
        for d in &card.decisions {
            lines.push(format!("- {d}"));
        }
    }
    let test_files = crate::gate::effective_test_files(&card.accept);
    if !test_files.is_empty() {
        lines.push(format!(
            "Protected acceptance tests (do not modify): {}",
            test_files.join(", ")
        ));
    }
    if !card.accept.cases.is_empty() {
        lines.push(format!(
            "Required test cases: {}",
            card.accept.cases.join(", ")
        ));
    }
    lines.push(format!(
        "Allow: new_files={}, new_dependency={}, public_api_change={}",
        card.allow.new_files, card.allow.new_dependency, card.allow.public_api_change
    ));
    lines.push(String::new());
    lines.push(
        "End your final message with exactly one of: STATUS: PASS, STATUS: FAIL, or STATUS: BLOCKED."
            .to_string(),
    );
    lines.join("\n")
}

fn resolve_delegate_agent(cfg: &Config, requested: Option<&str>) -> Option<String> {
    if let Some(a) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(a.to_string());
    }
    let list = agents::list_agents_multi(Path::new(&cfg.agents_dir), &cfg.extra_agents_dirs);
    if let Some(cinis) = list.iter().find(|a| a.name.eq_ignore_ascii_case("cinis")) {
        return Some(cinis.name.clone());
    }
    list.first().map(|a| a.name.clone())
}

fn metrics_base_dir(cfg: &Config) -> PathBuf {
    if !cfg.base_dir.trim().is_empty() {
        PathBuf::from(&cfg.base_dir)
    } else {
        PathBuf::from(&cfg.logs_dir)
    }
}

fn log_frontier_event(
    cfg: &Config,
    kind: crate::telemetry::FrontierMetricKind,
    job_id: Option<&str>,
    task_type: &str,
    model: &str,
    accepted: bool,
    outcome: Option<&str>,
    card_chars_est: usize,
    response: &Value,
    receipt_chars_est: usize,
    worker_tokens: u64,
    worker_input_tokens: u64,
    worker_output_tokens: u64,
    estimated_cost_usd: Option<f64>,
) {
    let response_chars_est = serde_json::to_string(response)
        .map(|s| s.chars().count())
        .unwrap_or(0);
    let ev = crate::telemetry::FrontierMetricEvent {
        timestamp: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        kind,
        job_id: job_id.map(str::to_string),
        task_type: task_type.trim().to_string(),
        model: model.trim().to_string(),
        accepted,
        outcome: outcome.map(str::to_string),
        calls: 1,
        card_chars_est,
        response_chars_est,
        receipt_chars_est,
        worker_tokens,
        worker_input_tokens,
        worker_output_tokens,
        estimated_cost_usd,
        chars_is_estimate: true,
        note: None,
    };
    let _ = crate::telemetry::record_frontier_metric(&metrics_base_dir(cfg), &ev);
}

fn refused_json(cfg: &Config, card_value: &Value, reason: impl Into<String>) -> Value {
    let cleaned = reason.into().replace(['\r', '\n'], " ").trim().to_string();
    let base_dir = metrics_base_dir(cfg);
    let _ = crate::telemetry::record_refusal(&base_dir, card_value, &cleaned);
    let resp = json!({
        "accepted": false,
        "status": "refused",
        "reason": cleaned,
    });
    let card_chars = serde_json::to_string(card_value)
        .map(|s| s.chars().count())
        .unwrap_or(0);
    let task_type = card_value
        .get("task_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    log_frontier_event(
        cfg,
        crate::telemetry::FrontierMetricKind::Delegate,
        None,
        task_type,
        &cfg.model_name,
        false,
        Some("REFUSED"),
        card_chars,
        &resp,
        0,
        0,
        0,
        0,
        None,
    );
    resp
}

fn resolve_git_exe() -> PathBuf {
    deps::ensure_dependencies_ex(false, true)
        .map(|tc| tc.git)
        .unwrap_or_else(|_| PathBuf::from("git"))
}

pub struct DelegateRequest<'a> {
    pub config_override: Option<&'a Path>,
    pub card_value: &'a Value,
    pub project_dir: &'a str,
    pub name: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub detach: bool,
    pub wait_secs: Option<u64>,
    pub override_history: bool,
    pub on_complete: Option<&'a str>,
    pub sentinel: Option<&'a str>,
    pub webhook: Option<&'a str>,
    pub notify: Option<bool>,
}

/// Clamp requested wait timeout strictly below the MCP client's limit.
pub fn clamp_wait_secs(requested: Option<u64>, max_wait_secs: u64) -> Option<u64> {
    let req = requested?;
    if req == 0 {
        return None;
    }
    let cap = max_wait_secs.max(1);
    Some(req.min(cap))
}

#[derive(Debug, Clone)]
enum WaitOutcome {
    Finished(orchestrate::JobState),
    TimedOut(orchestrate::JobState),
}

fn wait_for_job_finish(
    logs_root: &Path,
    job_id: &str,
    timeout: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<WaitOutcome, String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let state = orchestrate::resolve_job_state(logs_root, job_id, None)?;
        if state.state == "finished" {
            return Ok(WaitOutcome::Finished(state));
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(WaitOutcome::TimedOut(state));
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(poll_interval.min(remaining));
    }
}

/// Validate a TaskCard, check eligibility and repo cleanliness, materialize a single-task job,
/// and launch it (detached by default). Returns either a refusal payload or `{ accepted, job_id, ... }`.
pub fn delegate_card(cfg: &Config, req: &DelegateRequest<'_>) -> Result<Value, String> {
    let raw_card = serde_json::to_string(req.card_value)
        .map_err(|e| format!("Failed to serialize task card: {e}"))?;
    let card = match task_card::parse_task_card(&raw_card) {
        Ok(c) => c,
        Err(e) => return Ok(refused_json(cfg, req.card_value, e)),
    };

    if let policy::Eligibility::Refused(reason) =
        policy::check_eligibility(&card, &policy::PolicyConfig::default())
    {
        return Ok(refused_json(cfg, req.card_value, reason));
    }

    let ledger_entries =
        crate::trust::load_entries(&crate::trust::ledger_path(cfg)).unwrap_or_default();
    if let policy::Eligibility::Refused(reason) = policy::check_history_eligibility(
        &card.task_type,
        &ledger_entries,
        &policy::PolicyConfig::default().history,
        req.override_history,
    ) {
        return Ok(refused_json(cfg, req.card_value, reason));
    }

    let test_files = crate::gate::effective_test_files(&card.accept);
    if let Err(reason) = crate::gate::check_test_write_overlap(&card.write_bounds, &test_files) {
        return Ok(refused_json(cfg, req.card_value, reason));
    }

    let project_trimmed = req.project_dir.trim();
    if project_trimmed.is_empty() || !Path::new(project_trimmed).is_dir() {
        return Ok(refused_json(
            cfg,
            req.card_value,
            format!("refused: project_dir does not exist: {project_trimmed}"),
        ));
    }

    let git_exe = resolve_git_exe();
    let current_branch = match git::verify_clean_repo(&git_exe, Path::new(project_trimmed)) {
        Ok(b) => b,
        Err(e) => return Ok(refused_json(cfg, req.card_value, format!("refused: {e}"))),
    };

    if let Err(reason) = crate::gate::validate_card_paths(Path::new(project_trimmed), &card) {
        return Ok(refused_json(cfg, req.card_value, reason));
    }

    if let Err(reason) =
        crate::gate::validate_accept_cmd(Path::new(project_trimmed), &card.accept.cmd)
    {
        return Ok(refused_json(cfg, req.card_value, reason));
    }

    if !card.accept.supplied_tests.is_empty() {
        let extra_secrets = crate::redact::extra_secrets_from_api_key(&cfg.model_api_key);
        let timeout = std::time::Duration::from_secs(cfg.task_timeout_secs.max(30).min(120));
        if let Err(reason) = crate::gate::check_supplied_tests_fail_first_sandboxed(
            &git_exe,
            Path::new(project_trimmed),
            &card,
            timeout,
            &extra_secrets,
        ) {
            return Ok(refused_json(cfg, req.card_value, reason));
        }
    }

    let Some(agent_name) = resolve_delegate_agent(cfg, req.agent) else {
        return Ok(refused_json(
            cfg,
            req.card_value,
            "refused: no agent available (pass 'agent' or configure agents_dir)",
        ));
    };

    let card_chars_est = raw_card.chars().count();
    let task_type_for_log = card.task_type.clone();
    let companion_records = crate::context::load_companion_expansions(&metrics_base_dir(cfg));
    let suggested_companion_files =
        crate::context::suggest_companion_files(&companion_records, &card.write_bounds, 5);
    let base_branch = req
        .branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(current_branch);

    let spec = InlineJobSpec {
        name: req.name.map(str::to_string),
        project_dir: project_trimmed.to_string(),
        agent: Some(agent_name.clone()),
        base_branch: Some(base_branch),
        handoff_dir: None,
        setup_cmd: None,
        test_cmd: None,
        task_timeout_secs: None,
        max_retries: Some(1),
        stop_on: Some(vec!["unsecure".to_string()]),
        continue_session: Some(false),
        dependency_mode: Some(DependencyMode::Separate),
        tasks: vec![InlineTaskSpec {
            name: "task".to_string(),
            instructions: Some(format_card_instructions(&card)),
            instructions_file: None,
            write_bounds: card.write_bounds.clone(),
            depends_on: None,
            agent: Some(agent_name),
            provider: None,
            model: None,
            test_cmd: Some(card.accept.cmd.clone()),
            task_timeout_secs: None,
            max_retries: Some(1),
            stop_on: Some(vec!["unsecure".to_string()]),
            task_card: Some(card),
        }],
    };

    let init = orchestrate::materialize_spec(cfg, &spec, req.name, None, false, true)?;
    let opts = runner::RunOptions {
        config_override: req.config_override,
        agent_override: req.agent,
        job_override: Some(&init.job_dir),
        branch_override: req.branch,
        handoff_override: None,
        max_retries_override: Some(1),
        stop_on_override: Some(&["unsecure".to_string()]),
        no_continue_session: true,
        no_model_start: false,
        shutdown_override: Some(false),
        non_interactive: true,
        json_output: true,
        on_complete_override: req.on_complete,
        sentinel_override: req.sentinel,
        webhook_override: req.webhook,
        notify_override: req.notify,
        preallocated_run: None,
    };

    if req.detach {
        let state = runner::detach_run(&opts)?;
        if let Some(wait_secs) = clamp_wait_secs(req.wait_secs, cfg.delegate_max_wait_secs) {
            let outcome = wait_for_job_finish(
                Path::new(&cfg.logs_dir),
                &state.job_id,
                std::time::Duration::from_secs(wait_secs),
                std::time::Duration::from_millis(200),
            )?;
            match outcome {
                WaitOutcome::Finished(_fin) => {
                    let res = delegation_result_ex(cfg, &state.job_id, false)?;
                    let receipt_chars = res
                        .get("receipt")
                        .and_then(Value::as_str)
                        .map(|s| s.chars().count())
                        .unwrap_or(0);
                    let outcome_str = res.get("outcome").and_then(Value::as_str);
                    let summary_opt = read_run_summary(Path::new(&state.log_dir)).ok();
                    let (worker_model, wt, wi, wo, est_cost) = match summary_opt.as_ref() {
                        Some(s) => (
                            s.model_name.as_str(),
                            s.telemetry.total_tokens,
                            s.telemetry.input_tokens,
                            s.telemetry.output_tokens,
                            s.telemetry.cost_usd.or_else(|| {
                                cfg.estimate_model_cost_usd(
                                    &s.model_name,
                                    s.telemetry.input_tokens,
                                    s.telemetry.output_tokens,
                                )
                            }),
                        ),
                        None => (cfg.model_name.as_str(), 0, 0, 0, None),
                    };
                    let mut resp = json!({
                        "accepted": true,
                        "timed_out": false,
                        "job_id": state.job_id,
                        "status": res.get("overall_status").cloned().unwrap_or(json!("finished")),
                        "result": res,
                    });
                    if !suggested_companion_files.is_empty() {
                        resp["suggested_companion_files"] = json!(suggested_companion_files);
                    }
                    log_frontier_event(
                        cfg,
                        crate::telemetry::FrontierMetricKind::Delegate,
                        Some(&state.job_id),
                        &task_type_for_log,
                        worker_model,
                        true,
                        outcome_str,
                        card_chars_est,
                        &resp,
                        receipt_chars,
                        wt,
                        wi,
                        wo,
                        est_cost,
                    );
                    return Ok(resp);
                }
                WaitOutcome::TimedOut(cur) => {
                    let mut resp = json!({
                        "accepted": true,
                        "timed_out": true,
                        "waited_secs": wait_secs,
                        "job_id": cur.job_id,
                        "status": cur.state,
                        "status_path": cur.status_path,
                        "log_dir": cur.log_dir,
                    });
                    if !suggested_companion_files.is_empty() {
                        resp["suggested_companion_files"] = json!(suggested_companion_files);
                    }
                    log_frontier_event(
                        cfg,
                        crate::telemetry::FrontierMetricKind::Delegate,
                        Some(&cur.job_id),
                        &task_type_for_log,
                        &cfg.model_name,
                        true,
                        Some("TIMEOUT_WAITING"),
                        card_chars_est,
                        &resp,
                        0,
                        0,
                        0,
                        0,
                        None,
                    );
                    return Ok(resp);
                }
            }
        }
        let mut resp = json!({
            "accepted": true,
            "job_id": state.job_id,
            "status": state.state,
            "status_path": state.status_path,
            "log_dir": state.log_dir,
        });
        if !suggested_companion_files.is_empty() {
            resp["suggested_companion_files"] = json!(suggested_companion_files);
        }
        log_frontier_event(
            cfg,
            crate::telemetry::FrontierMetricKind::Delegate,
            Some(&state.job_id),
            &task_type_for_log,
            &cfg.model_name,
            true,
            Some("ACCEPTED"),
            card_chars_est,
            &resp,
            0,
            0,
            0,
            0,
            None,
        );
        Ok(resp)
    } else {
        let summary = runner::run_job(&opts)?;
        let res = delegation_result_ex(cfg, &summary.job_id, false)?;
        let receipt_chars = res
            .get("receipt")
            .and_then(Value::as_str)
            .map(|s| s.chars().count())
            .unwrap_or(0);
        let outcome_str = res.get("outcome").and_then(Value::as_str);
        let est_cost = summary.telemetry.cost_usd.or_else(|| {
            cfg.estimate_model_cost_usd(
                &summary.model_name,
                summary.telemetry.input_tokens,
                summary.telemetry.output_tokens,
            )
        });
        let resp = json!({
            "accepted": true,
            "job_id": summary.job_id,
            "status": summary.overall_status,
            "result": res,
        });
        log_frontier_event(
            cfg,
            crate::telemetry::FrontierMetricKind::Delegate,
            Some(&summary.job_id),
            &task_type_for_log,
            &summary.model_name,
            true,
            outcome_str,
            card_chars_est,
            &resp,
            receipt_chars,
            summary.telemetry.total_tokens,
            summary.telemetry.input_tokens,
            summary.telemetry.output_tokens,
            est_cost,
        );
        Ok(resp)
    }
}

fn read_run_summary(log_dir: &Path) -> Result<RunSummary, String> {
    let summary_path = log_dir.join("summary.json");
    let raw = fs::read_to_string(&summary_path).map_err(|e| {
        format!(
            "Failed to read summary.json at {}: {e}",
            summary_path.display()
        )
    })?;
    serde_json::from_str::<RunSummary>(&raw)
        .map_err(|e| format!("Invalid summary.json at {}: {e}", summary_path.display()))
}

/// Return the compact machine-only receipt for a finished delegated job, or live state if running.
pub fn delegation_result(cfg: &Config, job_id: &str) -> Result<Value, String> {
    delegation_result_ex(cfg, job_id, true)
}

fn delegation_result_ex(cfg: &Config, job_id: &str, record_metric: bool) -> Result<Value, String> {
    let state = orchestrate::resolve_job_state(Path::new(&cfg.logs_dir), job_id, None)?;
    if state.state != "finished" {
        let resp = json!({
            "job_id": state.job_id,
            "state": state.state,
            "stale": state.stale,
            "status_path": state.status_path,
            "error": state.error,
        });
        if record_metric {
            log_frontier_event(
                cfg,
                crate::telemetry::FrontierMetricKind::Result,
                Some(&state.job_id),
                "",
                &cfg.model_name,
                false,
                Some(state.state.as_str()),
                0,
                &resp,
                0,
                0,
                0,
                0,
                None,
            );
        }
        return Ok(resp);
    }

    let compact = orchestrate::read_compact_handoff(&state)?;
    let task = compact
        .tasks
        .iter()
        .find(|t| t.outcome.is_some())
        .or_else(|| compact.tasks.first());

    let (outcome, receipt, branch, failure_info) = match task {
        Some(t) => {
            let outcome_str = t.outcome.clone().unwrap_or_else(|| {
                if t.passed {
                    "PASSED".to_string()
                } else {
                    "RETURNED".to_string()
                }
            });
            let fi = t.failure_info.clone().or_else(|| {
                if outcome_str == "PASSED" {
                    None
                } else {
                    let raw_reason = t
                        .stopped_reason
                        .clone()
                        .unwrap_or_else(|| t.worker_status.clone());
                    let outcome_enum = match outcome_str.as_str() {
                        "NEEDS_DECISION" => DelegationOutcome::NeedsDecision,
                        _ => DelegationOutcome::Returned,
                    };
                    let code = if !t.security.eq_ignore_ascii_case("SECURE") {
                        "security_violation".to_string()
                    } else if outcome_enum == DelegationOutcome::NeedsDecision {
                        "needs_scope_expansion".to_string()
                    } else {
                        crate::telemetry::normalize_failure_cause(&raw_reason)
                    };
                    let next_step = handoff::recommend_next_step(&code, outcome_enum);
                    Some(handoff::FailureReceiptInfo {
                        reason_code: code,
                        failing_assertion: t.stopped_reason.clone(),
                        files_touched: compact.changed_files.clone(),
                        next_step,
                        logs_path: Some(compact.log_dir.clone()).filter(|s| !s.is_empty()),
                        partial_diff_path: None,
                    })
                }
            });
            let receipt_str = t.receipt.clone().unwrap_or_else(|| {
                let outcome_enum = match outcome_str.as_str() {
                    "PASSED" => DelegationOutcome::Passed,
                    "NEEDS_DECISION" => DelegationOutcome::NeedsDecision,
                    _ => DelegationOutcome::Returned,
                };
                let reasons: Vec<String> = t.stopped_reason.clone().into_iter().collect();
                handoff::format_receipt_with_limit(
                    &ReceiptInput {
                        outcome: outcome_enum,
                        file_count: compact.changed_files.len(),
                        tests_passed: None,
                        tests_total: None,
                        public_api_note: "public API unverified",
                        review_level: "full",
                        reasons: &reasons,
                        unverified_checks: &[],
                        branch: (outcome_enum == DelegationOutcome::Passed)
                            .then_some(t.branch.as_str()),
                    },
                    fi.as_ref(),
                    cfg.max_receipt_chars,
                )
            });
            let receipt_capped = if receipt_str.chars().count() > cfg.max_receipt_chars.max(1) {
                let lim = cfg.max_receipt_chars.max(1);
                if lim <= 3 {
                    receipt_str.chars().take(lim).collect()
                } else {
                    format!(
                        "{}...",
                        receipt_str.chars().take(lim - 3).collect::<String>()
                    )
                }
            } else {
                receipt_str
            };
            (outcome_str, receipt_capped, t.branch.clone(), fi)
        }
        None => {
            let fi = handoff::FailureReceiptInfo {
                reason_code: "no_task_recorded".to_string(),
                failing_assertion: Some("no task recorded in handoff".to_string()),
                files_touched: Vec::new(),
                next_step: handoff::NextStep::TakeOver,
                logs_path: Some(compact.log_dir.clone()).filter(|s| !s.is_empty()),
                partial_diff_path: None,
            };
            let receipt_str = handoff::format_receipt_with_limit(
                &ReceiptInput {
                    outcome: DelegationOutcome::Returned,
                    file_count: 0,
                    tests_passed: None,
                    tests_total: None,
                    public_api_note: "public API unverified",
                    review_level: "full",
                    reasons: &["no task recorded in handoff".to_string()],
                    unverified_checks: &[],
                    branch: None,
                },
                Some(&fi),
                cfg.max_receipt_chars,
            );
            ("RETURNED".to_string(), receipt_str, String::new(), Some(fi))
        }
    };

    let mut resp = json!({
        "job_id": compact.job_id,
        "state": "finished",
        "overall_status": compact.overall_status,
        "outcome": outcome,
        "receipt": receipt,
        "branch": branch,
    });
    if let Some(ref fi) = failure_info {
        resp["reason_code"] = json!(fi.reason_code);
        resp["next_step"] = json!(fi.next_step.as_str());
        if let Some(ref a) = fi.failing_assertion {
            resp["failing_assertion"] = json!(a);
        }
        if !fi.files_touched.is_empty() {
            resp["files_touched"] = json!(fi.files_touched);
        }
        if let Some(ref lp) = fi.logs_path {
            resp["logs_path"] = json!(lp);
        }
        if let Some(ref dp) = fi.partial_diff_path {
            resp["partial_diff_path"] = json!(dp);
        }
    }
    let summary_opt = read_run_summary(Path::new(&state.log_dir)).ok();
    let (worker_model, wt, wi, wo, est_cost) = match summary_opt.as_ref() {
        Some(s) => {
            let cost = s.telemetry.cost_usd.or_else(|| {
                cfg.estimate_model_cost_usd(
                    &s.model_name,
                    s.telemetry.input_tokens,
                    s.telemetry.output_tokens,
                )
            });
            (
                s.model_name.as_str(),
                s.telemetry.total_tokens,
                s.telemetry.input_tokens,
                s.telemetry.output_tokens,
                cost,
            )
        }
        None => (
            cfg.model_name.as_str(),
            compact.telemetry.total_tokens,
            compact.telemetry.input_tokens,
            compact.telemetry.output_tokens,
            compact.telemetry.cost_usd.or_else(|| {
                cfg.estimate_model_cost_usd(
                    &cfg.model_name,
                    compact.telemetry.input_tokens,
                    compact.telemetry.output_tokens,
                )
            }),
        ),
    };
    let task_type =
        crate::trust::find_task_type_for_job(&crate::trust::ledger_path(cfg), &compact.job_id)
            .ok()
            .flatten()
            .unwrap_or_default();
    if record_metric {
        log_frontier_event(
            cfg,
            crate::telemetry::FrontierMetricKind::Result,
            Some(&compact.job_id),
            &task_type,
            worker_model,
            outcome == "PASSED",
            Some(outcome.as_str()),
            0,
            &resp,
            receipt.chars().count(),
            wt,
            wi,
            wo,
            est_cost,
        );
    }
    Ok(resp)
}

/// Safely merge a PASSED delegated job's task branch into its base branch.
/// Never switches HEAD, refuses dirty trees, UNSECURE results, and conflicting moved bases.
/// Always returns the task branch name if it cannot merge safely.
pub fn apply_delegation(cfg: &Config, job_id: &str) -> Result<Value, String> {
    let state = orchestrate::resolve_job_state(Path::new(&cfg.logs_dir), job_id, None)?;
    if state.state != "finished" {
        return Ok(json!({
            "applied": false,
            "job_id": state.job_id,
            "branch": Value::Null,
            "reason": format!("job is not finished (state: {})", state.state),
        }));
    }

    let compact = orchestrate::read_compact_handoff(&state)?;
    let summary = read_run_summary(Path::new(&state.log_dir))?;
    let task = compact
        .tasks
        .iter()
        .find(|t| t.outcome.is_some())
        .or_else(|| compact.tasks.first())
        .ok_or_else(|| format!("No tasks found in handoff for '{}'.", compact.job_id))?;

    let branch = task.branch.clone();
    if !compact.security.eq_ignore_ascii_case("SECURE")
        || !task.security.eq_ignore_ascii_case("SECURE")
    {
        return Ok(json!({
            "applied": false,
            "job_id": compact.job_id,
            "branch": branch,
            "reason": "refused: task is UNSECURE and cannot be merged",
        }));
    }

    let outcome = task.outcome.as_deref().unwrap_or("");
    if outcome != "PASSED" || !task.passed {
        return Ok(json!({
            "applied": false,
            "job_id": compact.job_id,
            "branch": branch,
            "reason": format!("refused: task outcome is '{}', not PASSED", if outcome.is_empty() { "UNKNOWN" } else { outcome }),
        }));
    }

    if branch.trim().is_empty() {
        return Ok(json!({
            "applied": false,
            "job_id": compact.job_id,
            "branch": branch,
            "reason": "refused: missing task branch name",
        }));
    }

    let git_exe = resolve_git_exe();
    let (worktrees_root, _) = crate::config::effective_worktrees_root(
        cfg,
        &compact.job_name,
        compact.run_number,
        Path::new(&state.log_dir),
    );
    let merge_msg = format!("autobots: apply {}", compact.job_id);
    let out = git::apply_branch_safely(
        &git_exe,
        Path::new(&summary.project_dir),
        &worktrees_root,
        &summary.base_branch,
        &branch,
        &merge_msg,
    );

    if out.applied {
        let commit_sha = git::git_cmd(
            &git_exe,
            Path::new(&summary.project_dir),
            &["rev-parse", &out.target_branch],
        )
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout.trim().to_string());
        let ledger = crate::trust::ledger_path(cfg);
        let task_type = crate::trust::find_task_type_for_job(&ledger, &compact.job_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| "unknown".to_string());
        let _ = crate::trust::append_feedback_with_reason(
            &ledger,
            &compact.job_id,
            &task_type,
            crate::trust::FeedbackVerdict::Accepted,
            Some("applied by main agent"),
            commit_sha.as_deref(),
        );
        let base_dir = if !cfg.base_dir.trim().is_empty() {
            PathBuf::from(&cfg.base_dir)
        } else {
            PathBuf::from(&cfg.logs_dir)
        };
        let fixed_later_ids = crate::trust::detect_fixed_later(
            &git_exe,
            Path::new(&summary.project_dir),
            &ledger,
            cfg.improve.fixed_later_window_commits,
            cfg.improve.fixed_later_window_days,
        );
        let _ = crate::improve::observe_watch_job(
            cfg,
            &base_dir,
            true,
            false,
            !fixed_later_ids.is_empty(),
        );
        let _ = crate::improve::record_finished_job_for_trigger(cfg, &base_dir);
    }

    let resp = json!({
        "applied": out.applied,
        "job_id": compact.job_id,
        "branch": out.branch,
        "target_branch": out.target_branch,
        "reason": out.reason,
    });
    let task_type =
        crate::trust::find_task_type_for_job(&crate::trust::ledger_path(cfg), &compact.job_id)
            .ok()
            .flatten()
            .unwrap_or_default();
    log_frontier_event(
        cfg,
        crate::telemetry::FrontierMetricKind::Apply,
        Some(&compact.job_id),
        &task_type,
        &summary.model_name,
        out.applied,
        Some(if out.applied {
            "APPLIED"
        } else {
            "APPLY_REFUSED"
        }),
        0,
        &resp,
        0,
        0,
        0,
        0,
        None,
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{TaskSummary, EXIT_PASS};
    use crate::telemetry::Telemetry;
    use std::process::Command;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "autobots_delegate_test_{label}_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_sample_repo(repo: &Path) -> PathBuf {
        let git_exe = resolve_git_exe();
        let run = |args: &[&str]| {
            let out = Command::new(&git_exe)
                .current_dir(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Tester"]);
        run(&["config", "user.email", "tester@example.com"]);
        fs::write(
            repo.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-m", "initial"]);
        git_exe
    }

    fn test_cfg(base: &Path) -> Config {
        let mut cfg: Config = serde_json::from_value(json!({})).unwrap();
        cfg.base_dir = base.to_string_lossy().to_string();
        cfg.jobs_dir = base.join("jobs").to_string_lossy().to_string();
        cfg.logs_dir = base.join("logs").to_string_lossy().to_string();
        cfg.agents_dir = base.join("agents").to_string_lossy().to_string();
        let cinis_dir = base.join("agents").join("cinis");
        fs::create_dir_all(&cinis_dir).unwrap();
        fs::write(cinis_dir.join("AGENTS.md"), "test agent\n").unwrap();
        cfg
    }

    #[test]
    fn delegate_refuses_invalid_ineligible_and_dirty_repo() {
        let dir = make_temp_dir("refusals");
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let _git = init_sample_repo(&repo);
        let cfg = test_cfg(&dir);

        // Unknown field in card -> refused.
        let bad_card = json!({
            "task_type": "lint_fix",
            "goal": "Fix lint",
            "write_bounds": ["lib.rs"],
            "accept": { "cmd": "echo ok" },
            "bogus": true
        });
        let r1 = delegate_card(
            &cfg,
            &DelegateRequest {
                config_override: None,
                card_value: &bad_card,
                project_dir: &repo.to_string_lossy(),
                name: None,
                agent: None,
                branch: None,
                detach: true,
                wait_secs: None,
                override_history: false,
                on_complete: None,
                sentinel: None,
                webhook: None,
                notify: None,
            },
        )
        .unwrap();
        assert_eq!(r1["accepted"], false);
        assert_eq!(r1["status"], "refused");

        // Disallowed task type -> refused.
        let bad_type = json!({
            "task_type": "architecture_rewrite",
            "goal": "Rewrite everything",
            "write_bounds": ["lib.rs"],
            "accept": { "cmd": "echo ok" }
        });
        let r2 = delegate_card(
            &cfg,
            &DelegateRequest {
                config_override: None,
                card_value: &bad_type,
                project_dir: &repo.to_string_lossy(),
                name: None,
                agent: None,
                branch: None,
                detach: true,
                wait_secs: None,
                override_history: false,
                on_complete: None,
                sentinel: None,
                webhook: None,
                notify: None,
            },
        )
        .unwrap();
        assert_eq!(r2["accepted"], false);
        assert!(r2["reason"]
            .as_str()
            .unwrap()
            .contains("architecture_rewrite"));

        // Dirty repo -> refused.
        fs::write(repo.join("dirty.txt"), "x").unwrap();
        let good_card = json!({
            "task_type": "lint_fix",
            "goal": "Clear warnings",
            "write_bounds": ["lib.rs"],
            "accept": { "cmd": "echo ok" }
        });
        let r3 = delegate_card(
            &cfg,
            &DelegateRequest {
                config_override: None,
                card_value: &good_card,
                project_dir: &repo.to_string_lossy(),
                name: None,
                agent: None,
                branch: None,
                detach: true,
                wait_secs: None,
                override_history: false,
                on_complete: None,
                sentinel: None,
                webhook: None,
                notify: None,
            },
        )
        .unwrap();
        assert_eq!(r3["accepted"], false);
        assert!(r3["reason"].as_str().unwrap().contains("uncommitted"));

        // Clean up dirty file for early path/command/precheck tests.
        let _ = fs::remove_file(repo.join("dirty.txt"));

        // Missing write_bounds path -> refused with zero model calls.
        let missing_path_card = json!({
            "task_type": "lint_fix",
            "goal": "Fix missing file",
            "write_bounds": ["does_not_exist.rs"],
            "accept": { "cmd": "echo ok" }
        });
        let r4 = delegate_card(
            &cfg,
            &DelegateRequest {
                config_override: None,
                card_value: &missing_path_card,
                project_dir: &repo.to_string_lossy(),
                name: None,
                agent: None,
                branch: None,
                detach: true,
                wait_secs: None,
                override_history: false,
                on_complete: None,
                sentinel: None,
                webhook: None,
                notify: None,
            },
        )
        .unwrap();
        assert_eq!(r4["accepted"], false);
        assert!(r4["reason"].as_str().unwrap().contains("does not exist"));

        // Bogus test command -> refused with zero model calls.
        let bad_cmd_card = json!({
            "task_type": "lint_fix",
            "goal": "Fix lib",
            "write_bounds": ["lib.rs"],
            "accept": { "cmd": "nonexistent_runner_abc123" }
        });
        let r5 = delegate_card(
            &cfg,
            &DelegateRequest {
                config_override: None,
                card_value: &bad_cmd_card,
                project_dir: &repo.to_string_lossy(),
                name: None,
                agent: None,
                branch: None,
                detach: true,
                wait_secs: None,
                override_history: false,
                on_complete: None,
                sentinel: None,
                webhook: None,
                notify: None,
            },
        )
        .unwrap();
        assert_eq!(r5["accepted"], false);
        assert!(r5["reason"].as_str().unwrap().contains("not found"));

        // Already-passing supplied test -> refused early inside sandbox.
        let passing_supplied = json!({
            "task_type": "pattern_edit",
            "goal": "Bug fix",
            "write_bounds": ["lib.rs"],
            "accept": {
                "cmd": "exit 0",
                "supplied_tests": [{ "path": "tests/repro.rs", "content": "ok\n" }]
            }
        });
        let r6 = delegate_card(
            &cfg,
            &DelegateRequest {
                config_override: None,
                card_value: &passing_supplied,
                project_dir: &repo.to_string_lossy(),
                name: None,
                agent: None,
                branch: None,
                detach: true,
                wait_secs: None,
                override_history: false,
                on_complete: None,
                sentinel: None,
                webhook: None,
                notify: None,
            },
        )
        .unwrap();
        assert_eq!(r6["accepted"], false);
        assert!(r6["reason"].as_str().unwrap().contains("already passed"));
        assert!(!repo.join("tests/repro.rs").exists());

        // No jobs were materialized for any refused card.
        assert!(crate::job::list_jobs(&dir.join("jobs")).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn result_and_apply_complete_passed_job_and_refuse_returned() {
        let dir = make_temp_dir("result_apply");
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_sample_repo(&repo);
        let cfg = test_cfg(&dir);

        // Create a committed task branch representing a PASSED delegated run.
        let wts = dir.join("wts");
        let (task_branch, task_wt) =
            git::create_task_worktree(&git_exe, &repo, &wts, "job/sample", "main", "task", 1)
                .unwrap();
        fs::write(
            task_wt.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn zero() -> i32 { 0 }\n",
        )
        .unwrap();
        assert!(git::commit_worktree_changes(&git_exe, &task_wt, "delegated edit").unwrap());

        let log_dir = PathBuf::from(&cfg.logs_dir).join("2026/01/01/sample/1");
        fs::create_dir_all(&log_dir).unwrap();
        let job_id = "sample__run-1".to_string();
        let receipt = format!("PASSED | 1 file | tests 2/2 | no public API change | review: full\nbranch: {task_branch}");

        let summary = RunSummary {
            job_id: job_id.clone(),
            job_name: "sample".to_string(),
            job_dir: String::new(),
            run_number: 1,
            timestamp: "2026-01-01 12:00:00".to_string(),
            agent_name: "cinis".to_string(),
            model_name: "local-qwen".to_string(),
            prompt_version: "v1".to_string(),
            project_dir: repo.to_string_lossy().to_string(),
            base_branch: "main".to_string(),
            job_branch: "job/sample".to_string(),
            dependency_mode: "separate".to_string(),
            handoff_dir: String::new(),
            resumed_from_run: None,
            resumed_from_log_dir: None,
            total_retries: 0,
            duration_ms: 100,
            telemetry: Telemetry::default(),
            overall_status: "PASS".to_string(),
            exit_code: EXIT_PASS,
            security: "SECURE".to_string(),
            task_failures: 0,
            test_failures: 0,
            merge_failures: 0,
            setup_failed: false,
            root_sandbox_dir: String::new(),
            log_dir: log_dir.to_string_lossy().to_string(),
            handoff_path: String::new(),
            compact_handoff_path: log_dir
                .join("handoff.compact.json")
                .to_string_lossy()
                .to_string(),
            tasks: vec![TaskSummary {
                name: "task".to_string(),
                agent_name: "cinis".to_string(),
                model_name: "local-qwen".to_string(),
                prompt_version: "v1".to_string(),
                process: "exit 0 (1s)".to_string(),
                process_ok: true,
                worker_status: "PASS".to_string(),
                security: "SECURE".to_string(),
                test_result: "exit 0 (1s)".to_string(),
                branch: task_branch.clone(),
                base_ref: "main".to_string(),
                attempts: 1,
                retried: false,
                duration_ms: 100,
                telemetry: Telemetry::default(),
                attempt_history: Vec::new(),
                stopped_reason: None,
                merge_failed: false,
                merge_note: None,
                skipped: false,
                reused: false,
                reused_from_run: None,
            }],
        };
        let compact = json!({
            "schema_version": "1",
            "job_id": job_id,
            "job_name": "sample",
            "run_number": 1,
            "timestamp": "2026-01-01 12:00:00",
            "overall_status": "PASS",
            "exit_code": 0,
            "security": "SECURE",
            "base_branch": "main",
            "job_branch": "job/sample",
            "total_retries": 0,
            "setup_failed": false,
            "counts": { "total": 1, "passed": 1, "failed": 0, "skipped": 0, "reused": 0, "unsecure": 0, "merge_failed": 0 },
            "changed_files": ["lib.rs"],
            "diff_stats": [],
            "failing_tests": [],
            "tasks": [{
                "name": "task",
                "agent": "cinis",
                "passed": true,
                "process": "exit 0 (1s)",
                "worker_status": "PASS",
                "security": "SECURE",
                "test_result": "exit 0 (1s)",
                "branch": task_branch,
                "attempts": 1,
                "reused": false,
                "skipped": false,
                "merge_failed": false,
                "outcome": "PASSED",
                "receipt": receipt,
            }],
            "next_step_hints": [],
            "handoff_path": "",
            "compact_handoff_path": log_dir.join("handoff.compact.json").to_string_lossy(),
            "summary_path": log_dir.join("summary.json").to_string_lossy(),
            "log_dir": log_dir.to_string_lossy(),
        });
        fs::write(
            log_dir.join("summary.json"),
            serde_json::to_string_pretty(&summary).unwrap(),
        )
        .unwrap();
        fs::write(
            log_dir.join("handoff.compact.json"),
            serde_json::to_string_pretty(&compact).unwrap(),
        )
        .unwrap();
        let mut st = orchestrate::JobState::new("sample", &dir, 1, &log_dir, 1);
        st.state = "finished".to_string();
        st.overall_status = Some("PASS".to_string());
        st.exit_code = Some(0);
        st.compact_handoff_path = Some(
            log_dir
                .join("handoff.compact.json")
                .to_string_lossy()
                .to_string(),
        );
        orchestrate::write_job_state(&log_dir, &st).unwrap();

        let res = delegation_result(&cfg, &job_id).unwrap();
        assert_eq!(res["outcome"], "PASSED");
        assert_eq!(res["receipt"], receipt);
        assert_eq!(res["branch"], task_branch);

        let applied = apply_delegation(&cfg, &job_id).unwrap();
        assert_eq!(applied["applied"], true, "apply failed: {applied}");
        assert_eq!(applied["branch"], task_branch);
        assert!(fs::read_to_string(repo.join("lib.rs"))
            .unwrap()
            .contains("fn zero"));

        // Verify a RETURNED job is refused and returns its branch name.
        let ret_compact = json!({
            "schema_version": "1",
            "job_id": "sample__run-2",
            "job_name": "sample",
            "run_number": 2,
            "timestamp": "2026-01-01 12:05:00",
            "overall_status": "FAIL",
            "exit_code": 2,
            "security": "SECURE",
            "base_branch": "main",
            "job_branch": "job/sample-2",
            "total_retries": 1,
            "setup_failed": false,
            "counts": { "total": 1, "passed": 0, "failed": 1, "skipped": 0, "reused": 0, "unsecure": 0, "merge_failed": 0 },
            "changed_files": ["lib.rs"],
            "diff_stats": [],
            "failing_tests": [],
            "tasks": [{
                "name": "task",
                "agent": "cinis",
                "passed": false,
                "process": "exit 0 (1s)",
                "worker_status": "FAIL",
                "security": "SECURE",
                "test_result": "exit 1 (1s)",
                "branch": "task/sample-2/task",
                "attempts": 2,
                "reused": false,
                "skipped": false,
                "merge_failed": false,
                "outcome": "RETURNED",
                "receipt": "RETURNED | 1 file | tests 0/1 | no public API change | review: full\nreason: acceptance failed",
            }],
            "next_step_hints": [],
            "handoff_path": "",
            "compact_handoff_path": "",
            "summary_path": "",
            "log_dir": "",
        });
        let ret_dir = PathBuf::from(&cfg.logs_dir).join("2026/01/01/sample/2");
        fs::create_dir_all(&ret_dir).unwrap();
        let mut ret_summary = summary.clone();
        ret_summary.job_id = "sample__run-2".to_string();
        ret_summary.run_number = 2;
        ret_summary.overall_status = "FAIL".to_string();
        ret_summary.log_dir = ret_dir.to_string_lossy().to_string();
        fs::write(
            ret_dir.join("summary.json"),
            serde_json::to_string_pretty(&ret_summary).unwrap(),
        )
        .unwrap();
        fs::write(
            ret_dir.join("handoff.compact.json"),
            serde_json::to_string_pretty(&ret_compact).unwrap(),
        )
        .unwrap();
        let mut ret_st = orchestrate::JobState::new("sample", &dir, 2, &ret_dir, 1);
        ret_st.state = "finished".to_string();
        ret_st.overall_status = Some("FAIL".to_string());
        ret_st.compact_handoff_path = Some(
            ret_dir
                .join("handoff.compact.json")
                .to_string_lossy()
                .to_string(),
        );
        orchestrate::write_job_state(&ret_dir, &ret_st).unwrap();

        let refused = apply_delegation(&cfg, "sample__run-2").unwrap();
        assert_eq!(refused["applied"], false);
        assert_eq!(refused["branch"], "task/sample-2/task");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_helpers_clamp_timeout_return_fast_result_and_preserve_job_on_timeout() {
        assert_eq!(clamp_wait_secs(None, 50), None);
        assert_eq!(clamp_wait_secs(Some(0), 50), None);
        assert_eq!(clamp_wait_secs(Some(10), 50), Some(10));
        assert_eq!(clamp_wait_secs(Some(300), 50), Some(50));

        let dir = make_temp_dir("wait_helper");
        let logs = dir.join("logs");
        let log_dir = logs.join("2026/01/01/fast/1");
        fs::create_dir_all(&log_dir).unwrap();

        // Running job times out cleanly without deleting or modifying state.
        let mut st = orchestrate::JobState::new("fast", &dir, 1, &log_dir, 1);
        st.state = "running".to_string();
        orchestrate::write_job_state(&log_dir, &st).unwrap();

        let to = wait_for_job_finish(
            &logs,
            "fast__run-1",
            std::time::Duration::from_millis(80),
            std::time::Duration::from_millis(20),
        )
        .unwrap();
        assert!(
            matches!(to, WaitOutcome::TimedOut(s) if s.job_id == "fast__run-1" && s.state == "running")
        );
        let still_there = orchestrate::resolve_job_state(&logs, "fast__run-1", None).unwrap();
        assert_eq!(still_there.state, "running");

        // Job that finishes in background during wait returns Finished in one call.
        let log_dir_bg = log_dir.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            let mut fin = orchestrate::JobState::new("fast", &log_dir_bg, 1, &log_dir_bg, 1);
            fin.state = "finished".to_string();
            fin.overall_status = Some("PASS".to_string());
            orchestrate::write_job_state(&log_dir_bg, &fin).unwrap();
        });
        let done = wait_for_job_finish(
            &logs,
            "fast__run-1",
            std::time::Duration::from_secs(2),
            std::time::Duration::from_millis(20),
        )
        .unwrap();
        handle.join().unwrap();
        assert!(matches!(done, WaitOutcome::Finished(s) if s.job_id == "fast__run-1"));

        let _ = fs::remove_dir_all(&dir);
    }
}
