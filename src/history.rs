use crate::git::strip_win_prefix;
use crate::telemetry::{self, Telemetry};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

// --- exit codes ---

pub const EXIT_PASS: u8 = 0;
pub const EXIT_ERROR: u8 = 1;
pub const EXIT_FAIL: u8 = 2;
pub const EXIT_UNSECURE: u8 = 3;
pub const EXIT_SETUP_FAILED: u8 = 4;

pub fn exit_code_for_status(status: &str) -> u8 {
    match status.to_ascii_uppercase().as_str() {
        "PASS" => EXIT_PASS,
        "FAIL" => EXIT_FAIL,
        "UNSECURE" => EXIT_UNSECURE,
        "SETUP_FAILED" => EXIT_SETUP_FAILED,
        _ => EXIT_ERROR,
    }
}

pub fn make_job_id(job_name: &str, run_number: u32) -> String {
    format!("{job_name}__run-{run_number}")
}

// --- schema ---

fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptSummary {
    pub attempt: u32,
    pub process: String,
    pub process_ok: bool,
    pub worker_status: String,
    pub security: String,
    pub test_result: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub telemetry: Telemetry,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failure_reasons: Vec<String>,
    #[serde(default)]
    pub resumed_session: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummary {
    pub name: String,
    #[serde(default)]
    pub agent_name: String,
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub prompt_version: String,
    pub process: String,
    pub process_ok: bool,
    pub worker_status: String,
    pub security: String,
    pub test_result: String,
    pub branch: String,
    #[serde(default)]
    pub base_ref: String,
    #[serde(default = "default_one")]
    pub attempts: u32,
    #[serde(default)]
    pub retried: bool,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub telemetry: Telemetry,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempt_history: Vec<AttemptSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
    #[serde(default)]
    pub merge_failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_note: Option<String>,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default)]
    pub reused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_from_run: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    #[serde(default)]
    pub job_id: String,
    pub job_name: String,
    #[serde(default)]
    pub job_dir: String,
    pub run_number: u32,
    pub timestamp: String,
    pub agent_name: String,
    pub model_name: String,
    #[serde(default)]
    pub prompt_version: String,
    #[serde(default)]
    pub project_dir: String,
    #[serde(default)]
    pub base_branch: String,
    #[serde(default)]
    pub job_branch: String,
    #[serde(default)]
    pub dependency_mode: String,
    #[serde(default)]
    pub handoff_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from_run: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from_log_dir: Option<String>,
    #[serde(default)]
    pub total_retries: u32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub telemetry: Telemetry,
    pub overall_status: String,
    #[serde(default)]
    pub exit_code: u8,
    pub security: String,
    pub task_failures: usize,
    pub test_failures: usize,
    #[serde(default)]
    pub merge_failures: usize,
    pub setup_failed: bool,
    #[serde(default)]
    pub root_sandbox_dir: String,
    pub log_dir: String,
    pub handoff_path: String,
    #[serde(default)]
    pub compact_handoff_path: String,
    pub tasks: Vec<TaskSummary>,
}

impl TaskSummary {
    pub fn passed_cleanly(&self) -> bool {
        if self.skipped || self.merge_failed || !self.process_ok {
            return false;
        }
        if !self.security.eq_ignore_ascii_case("SECURE") {
            return false;
        }
        if !self.worker_status.eq_ignore_ascii_case("PASS") {
            return false;
        }
        let test_trimmed = self.test_result.trim();
        test_trimmed.eq_ignore_ascii_case("skipped") || test_trimmed.starts_with("exit 0 ")
    }
}

// --- persistence ---

pub fn write_run_summary(run_log_dir: &Path, summary: &RunSummary) -> Result<(), String> {
    let path = run_log_dir.join("summary.json");
    let content = serde_json::to_string_pretty(summary)
        .map_err(|e| format!("Failed to serialize run summary: {e}"))?;
    fs::write(&path, format!("{content}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

fn parse_handoff_fallback(run_dir: &Path) -> Option<RunSummary> {
    let handoff_dir = run_dir.join("hand off");
    let md_path = fs::read_dir(&handoff_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("md"))
                .unwrap_or(false)
        })?;

    let text = fs::read_to_string(&md_path).ok()?;
    let mut job_name = String::new();
    let mut run_number: u32 = 1;
    let mut timestamp = String::new();
    let mut agent_name = String::new();
    let mut model_name = String::new();
    let mut project_dir = String::new();
    let mut base_branch = String::new();
    let mut job_branch = String::new();
    let mut dependency_mode = String::new();
    let mut security = "UNKNOWN".to_string();
    let mut task_failures: usize = 0;
    let mut test_failures: usize = 0;
    let mut merge_failures: usize = 0;
    let mut setup_failed = false;
    let mut root_sandbox_dir = String::new();
    let mut tasks = Vec::new();
    let mut in_table = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("- Date: ") {
            timestamp = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Job: ") {
            job_name = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Run: ") {
            run_number = v.trim().parse().unwrap_or(1);
        } else if let Some(v) = trimmed.strip_prefix("- Agent: ") {
            agent_name = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Model: ") {
            model_name = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Project: ") {
            project_dir = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Base branch: ") {
            base_branch = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Job branch: ") {
            job_branch = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Dependency mode: ") {
            dependency_mode = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Root sandbox: ") {
            let val = v.trim();
            if val != "(none)" {
                root_sandbox_dir = val.to_string();
            }
        } else if let Some(v) = trimmed.strip_prefix("- Overall security: ") {
            security = v.split_whitespace().next().unwrap_or("UNKNOWN").to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Task failures: ") {
            task_failures = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = trimmed.strip_prefix("- Test failures: ") {
            test_failures = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = trimmed.strip_prefix("- Merge failures: ") {
            merge_failures = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = trimmed.strip_prefix("- Setup failed: ") {
            setup_failed = v.trim().eq_ignore_ascii_case("true");
        } else if trimmed == "## Task Summary" {
            in_table = true;
        } else if in_table && trimmed.starts_with("## ") {
            in_table = false;
        } else if in_table
            && trimmed.starts_with('|')
            && !trimmed.starts_with("| Task |")
            && !trimmed.starts_with("| ---")
        {
            let cols: Vec<&str> = trimmed
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim())
                .collect();
            if cols.len() >= 6 {
                let proc_ok = cols[1].starts_with("exit 0 ");
                let skipped = cols[1].eq_ignore_ascii_case("skipped");
                tasks.push(TaskSummary {
                    name: cols[0].to_string(),
                    agent_name: agent_name.clone(),
                    model_name: model_name.clone(),
                    prompt_version: String::new(),
                    process: cols[1].to_string(),
                    process_ok: proc_ok,
                    worker_status: cols[2].to_string(),
                    security: cols[3].to_string(),
                    test_result: cols[4].to_string(),
                    branch: cols[5].trim_matches('`').to_string(),
                    base_ref: String::new(),
                    attempts: 1,
                    retried: false,
                    duration_ms: 0,
                    telemetry: Telemetry::default(),
                    attempt_history: Vec::new(),
                    stopped_reason: None,
                    merge_failed: false,
                    merge_note: None,
                    skipped,
                    reused: false,
                    reused_from_run: None,
                });
            }
        }
    }

    if job_name.is_empty() {
        return None;
    }

    let overall_status = compute_overall_status(
        setup_failed,
        task_failures,
        test_failures,
        merge_failures,
        &security,
    );
    let exit_code = exit_code_for_status(&overall_status);
    Some(RunSummary {
        job_id: make_job_id(&job_name, run_number),
        job_name,
        job_dir: String::new(),
        run_number,
        timestamp,
        agent_name,
        model_name,
        prompt_version: String::new(),
        project_dir,
        base_branch,
        job_branch,
        dependency_mode,
        handoff_dir: String::new(),
        resumed_from_run: None,
        resumed_from_log_dir: None,
        total_retries: 0,
        duration_ms: 0,
        telemetry: Telemetry::default(),
        overall_status,
        exit_code,
        security,
        task_failures,
        test_failures,
        merge_failures,
        setup_failed,
        root_sandbox_dir,
        log_dir: strip_win_prefix(run_dir).to_string_lossy().to_string(),
        handoff_path: strip_win_prefix(&md_path).to_string_lossy().to_string(),
        compact_handoff_path: String::new(),
        tasks,
    })
}

pub fn compute_overall_status(
    setup_failed: bool,
    task_failures: usize,
    test_failures: usize,
    merge_failures: usize,
    security: &str,
) -> String {
    if setup_failed {
        "SETUP_FAILED".to_string()
    } else if task_failures > 0 || test_failures > 0 || merge_failures > 0 {
        "FAIL".to_string()
    } else if !security.eq_ignore_ascii_case("SECURE") {
        "UNSECURE".to_string()
    } else {
        "PASS".to_string()
    }
}

// --- scanning ---

fn walk_for_runs(dir: &Path, depth: usize, out: &mut Vec<RunSummary>) {
    if depth > 6 {
        return;
    }
    let summary_path = dir.join("summary.json");
    if summary_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&summary_path) {
            if let Ok(summary) = serde_json::from_str::<RunSummary>(&raw) {
                out.push(summary);
                return;
            }
        }
    }
    if dir.join("hand off").is_dir() {
        if let Some(summary) = parse_handoff_fallback(dir) {
            out.push(summary);
            return;
        }
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "worktrees" | "tasks" | "stages" | "hand off") {
                continue;
            }
            walk_for_runs(&p, depth + 1, out);
        }
    }
}

pub fn collect_runs(logs_root: &Path) -> Vec<RunSummary> {
    let mut runs = Vec::new();
    if logs_root.is_dir() {
        walk_for_runs(logs_root, 0, &mut runs);
    }
    runs.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.run_number.cmp(&a.run_number))
    });
    runs
}

// --- rendering ---

pub fn print_runs(runs: &[RunSummary]) {
    if runs.is_empty() {
        println!("No run history found.");
        return;
    }
    println!(
        "{:<4} {:<19} {:<20} {:<5} {:<10} {:<13} {:<8} {:<9} {:<9} {}",
        "#", "Date", "Job", "Run", "Agent", "Status", "Tasks", "Duration", "Tokens", "Security"
    );
    println!("{}", "-".repeat(112));
    for (idx, r) in runs.iter().enumerate() {
        let passed = r.tasks.iter().filter(|t| t.passed_cleanly()).count();
        let total = r.tasks.len();
        let tasks_col = format!("{passed}/{total}");
        let job_col = if r.job_name.len() > 20 {
            format!("{}...", &r.job_name[..17])
        } else {
            r.job_name.clone()
        };
        let dur_ms = if r.duration_ms > 0 {
            r.duration_ms
        } else {
            r.telemetry.duration_ms
        };
        let dur_col = if dur_ms > 0 {
            telemetry::format_duration_ms(dur_ms)
        } else {
            "-".to_string()
        };
        let tok_col = if r.telemetry.total_tokens > 0 {
            telemetry::format_tokens_compact(r.telemetry.total_tokens)
        } else {
            "-".to_string()
        };
        println!(
            "{:<4} {:<19} {:<20} {:<5} {:<10} {:<13} {:<8} {:<9} {:<9} {}",
            idx + 1,
            r.timestamp,
            job_col,
            r.run_number,
            r.agent_name,
            r.overall_status,
            tasks_col,
            dur_col,
            tok_col,
            r.security
        );
    }
    println!("\nUse `/history <number>` to inspect individual runs, or `/eval` / `/compare` for metrics.");
}

pub fn print_run_detail(run: &RunSummary) {
    println!(
        "=== RUN DETAIL: {} (run-{}) ===",
        run.job_name, run.run_number
    );
    println!("Date:     {}", run.timestamp);
    println!("Agent:    {}", run.agent_name);
    println!("Model:    {}", run.model_name);
    if !run.prompt_version.is_empty() {
        println!("Prompt:   {}", run.prompt_version);
    }
    if let Some(prev) = run.resumed_from_run {
        println!("Resumed:  from run-{prev}");
    }
    if run.total_retries > 0 {
        println!("Retries:  {}", run.total_retries);
    }
    let dur_ms = if run.duration_ms > 0 {
        run.duration_ms
    } else {
        run.telemetry.duration_ms
    };
    if dur_ms > 0 {
        println!("Duration: {}", telemetry::format_duration_ms(dur_ms));
    }
    if !run.telemetry.is_empty() {
        println!(
            "Telemetry: tokens={} (in={} out={} cache_r={} cache_w={}) tools={} turns={}",
            run.telemetry.total_tokens,
            run.telemetry.input_tokens,
            run.telemetry.output_tokens,
            run.telemetry.cache_read_tokens,
            run.telemetry.cache_write_tokens,
            run.telemetry.tool_calls,
            run.telemetry.turns
        );
    }
    println!("Status:   {}", run.overall_status);
    println!("Security: {}", run.security);
    println!("Handoff:  {}", run.handoff_path);
    println!("Logs:     {}", run.log_dir);
    if run.tasks.is_empty() {
        println!("\nNo task records.");
        return;
    }
    println!(
        "\n{:<18} {:<9} {:<5} {:<9} {:<7} {:<6} {:<15} {:<9} {:<9} {}",
        "Task",
        "Agent",
        "Tries",
        "Tokens",
        "Tools",
        "Turns",
        "Process",
        "Worker",
        "Security",
        "Test"
    );
    println!("{}", "-".repeat(118));
    for t in &run.tasks {
        let tries = if t.reused {
            "reuse".to_string()
        } else {
            t.attempts.to_string()
        };
        let agent_col = if t.agent_name.is_empty() {
            run.agent_name.as_str()
        } else {
            t.agent_name.as_str()
        };
        let tok_col = if t.telemetry.total_tokens > 0 {
            telemetry::format_tokens_compact(t.telemetry.total_tokens)
        } else {
            "-".to_string()
        };
        let tools_col = if t.telemetry.tool_calls > 0 {
            t.telemetry.tool_calls.to_string()
        } else {
            "-".to_string()
        };
        let turns_col = if t.telemetry.turns > 0 {
            t.telemetry.turns.to_string()
        } else {
            "-".to_string()
        };
        println!(
            "{:<18} {:<9} {:<5} {:<9} {:<7} {:<6} {:<15} {:<9} {:<9} {}",
            t.name,
            agent_col,
            tries,
            tok_col,
            tools_col,
            turns_col,
            t.process,
            t.worker_status,
            t.security,
            t.test_result
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_status_and_exit_codes() {
        assert_eq!(compute_overall_status(false, 0, 0, 0, "SECURE"), "PASS");
        assert_eq!(exit_code_for_status("PASS"), EXIT_PASS);

        assert_eq!(
            compute_overall_status(false, 0, 0, 0, "UNSECURE"),
            "UNSECURE"
        );
        assert_eq!(exit_code_for_status("UNSECURE"), EXIT_UNSECURE);

        assert_eq!(compute_overall_status(false, 1, 0, 0, "UNSECURE"), "FAIL");
        assert_eq!(compute_overall_status(false, 0, 1, 0, "SECURE"), "FAIL");
        assert_eq!(compute_overall_status(false, 0, 0, 1, "SECURE"), "FAIL");
        assert_eq!(exit_code_for_status("FAIL"), EXIT_FAIL);

        assert_eq!(
            compute_overall_status(true, 1, 1, 1, "UNSECURE"),
            "SETUP_FAILED"
        );
        assert_eq!(exit_code_for_status("SETUP_FAILED"), EXIT_SETUP_FAILED);
    }

    #[test]
    fn legacy_summary_json_still_deserializes() {
        let raw = r#"{
            "job_name": "legacy",
            "run_number": 1,
            "timestamp": "2026-01-01 00:00:00",
            "agent_name": "cinis",
            "model_name": "m",
            "overall_status": "PASS",
            "security": "SECURE",
            "task_failures": 0,
            "test_failures": 0,
            "setup_failed": false,
            "log_dir": "C:\\logs",
            "handoff_path": "C:\\handoff.md",
            "tasks": [{
                "name": "t1",
                "process": "exit 0 (1s)",
                "process_ok": true,
                "worker_status": "PASS",
                "security": "SECURE",
                "test_result": "skipped",
                "branch": "task/legacy/t1"
            }]
        }"#;
        let parsed: RunSummary = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.exit_code, 0);
        assert_eq!(parsed.merge_failures, 0);
        assert_eq!(parsed.root_sandbox_dir, "");
        assert_eq!(parsed.total_retries, 0);
        assert_eq!(parsed.resumed_from_run, None);
        assert_eq!(parsed.job_id, "");
        assert_eq!(parsed.compact_handoff_path, "");
        assert!(!parsed.tasks[0].merge_failed);
        assert!(!parsed.tasks[0].skipped);
        assert_eq!(parsed.tasks[0].attempts, 1);
        assert!(!parsed.tasks[0].retried);
        assert!(!parsed.tasks[0].reused);
        assert_eq!(parsed.prompt_version, "");
        assert_eq!(parsed.duration_ms, 0);
        assert!(parsed.telemetry.is_empty());
        assert_eq!(parsed.tasks[0].prompt_version, "");
        assert_eq!(parsed.tasks[0].duration_ms, 0);
        assert!(parsed.tasks[0].telemetry.is_empty());
        assert!(parsed.tasks[0].passed_cleanly());
    }

    #[test]
    fn task_passed_cleanly_checks_all_gates() {
        let base = TaskSummary {
            name: "t".to_string(),
            agent_name: "cinis".to_string(),
            model_name: "m".to_string(),
            prompt_version: "fnv1a:0123456789ab".to_string(),
            process: "exit 0 (2s)".to_string(),
            process_ok: true,
            worker_status: "PASS".to_string(),
            security: "SECURE".to_string(),
            test_result: "exit 0 (1s)".to_string(),
            branch: "task/demo/t".to_string(),
            base_ref: "job/demo".to_string(),
            attempts: 2,
            retried: true,
            duration_ms: 2000,
            telemetry: Telemetry::default(),
            attempt_history: Vec::new(),
            stopped_reason: None,
            merge_failed: false,
            merge_note: None,
            skipped: false,
            reused: false,
            reused_from_run: None,
        };
        assert!(base.passed_cleanly());

        let mut t = base.clone();
        t.test_result = "skipped".to_string();
        assert!(t.passed_cleanly());

        let mut t = base.clone();
        t.test_result = "exit 101 (1s)".to_string();
        assert!(!t.passed_cleanly());

        let mut t = base.clone();
        t.process_ok = false;
        assert!(!t.passed_cleanly());

        let mut t = base.clone();
        t.security = "UNSECURE".to_string();
        assert!(!t.passed_cleanly());

        let mut t = base.clone();
        t.worker_status = "FAIL".to_string();
        assert!(!t.passed_cleanly());

        let mut t = base.clone();
        t.worker_status = "BLOCKED".to_string();
        assert!(!t.passed_cleanly());

        let mut t = base.clone();
        t.merge_failed = true;
        assert!(!t.passed_cleanly());

        let mut t = base.clone();
        t.skipped = true;
        assert!(!t.passed_cleanly());
    }
}
