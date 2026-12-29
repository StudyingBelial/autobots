use crate::git::strip_win_prefix;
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

// --- schema ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummary {
    pub name: String,
    pub process: String,
    pub process_ok: bool,
    pub worker_status: String,
    pub security: String,
    pub test_result: String,
    pub branch: String,
    #[serde(default)]
    pub merge_failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_note: Option<String>,
    #[serde(default)]
    pub skipped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub job_name: String,
    pub run_number: u32,
    pub timestamp: String,
    pub agent_name: String,
    pub model_name: String,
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
    pub tasks: Vec<TaskSummary>,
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
        .find(|p| p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("md")).unwrap_or(false))?;

    let text = fs::read_to_string(&md_path).ok()?;
    let mut job_name = String::new();
    let mut run_number: u32 = 1;
    let mut timestamp = String::new();
    let mut agent_name = String::new();
    let mut model_name = String::new();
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
        } else if in_table && trimmed.starts_with('|') && !trimmed.starts_with("| Task |") && !trimmed.starts_with("| ---") {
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
                    process: cols[1].to_string(),
                    process_ok: proc_ok,
                    worker_status: cols[2].to_string(),
                    security: cols[3].to_string(),
                    test_result: cols[4].to_string(),
                    branch: cols[5].trim_matches('`').to_string(),
                    merge_failed: false,
                    merge_note: None,
                    skipped,
                });
            }
        }
    }

    if job_name.is_empty() {
        return None;
    }

    let overall_status =
        compute_overall_status(setup_failed, task_failures, test_failures, merge_failures, &security);
    let exit_code = exit_code_for_status(&overall_status);
    Some(RunSummary {
        job_name,
        run_number,
        timestamp,
        agent_name,
        model_name,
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
        "{:<4} {:<19} {:<20} {:<5} {:<10} {:<13} {:<8} {}",
        "#", "Date", "Job", "Run", "Agent", "Status", "Tasks", "Security"
    );
    println!("{}", "-".repeat(92));
    for (idx, r) in runs.iter().enumerate() {
        let passed = r.tasks.iter().filter(|t| t.process_ok).count();
        let total = r.tasks.len();
        let tasks_col = format!("{passed}/{total}");
        let job_col = if r.job_name.len() > 20 {
            format!("{}...", &r.job_name[..17])
        } else {
            r.job_name.clone()
        };
        println!(
            "{:<4} {:<19} {:<20} {:<5} {:<10} {:<13} {:<8} {}",
            idx + 1,
            r.timestamp,
            job_col,
            r.run_number,
            r.agent_name,
            r.overall_status,
            tasks_col,
            r.security
        );
    }
    println!("\nUse `/history <number>` to inspect individual agent runs.");
}

pub fn print_run_detail(run: &RunSummary) {
    println!("=== RUN DETAIL: {} (run-{}) ===", run.job_name, run.run_number);
    println!("Date:     {}", run.timestamp);
    println!("Agent:    {}", run.agent_name);
    println!("Model:    {}", run.model_name);
    println!("Status:   {}", run.overall_status);
    println!("Security: {}", run.security);
    println!("Handoff:  {}", run.handoff_path);
    println!("Logs:     {}", run.log_dir);
    if run.tasks.is_empty() {
        println!("\nNo task records.");
        return;
    }
    println!(
        "\n{:<22} {:<16} {:<10} {:<10} {:<16} {}",
        "Task", "Process", "Worker", "Security", "Test", "Branch"
    );
    println!("{}", "-".repeat(94));
    for t in &run.tasks {
        println!(
            "{:<22} {:<16} {:<10} {:<10} {:<16} {}",
            t.name, t.process, t.worker_status, t.security, t.test_result, t.branch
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

        assert_eq!(compute_overall_status(false, 0, 0, 0, "UNSECURE"), "UNSECURE");
        assert_eq!(exit_code_for_status("UNSECURE"), EXIT_UNSECURE);

        assert_eq!(compute_overall_status(false, 1, 0, 0, "UNSECURE"), "FAIL");
        assert_eq!(compute_overall_status(false, 0, 1, 0, "SECURE"), "FAIL");
        assert_eq!(compute_overall_status(false, 0, 0, 1, "SECURE"), "FAIL");
        assert_eq!(exit_code_for_status("FAIL"), EXIT_FAIL);

        assert_eq!(compute_overall_status(true, 1, 1, 1, "UNSECURE"), "SETUP_FAILED");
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
        assert!(!parsed.tasks[0].merge_failed);
        assert!(!parsed.tasks[0].skipped);
    }
}
