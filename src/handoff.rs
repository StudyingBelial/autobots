use crate::audit::TaskAudit;
use crate::config::DependencyMode;
use crate::git::strip_win_prefix;
use crate::history::{
    compute_overall_status, exit_code_for_status, write_run_summary, AttemptSummary, RunSummary,
    TaskSummary,
};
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
    pub agent_name: String,
    pub model_name: String,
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
    pub run_result: RunResult,
    pub audit: TaskAudit,
    pub test_result: Option<RunResult>,
    pub test_result_label: Option<String>,
    pub process_label: Option<String>,
    pub diff_stat: String,
}

pub struct HandoffReport {
    pub job_name: String,
    pub job_dir: PathBuf,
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
    pub resumed_from_run: Option<u32>,
    pub resumed_from_log_dir: Option<String>,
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
) -> Result<(PathBuf, PathBuf, RunSummary), String> {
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
    let task_failures = report
        .tasks
        .iter()
        .filter(|t| !t.skipped && !t.reused && !t.run_result.success())
        .count();
    let test_failures = report
        .tasks
        .iter()
        .filter(|t| t.test_result.as_ref().map(|r| !r.success()).unwrap_or(false))
        .count();
    let merge_failures = report.tasks.iter().filter(|t| t.merge_failed).count();
    let total_retries: u32 = report
        .tasks
        .iter()
        .filter(|t| !t.skipped && !t.reused)
        .map(|t| t.attempts.saturating_sub(1))
        .sum();

    let mut md = String::new();
    md.push_str(&format!("# Handoff: {} (run-{})\n\n", report.job_name, report.run_number));
    md.push_str(&format!("- Date: {}\n", Local::now().format("%Y-%m-%d %H:%M:%S")));
    md.push_str(&format!("- Job: {}\n", report.job_name));
    md.push_str(&format!("- Run: {}\n", report.run_number));
    if let Some(prev) = report.resumed_from_run {
        md.push_str(&format!("- Resumed from: run-{prev}\n"));
    }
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
    md.push_str(&format!("- Total retries: {total_retries}\n"));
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
    md.push_str("| Task | Agent | Attempts | Process | Worker Status | Security | Test | Branch |\n");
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
                    if a.resumed_session { "continued" } else { "fresh" },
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
            agent_name: t.agent_name.clone(),
            model_name: t.model_name.clone(),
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

    let summary = RunSummary {
        job_name: report.job_name.clone(),
        job_dir: strip_win_prefix(&report.job_dir).to_string_lossy().to_string(),
        run_number: report.run_number,
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        agent_name: report.agent_name.clone(),
        model_name: report.model_name.clone(),
        project_dir: strip_win_prefix(&report.project_dir).to_string_lossy().to_string(),
        base_branch: report.base_branch.clone(),
        job_branch: report.job_branch.clone(),
        dependency_mode: format!("{:?}", report.dependency_mode),
        handoff_dir: strip_win_prefix(handoff_dir).to_string_lossy().to_string(),
        resumed_from_run: report.resumed_from_run,
        resumed_from_log_dir: report.resumed_from_log_dir.clone(),
        total_retries,
        overall_status,
        exit_code,
        security: overall_security.to_string(),
        task_failures,
        test_failures,
        merge_failures,
        setup_failed,
        root_sandbox_dir: report.root_sandbox_dir.clone(),
        log_dir: strip_win_prefix(&report.run_log_dir).to_string_lossy().to_string(),
        handoff_path: strip_win_prefix(&primary_path).to_string_lossy().to_string(),
        tasks: summary_tasks,
    };
    write_run_summary(run_log_dir, &summary)?;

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
        let base = std::env::temp_dir().join(format!("automationjob-handoff-{nanos}"));
        let handoff_dir = base.join("handoff");
        let run_log_dir = base.join("run");
        fs::create_dir_all(run_log_dir.join("summary.json")).unwrap();

        let report = HandoffReport {
            job_name: "demo".to_string(),
            job_dir: base.clone(),
            run_number: 1,
            agent_name: "cinis".to_string(),
            model_name: "m".to_string(),
            model_base_url: "http://127.0.0.1:8080/v1".to_string(),
            model_status: "skipped".to_string(),
            project_dir: base.clone(),
            root_sandbox_dir: String::new(),
            base_branch: "main".to_string(),
            job_branch: "job/demo".to_string(),
            dependency_mode: DependencyMode::Separate,
            resumed_from_run: None,
            resumed_from_log_dir: None,
            run_log_dir: run_log_dir.clone(),
            setup_stage: None,
            tasks: Vec::new(),
        };

        let res = write_handoff(&handoff_dir, &run_log_dir, &report);
        assert!(res.is_err(), "expected summary.json write error to propagate");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_handoff_records_retries_agents_and_resume_metadata() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("automationjob-handoff-retry-{nanos}"));
        let handoff_dir = base.join("handoff");
        let run_log_dir = base.join("run-2");
        fs::create_dir_all(&run_log_dir).unwrap();

        let reused_task = TaskRecord {
            name: "plan".to_string(),
            agent_name: "argus".to_string(),
            model_name: "m-review".to_string(),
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
            run_result: RunResult {
                exit_code: None,
                timed_out: false,
                duration_secs: 0,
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
        };

        let retried_task = TaskRecord {
            name: "impl".to_string(),
            agent_name: "cinis".to_string(),
            model_name: "m-code".to_string(),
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
            run_result: RunResult {
                exit_code: Some(0),
                timed_out: false,
                duration_secs: 4,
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
                stdout: "ok".to_string(),
                stderr: String::new(),
            }),
            test_result_label: None,
            process_label: None,
            diff_stat: "src/main.rs | 2 +-".to_string(),
        };

        let report = HandoffReport {
            job_name: "demo".to_string(),
            job_dir: base.join("job"),
            run_number: 2,
            agent_name: "cinis".to_string(),
            model_name: "m-code".to_string(),
            model_base_url: "http://127.0.0.1:8080/v1".to_string(),
            model_status: "skipped".to_string(),
            project_dir: base.join("proj"),
            root_sandbox_dir: String::new(),
            base_branch: "main".to_string(),
            job_branch: "job/demo".to_string(),
            dependency_mode: DependencyMode::DependentAutoMerge,
            resumed_from_run: Some(1),
            resumed_from_log_dir: Some(base.join("run-1").to_string_lossy().to_string()),
            run_log_dir: run_log_dir.clone(),
            setup_stage: None,
            tasks: vec![reused_task, retried_task],
        };

        let (md_path, _copy, summary) = write_handoff(&handoff_dir, &run_log_dir, &report).unwrap();
        assert_eq!(summary.overall_status, "PASS");
        assert_eq!(summary.exit_code, 0);
        assert_eq!(summary.total_retries, 1);
        assert_eq!(summary.resumed_from_run, Some(1));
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

        let _ = fs::remove_dir_all(&base);
    }
}
