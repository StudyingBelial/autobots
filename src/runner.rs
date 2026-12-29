use crate::agents::{self, AgentInfo};
use crate::audit;
use crate::config::{
    effective_base_branch, effective_handoff_dir, load_config, resolve_config_path,
    sync_pi_models_json, Config,
};
use crate::deps;
use crate::git;
use crate::handoff::{self, HandoffReport, StageRecord, TaskRecord};
use crate::job;
use crate::sandbox;
use chrono::Local;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

// --- interactive helpers ---

fn prompt_line(label: &str) -> String {
    print!("{label}: ");
    let _ = io::stdout().flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
    s.trim().to_string()
}

fn select_agent(agents_dir: &Path, override_name: Option<&str>) -> Result<AgentInfo, String> {
    let mut list = agents::list_agents(agents_dir);
    if list.is_empty() {
        let _ = agents::sync_packaged_agents(agents_dir, false)?;
        list = agents::list_agents(agents_dir);
    }
    if list.is_empty() {
        return Err(format!("No agents found in {}", agents_dir.display()));
    }

    if let Some(name) = override_name {
        return list
            .into_iter()
            .find(|a| a.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("Agent '{name}' not found in {}", agents_dir.display()));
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

// --- model init ---

fn probe_health(url: &str) -> bool {
    Command::new("curl.exe")
        .args(["-fsS", "--max-time", "2", url])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ensure_model_ready(cfg: &Config, skip: bool) -> Result<String, String> {
    if skip {
        return Ok("skipped_by_flag".to_string());
    }
    let health_url = cfg.model_health_url.trim();
    if health_url.is_empty() {
        return Ok("health_check_skipped".to_string());
    }
    if probe_health(health_url) {
        println!("Model server already running at {}", cfg.model_base_url);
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

    println!("Launching model loader: {}", loader_path.display());
    let work_dir = loader_path
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());
    let loader_str = loader_path.to_string_lossy().to_string();
    let ps_cmd = format!(
        "Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','call','\"{loader_str}\"') -WorkingDirectory '{work_dir}'"
    );
    let launched = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &ps_cmd])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !launched {
        return Err("Failed to launch model loader window.".to_string());
    }

    let timeout = Duration::from_secs(cfg.model_start_timeout);
    let start = Instant::now();
    print!("Waiting for model server");
    let _ = io::stdout().flush();
    while start.elapsed() < timeout {
        if probe_health(health_url) {
            println!("\nModel server ready at {}", cfg.model_base_url);
            return Ok("started_by_orchestrator".to_string());
        }
        print!(".");
        let _ = io::stdout().flush();
        thread::sleep(Duration::from_secs(2));
    }
    println!();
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

pub fn run_job(
    config_override: Option<&Path>,
    agent_override: Option<&str>,
    job_override: Option<&str>,
    no_model_start: bool,
) -> Result<(), String> {
    let tc = deps::ensure_dependencies(false)?;
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    sync_pi_models_json(&cfg)?;

    let model_status = ensure_model_ready(&cfg, no_model_start)?;
    let agent = select_agent(Path::new(&cfg.agents_dir), agent_override)?;
    let profile = agents::resolve_profile(&cfg, &agent);

    let job_input = match job_override {
        Some(j) => j.to_string(),
        None => prompt_line("\nEnter job name or full folder path"),
    };
    let job_dir = job::resolve_job_dir(&job_input, Path::new(&cfg.jobs_dir))?;
    let loaded = job::load_job(&job_dir)?;

    git::verify_sandbox_root(&loaded.project_dir, &cfg.root_sandbox_dir)?;
    let _current_branch = git::verify_clean_repo(&tc.git, &loaded.project_dir)?;

    let base_branch = effective_base_branch(&cfg, loaded.base_branch.as_deref());
    let dep_mode = loaded.dependency_mode.unwrap_or(cfg.dependency_mode);
    let task_timeout = Duration::from_secs(loaded.task_timeout_secs.unwrap_or(cfg.task_timeout_secs));
    let (run_number, run_log_dir) = allocate_run_dir(Path::new(&cfg.logs_dir), &loaded.name)?;
    let worktrees_root = run_log_dir.join("worktrees");

    let job_branch = git::create_job_branch(
        &tc.git,
        &loaded.project_dir,
        &loaded.name,
        &base_branch,
        run_number,
    )?;

    println!("\n=== RUN INITIALIZED ===");
    println!("Job:          {}", loaded.name);
    println!("Run:          {}", run_number);
    println!("Agent:        {}", agent.name);
    println!("Base branch:  {}", base_branch);
    println!("Job branch:   {}", job_branch);
    println!("Dep mode:     {:?}", dep_mode);
    println!("Tasks:        {}", loaded.tasks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(" -> "));

    let pi_invocation = deps::resolve_pi_invocation(&tc);
    let agents_md = agent.dir.join("AGENTS.md");
    let agents_md_opt = agents_md.is_file().then_some(agents_md.as_path());

    let mut setup_stage = None;
    let mut setup_failed = false;
    if let Some(ref cmd_str) = loaded.setup_cmd {
        println!("\n--- SETUP: {cmd_str} ---");
        let s_dir = run_log_dir.join("stages").join("setup");
        let res = sandbox::run_powershell_cmd(
            cmd_str,
            &loaded.project_dir,
            task_timeout,
            &s_dir.join("stdout.log"),
            &s_dir.join("stderr.log"),
        )?;
        setup_failed = !res.success();
        println!(
            "Setup result: {}",
            if setup_failed { "FAILED" } else { "OK" }
        );
        setup_stage = Some(StageRecord {
            command: cmd_str.clone(),
            result: res,
        });
    }

    let mut task_records = Vec::new();
    if !setup_failed {
        for task in &loaded.tasks {
            println!("\n=== TASK: {} ===", task.name);
            let task_log_dir = run_log_dir.join("tasks").join(&task.name);
            let session_dir = task_log_dir.join("session");
            let events_path = task_log_dir.join("events.jsonl");
            let stderr_path = task_log_dir.join("stderr.log");
            fs::create_dir_all(&session_dir)
                .map_err(|e| format!("Failed to create {}: {e}", session_dir.display()))?;

            let (task_branch, wt_dir) = git::create_task_worktree(
                &tc.git,
                &loaded.project_dir,
                &worktrees_root,
                &job_branch,
                &task.name,
                run_number,
            )?;
            println!("Branch:   {task_branch}");
            println!("Worktree: {}", git::strip_win_prefix(&wt_dir).display());

            let before = git::snapshot_worktree(&tc.git, &wt_dir)?;
            let run_result = sandbox::run_pi_task(
                &pi_invocation,
                &wt_dir,
                &session_dir,
                &events_path,
                &stderr_path,
                &cfg.model_provider,
                &cfg.model_name,
                agents_md_opt,
                &profile.tools,
                &profile.exclude_tools,
                &profile.extensions,
                &profile.skills,
                &task.instructions_path,
                task_timeout,
            )?;
            let after = git::snapshot_worktree(&tc.git, &wt_dir)?;

            let task_audit = audit::audit_task(
                &before,
                &after,
                &task.write_bounds,
                &events_path,
                &wt_dir,
                &loaded.project_dir,
                &task_log_dir,
            );
            let diff_stat = git::diff_stat(&tc.git, &wt_dir);

            let test_result = if let Some(ref test_cmd) = loaded.test_cmd {
                println!("Running test_cmd for '{}'...", task.name);
                Some(sandbox::run_powershell_cmd(
                    test_cmd,
                    &wt_dir,
                    task_timeout,
                    &task_log_dir.join("test_stdout.log"),
                    &task_log_dir.join("test_stderr.log"),
                )?)
            } else {
                None
            };

            let merge_note = git::handle_dependent_merge_dummy(
                &tc.git,
                &loaded.project_dir,
                &job_branch,
                &task_branch,
                dep_mode,
                task.depends_on.as_deref(),
            );

            println!(
                "Task '{}' finished: process={} worker={} security={}",
                task.name,
                if run_result.success() { "ok" } else { "failed" },
                task_audit.worker_status,
                if task_audit.secure { "SECURE" } else { "UNSECURE" }
            );

            task_records.push(TaskRecord {
                name: task.name.clone(),
                branch: task_branch,
                worktree: wt_dir,
                write_bounds: task.write_bounds.clone(),
                depends_on: task.depends_on.clone(),
                merge_note,
                run_result,
                audit: task_audit,
                test_result,
                diff_stat,
            });
        }
    }

    let handoff_dir = effective_handoff_dir(&cfg, &loaded.project_dir);
    let report = HandoffReport {
        job_name: loaded.name.clone(),
        run_number,
        agent_name: agent.name,
        model_name: cfg.model_name,
        model_base_url: cfg.model_base_url,
        model_status,
        project_dir: loaded.project_dir,
        root_sandbox_dir: cfg.root_sandbox_dir,
        base_branch,
        job_branch,
        dependency_mode: dep_mode,
        run_log_dir: run_log_dir.clone(),
        setup_stage,
        tasks: task_records,
    };

    let (handoff_path, handoff_copy) = handoff::write_handoff(&handoff_dir, &run_log_dir, &report)?;

    println!("\n=== JOB FINISHED ===");
    println!("Handoff:      {}", git::strip_win_prefix(&handoff_path).display());
    println!("Handoff copy: {}", git::strip_win_prefix(&handoff_copy).display());
    Ok(())
}
