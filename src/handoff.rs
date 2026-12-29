use crate::audit::TaskAudit;
use crate::config::DependencyMode;
use crate::git::strip_win_prefix;
use crate::history::{compute_overall_status, write_run_summary, RunSummary, TaskSummary};
use crate::sandbox::RunResult;
use chrono::Local;
use std::fs;
use std::path::{Path, PathBuf};

// --- report data ---

#[derive(Debug, Clone)]
pub struct StageRecord {
    pub command: String,
    pub result: RunResult,
}

#[derive(Debug, Clone)]
pub struct TaskRecord {
    pub name: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub write_bounds: Vec<String>,
    pub depends_on: Option<String>,
    pub merge_note: Option<String>,
    pub run_result: RunResult,
    pub audit: TaskAudit,
    pub test_result: Option<RunResult>,
    pub diff_stat: String,
}

pub struct HandoffReport {
    pub job_name: String,
    pub run_number: u32,
    pub agent_name: String,
    pub model_name: String,
    pub model_base_url: String,
    pub model_status: String,
    pub project_dir: PathBuf,
    pub root_sandbox_dir: String,
    pub base_branch: String,
    pub job_branch: String,
    pub dependency_mode: DependencyMode,
    pub run_log_dir: PathBuf,
    pub setup_stage: Option<StageRecord>,
    pub tasks: Vec<TaskRecord>,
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
) -> Result<(PathBuf, PathBuf), String> {
    let date_str = Local::now().format("%Y-%m-%d").to_string();
    let file_name = format!("{}_{}_run-{}.md", report.job_name, date_str, report.run_number);

    fs::create_dir_all(handoff_dir)
        .map_err(|e| format!("Failed to create handoff dir {}: {e}", handoff_dir.display()))?;
    let log_handoff_dir = run_log_dir.join("hand off");
    fs::create_dir_all(&log_handoff_dir)
        .map_err(|e| format!("Failed to create log handoff dir {}: {e}", log_handoff_dir.display()))?;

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
    let task_failures = report.tasks.iter().filter(|t| !t.run_result.success()).count();
    let test_failures = report
        .tasks
        .iter()
        .filter(|t| t.test_result.as_ref().map(|r| !r.success()).unwrap_or(false))
        .count();

    let mut md = String::new();
    md.push_str(&format!("# Handoff: {} (run-{})\n\n", report.job_name, report.run_number));
    md.push_str(&format!("- Date: {}\n", Local::now().format("%Y-%m-%d %H:%M:%S")));
    md.push_str(&format!("- Job: {}\n", report.job_name));
    md.push_str(&format!("- Run: {}\n", report.run_number));
    md.push_str(&format!("- Agent: {}\n", report.agent_name));
    md.push_str(&format!("- Model: {}\n", report.model_name));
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
    md.push_str(&format!("- Dependency mode: {:?}\n", report.dependency_mode));
    md.push_str(&format!("- Overall security: {overall_security} ({unsecure_count} unsecure task(s))\n"));
    md.push_str(&format!("- Task failures: {task_failures}\n"));
    md.push_str(&format!("- Test failures: {test_failures}\n"));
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
    md.push_str("| Task | Process | Worker Status | Security | Test | Branch |\n");
    md.push_str("| --- | --- | --- | --- | --- | --- |\n");
    for task in &report.tasks {
        let sec = if task.audit.secure {
            "SECURE"
        } else {
            "UNSECURE"
        };
        let test_col = match task.test_result {
            Some(ref tr) => fmt_exit(tr),
            None => "skipped".to_string(),
        };
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | `{}` |\n",
            task.name,
            fmt_exit(&task.run_result),
            task.audit.worker_status,
            sec,
            test_col,
            task.branch
        ));
    }

    for task in &report.tasks {
        md.push_str(&format!("\n## Task: {}\n\n", task.name));
        md.push_str(&format!("- Branch: `{}`\n", task.branch));
        md.push_str(&format!(
            "- Worktree: `{}`\n",
            strip_win_prefix(&task.worktree).display()
        ));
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
        md.push_str(&format!("- Process: {}\n", fmt_exit(&task.run_result)));
        md.push_str(&format!("- Worker status: {}\n", task.audit.worker_status));
        md.push_str(&format!(
            "- Security: {}\n",
            if task.audit.secure {
                "SECURE"
            } else {
                "UNSECURE"
            }
        ));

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

    let primary_path = handoff_dir.join(&file_name);
    let log_copy_path = log_handoff_dir.join(&file_name);
    fs::write(&primary_path, &md)
        .map_err(|e| format!("Failed to write handoff {}: {e}", primary_path.display()))?;
    fs::write(&log_copy_path, &md)
        .map_err(|e| format!("Failed to write handoff copy {}: {e}", log_copy_path.display()))?;

    let summary_tasks: Vec<TaskSummary> = report
        .tasks
        .iter()
        .map(|t| TaskSummary {
            name: t.name.clone(),
            process: fmt_exit(&t.run_result),
            process_ok: t.run_result.success(),
            worker_status: t.audit.worker_status.clone(),
            security: if t.audit.secure {
                "SECURE".to_string()
            } else {
                "UNSECURE".to_string()
            },
            test_result: t
                .test_result
                .as_ref()
                .map(fmt_exit)
                .unwrap_or_else(|| "skipped".to_string()),
            branch: t.branch.clone(),
        })
        .collect();

    let summary = RunSummary {
        job_name: report.job_name.clone(),
        run_number: report.run_number,
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        agent_name: report.agent_name.clone(),
        model_name: report.model_name.clone(),
        overall_status: compute_overall_status(
            setup_failed,
            task_failures,
            test_failures,
            overall_security,
        ),
        security: overall_security.to_string(),
        task_failures,
        test_failures,
        setup_failed,
        log_dir: strip_win_prefix(&report.run_log_dir).to_string_lossy().to_string(),
        handoff_path: strip_win_prefix(&primary_path).to_string_lossy().to_string(),
        tasks: summary_tasks,
    };
    let _ = write_run_summary(run_log_dir, &summary);

    Ok((primary_path, log_copy_path))
}
