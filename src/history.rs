use crate::git::strip_win_prefix;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub job_name: String,
    pub run_number: u32,
    pub timestamp: String,
    pub agent_name: String,
    pub model_name: String,
    pub overall_status: String,
    pub security: String,
    pub task_failures: usize,
    pub test_failures: usize,
    pub setup_failed: bool,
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
    let mut setup_failed = false;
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
        } else if let Some(v) = trimmed.strip_prefix("- Overall security: ") {
            security = v.split_whitespace().next().unwrap_or("UNKNOWN").to_string();
        } else if let Some(v) = trimmed.strip_prefix("- Task failures: ") {
            task_failures = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = trimmed.strip_prefix("- Test failures: ") {
            test_failures = v.trim().parse().unwrap_or(0);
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
                tasks.push(TaskSummary {
                    name: cols[0].to_string(),
                    process: cols[1].to_string(),
                    process_ok: proc_ok,
                    worker_status: cols[2].to_string(),
                    security: cols[3].to_string(),
                    test_result: cols[4].to_string(),
                    branch: cols[5].trim_matches('`').to_string(),
                });
            }
        }
    }

    if job_name.is_empty() {
        return None;
    }

    let overall_status = compute_overall_status(setup_failed, task_failures, test_failures, &security);
    Some(RunSummary {
        job_name,
        run_number,
        timestamp,
        agent_name,
        model_name,
        overall_status,
        security,
        task_failures,
        test_failures,
        setup_failed,
        log_dir: strip_win_prefix(run_dir).to_string_lossy().to_string(),
        handoff_path: strip_win_prefix(&md_path).to_string_lossy().to_string(),
        tasks,
    })
}

pub fn compute_overall_status(
    setup_failed: bool,
    task_failures: usize,
    test_failures: usize,
    security: &str,
) -> String {
    if setup_failed {
        "SETUP_FAILED".to_string()
    } else if task_failures > 0 || test_failures > 0 {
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
