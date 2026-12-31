mod agents;
mod audit;
mod ci;
mod config;
mod context;
mod controller;
mod delegate;
mod deps;
mod eval;
mod folder;
mod gate;
mod git;
mod handoff;
mod history;
mod improve;
mod job;
mod mcp;
mod orchestrate;
mod policy;
mod redact;
mod replay;
mod runner;
mod sandbox;
mod setup;
mod shell;
mod task_card;
mod telemetry;
mod trust;
mod versions;

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

// --- cli ---

#[derive(Parser)]
#[command(
    name = "autobots",
    version,
    about = "Native Windows job orchestrator for Pi agents"
)]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    CheckDeps {
        #[arg(long)]
        install: bool,
    },
    Setup {
        #[arg(long)]
        skip_install: bool,
    },
    Health {
        #[arg(long)]
        json: bool,
    },
    Jobs {
        #[arg(long)]
        json: bool,
    },
    Agents {
        #[arg(long)]
        json: bool,
    },
    History {
        #[arg(value_name = "INDEX")]
        index: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "stats")]
    Eval {
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        prompt_version: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, default_value = "all")]
        group_by: String,
        #[arg(long)]
        include_reused: bool,
        #[arg(long)]
        json: bool,
    },
    Compare {
        #[arg(value_name = "A")]
        a: Option<String>,
        #[arg(value_name = "B")]
        b: Option<String>,
        #[arg(long)]
        agent_a: Option<String>,
        #[arg(long)]
        agent_b: Option<String>,
        #[arg(long)]
        model_a: Option<String>,
        #[arg(long)]
        model_b: Option<String>,
        #[arg(long)]
        prompt_a: Option<String>,
        #[arg(long)]
        prompt_b: Option<String>,
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        include_reused: bool,
        #[arg(long)]
        json: bool,
    },
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    Init {
        #[arg(value_name = "NAME")]
        name: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long = "task")]
        tasks: Vec<String>,
        #[arg(long)]
        spec: Option<String>,
        #[arg(long)]
        out_dir: Option<PathBuf>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        handoff: Option<String>,
        #[arg(long)]
        setup_cmd: Option<String>,
        #[arg(long)]
        test_cmd: Option<String>,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        max_retries: Option<u32>,
        #[arg(long)]
        stop_on: Option<String>,
        #[arg(long)]
        dependency_mode: Option<String>,
        #[arg(long)]
        no_continue_session: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        repo: bool,
        #[arg(long)]
        json: bool,
    },
    Check {
        #[arg(value_name = "DIR")]
        dir: Option<PathBuf>,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        json: bool,
    },
    Ci {
        #[arg(long)]
        pr: Option<String>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        issue: Option<String>,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Drive {
        #[arg(value_name = "ISSUE", required_unless_present = "ci")]
        issue: Option<String>,
        #[arg(long)]
        ci: Option<String>,
        #[arg(long)]
        local: Option<PathBuf>,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        base_branch: Option<String>,
        #[arg(long)]
        confirm_config: bool,
        #[arg(long)]
        json: bool,
    },
    Approve {
        #[arg(value_name = "ISSUE")]
        issue: String,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Answer {
        #[arg(value_name = "ISSUE")]
        issue: String,
        #[arg(value_name = "QUESTION_ID")]
        question_id: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Show {
        #[arg(value_name = "ISSUE")]
        issue: String,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Close {
        #[arg(value_name = "ISSUE")]
        issue: String,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Validate {
        #[arg(value_name = "JOB")]
        job_pos: Option<String>,
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        spec: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        handoff: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Status {
        #[arg(value_name = "TARGET")]
        target: Option<String>,
        #[arg(long)]
        run: Option<u32>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        compact: bool,
        #[arg(long)]
        json: bool,
    },
    Cancel {
        #[arg(value_name = "TARGET")]
        target: String,
        #[arg(long)]
        run: Option<u32>,
        #[arg(long)]
        json: bool,
    },
    Logs {
        #[arg(value_name = "TARGET")]
        target: String,
        #[arg(long)]
        run: Option<u32>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long, default_value = "")]
        stream: String,
        #[arg(long, default_value_t = 200)]
        tail: usize,
        #[arg(long)]
        json: bool,
    },
    Diff {
        #[arg(value_name = "TARGET")]
        target: String,
        #[arg(long)]
        run: Option<u32>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        stat: bool,
        #[arg(long, default_value_t = 400)]
        max_lines: usize,
        #[arg(long)]
        json: bool,
    },
    Mcp {
        #[arg(long)]
        lean: bool,
    },
    Feedback {
        #[arg(value_name = "JOB_ID")]
        job_id: String,
        #[arg(value_name = "VERDICT")]
        verdict: String,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Run {
        #[arg(value_name = "JOB")]
        job_pos: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        spec: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        handoff: Option<String>,
        #[arg(long)]
        max_retries: Option<u32>,
        #[arg(long)]
        stop_on: Option<String>,
        #[arg(long)]
        no_continue_session: bool,
        #[arg(long)]
        no_model_start: bool,
        #[arg(long)]
        shutdown: bool,
        #[arg(long)]
        no_shutdown: bool,
        #[arg(long)]
        detach: bool,
        #[arg(long)]
        on_complete: Option<String>,
        #[arg(long)]
        sentinel: Option<String>,
        #[arg(long)]
        webhook: Option<String>,
        #[arg(long)]
        notify: bool,
        #[arg(long)]
        no_notify: bool,
        #[arg(long, hide = true)]
        worker_run_dir: Option<PathBuf>,
        #[arg(long, hide = true)]
        worker_run_number: Option<u32>,
        #[arg(long, short = 'y', alias = "yes")]
        non_interactive: bool,
        #[arg(long)]
        json: bool,
    },
    Resume {
        #[arg(value_name = "TARGET")]
        target: Option<String>,
        #[arg(long)]
        run: Option<u32>,
        #[arg(long)]
        log_dir: Option<PathBuf>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        max_retries: Option<u32>,
        #[arg(long)]
        stop_on: Option<String>,
        #[arg(long)]
        no_continue_session: bool,
        #[arg(long)]
        no_model_start: bool,
        #[arg(long)]
        shutdown: bool,
        #[arg(long)]
        no_shutdown: bool,
        #[arg(long)]
        detach: bool,
        #[arg(long)]
        on_complete: Option<String>,
        #[arg(long)]
        sentinel: Option<String>,
        #[arg(long)]
        webhook: Option<String>,
        #[arg(long)]
        notify: bool,
        #[arg(long)]
        no_notify: bool,
        #[arg(long, hide = true)]
        worker_run_dir: Option<PathBuf>,
        #[arg(long, hide = true)]
        worker_run_number: Option<u32>,
        #[arg(long, short = 'y', alias = "yes")]
        non_interactive: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    Show {
        #[arg(long)]
        json: bool,
    },
    Set {
        key: String,
        value: String,
    },
    AddAgentDir {
        path: String,
    },
    RemoveAgentDir {
        path: String,
    },
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
}

#[derive(Subcommand)]
enum ProfileAction {
    List,
    Show {
        name: String,
    },
    Set {
        name: String,
        #[arg(long)]
        tools: Option<String>,
        #[arg(long)]
        exclude_tools: Option<String>,
        #[arg(long)]
        extensions: Option<String>,
        #[arg(long)]
        skills: Option<String>,
    },
    Remove {
        name: String,
    },
}

fn handle_config_cli(
    config_override: Option<&std::path::Path>,
    action: Option<ConfigAction>,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let mut cfg = config::load_config(&cfg_path)?;

    match action {
        None => {
            config::print_config(&cfg, &cfg_path);
            Ok(())
        }
        Some(ConfigAction::Show { json }) => {
            if json {
                let mut val = serde_json::to_value(&cfg).map_err(|e| e.to_string())?;
                if let Some(obj) = val.as_object_mut() {
                    if let Some(k) = obj.get("model_api_key").and_then(|v| v.as_str()) {
                        obj.insert(
                            "model_api_key".to_string(),
                            serde_json::Value::String(redact::mask_secret(k)),
                        );
                    }
                    obj.insert(
                        "config_path".to_string(),
                        serde_json::Value::String(cfg_path.to_string_lossy().to_string()),
                    );
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?
                );
            } else {
                config::print_config(&cfg, &cfg_path);
            }
            Ok(())
        }
        Some(ConfigAction::Set { key, value }) => {
            let needs_pi_sync = config::update_config_value(&mut cfg, &key, &value)?;
            config::save_config(&cfg_path, &cfg)?;
            if needs_pi_sync {
                config::sync_pi_models_json(&cfg)?;
            }
            println!("Updated {key}.");
            Ok(())
        }
        Some(ConfigAction::AddAgentDir { path }) => {
            let added = config::add_extra_agents_dir(&mut cfg, &path)?;
            config::save_config(&cfg_path, &cfg)?;
            println!("Added extra agents directory: {added}");
            Ok(())
        }
        Some(ConfigAction::RemoveAgentDir { path }) => {
            if config::remove_extra_agents_dir(&mut cfg, &path)? {
                config::save_config(&cfg_path, &cfg)?;
                println!("Removed extra agents directory: {path}");
            } else {
                println!("Directory not found in extra_agents_dirs: {path}");
            }
            Ok(())
        }
        Some(ConfigAction::Profile { action }) => match action {
            ProfileAction::List => {
                config::print_agent_profiles(&cfg);
                Ok(())
            }
            ProfileAction::Show { name } => config::print_agent_profile(&cfg, &name),
            ProfileAction::Set {
                name,
                tools,
                exclude_tools,
                extensions,
                skills,
            } => {
                let updated = config::upsert_agent_profile(
                    &mut cfg,
                    &name,
                    tools.as_deref(),
                    exclude_tools.as_deref(),
                    extensions.as_deref(),
                    skills.as_deref(),
                )?;
                config::save_config(&cfg_path, &cfg)?;
                println!("Updated agent profile '{updated}'.");
                Ok(())
            }
            ProfileAction::Remove { name } => {
                if config::remove_agent_profile(&mut cfg, &name)? {
                    config::save_config(&cfg_path, &cfg)?;
                    println!("Removed agent profile '{name}'.");
                } else {
                    println!("Agent profile not found: {name}");
                }
                Ok(())
            }
        },
    }
}

fn handle_jobs_cli(config_override: Option<&std::path::Path>, json: bool) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let jobs = job::list_jobs(std::path::Path::new(&cfg.jobs_dir));
    if json {
        let out = serde_json::json!({
            "jobs_dir": cfg.jobs_dir,
            "jobs": jobs,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    println!("Jobs directory: {}", cfg.jobs_dir);
    if jobs.is_empty() {
        println!("  (no jobs found)");
    } else {
        for name in jobs {
            println!("  - {name}");
        }
    }
    Ok(())
}

fn handle_agents_cli(config_override: Option<&std::path::Path>, json: bool) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let list = agents::list_agents_multi(
        std::path::Path::new(&cfg.agents_dir),
        &cfg.extra_agents_dirs,
    );
    if json {
        let items: Vec<serde_json::Value> = list
            .iter()
            .map(|a| {
                serde_json::json!({
                    "name": a.name,
                    "dir": git::strip_win_prefix(&a.dir).to_string_lossy(),
                    "has_agents_md": a.has_agents_md,
                    "skills": a.skill_paths.iter().map(|p| git::strip_win_prefix(p).to_string_lossy().to_string()).collect::<Vec<_>>(),
                    "summary": a.summary,
                })
            })
            .collect();
        let out = serde_json::json!({
            "agents_dir": cfg.agents_dir,
            "extra_agents_dirs": cfg.extra_agents_dirs,
            "agents": items,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    println!("Base agents directory: {}", cfg.agents_dir);
    for extra in &cfg.extra_agents_dirs {
        println!("Extra agents directory: {extra}");
    }
    if list.is_empty() {
        println!("  (no agents found)");
    } else {
        for (idx, a) in list.iter().enumerate() {
            println!("  {}", agents::format_agent_line(idx, a));
        }
    }
    Ok(())
}

fn handle_history_cli(
    config_override: Option<&std::path::Path>,
    index: Option<usize>,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let runs = history::collect_runs(std::path::Path::new(&cfg.logs_dir));

    if let Some(idx) = index {
        if idx == 0 || idx > runs.len() {
            return Err(format!(
                "History index {idx} out of range (1..={}).",
                runs.len()
            ));
        }
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&runs[idx - 1]).map_err(|e| e.to_string())?
            );
        } else {
            history::print_run_detail(&runs[idx - 1]);
        }
    } else if json {
        let out = serde_json::json!({ "runs": runs });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        history::print_runs(&runs);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_eval_cli(
    config_override: Option<&std::path::Path>,
    job: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    prompt_version: Option<String>,
    since: Option<String>,
    limit: Option<usize>,
    group_by_raw: &str,
    include_reused: bool,
    json: bool,
) -> Result<(), String> {
    let group_by = eval::GroupBy::parse(group_by_raw)?;
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let runs = history::collect_runs(std::path::Path::new(&cfg.logs_dir));
    let filter = eval::EvalFilter {
        job,
        agent,
        model,
        prompt_version,
        since,
        limit,
        include_reused,
        group_by,
    };
    let base_dir = if !cfg.base_dir.trim().is_empty() {
        std::path::PathBuf::from(&cfg.base_dir)
    } else {
        std::path::PathBuf::from(&cfg.logs_dir)
    };
    let frontier_events = telemetry::load_frontier_metrics(&base_dir);
    let report = eval::compute_eval_report_with_frontier(
        &runs,
        &filter,
        &frontier_events,
        &cfg.model_prices,
    );
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        eval::print_eval_report(&report);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_compare_cli(
    config_override: Option<&std::path::Path>,
    a: Option<String>,
    b: Option<String>,
    agent_a: Option<String>,
    agent_b: Option<String>,
    model_a: Option<String>,
    model_b: Option<String>,
    prompt_a: Option<String>,
    prompt_b: Option<String>,
    job: Option<String>,
    since: Option<String>,
    limit: Option<usize>,
    include_reused: bool,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let runs = history::collect_runs(std::path::Path::new(&cfg.logs_dir));

    let has_cohort_flags = agent_a.is_some()
        || agent_b.is_some()
        || model_a.is_some()
        || model_b.is_some()
        || prompt_a.is_some()
        || prompt_b.is_some();

    let report = if has_cohort_flags {
        let label_a = cohort_label(
            "A",
            agent_a.as_deref(),
            model_a.as_deref(),
            prompt_a.as_deref(),
        );
        let label_b = cohort_label(
            "B",
            agent_b.as_deref(),
            model_b.as_deref(),
            prompt_b.as_deref(),
        );
        let fa = eval::EvalFilter {
            job: job.clone(),
            agent: agent_a,
            model: model_a,
            prompt_version: prompt_a,
            since: since.clone(),
            limit,
            include_reused,
            group_by: eval::GroupBy::All,
        };
        let fb = eval::EvalFilter {
            job,
            agent: agent_b,
            model: model_b,
            prompt_version: prompt_b,
            since,
            limit,
            include_reused,
            group_by: eval::GroupBy::All,
        };
        eval::compare_cohorts(&runs, &label_a, &fa, &label_b, &fb)
    } else {
        let sa = a
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "Provide two targets (<A> <B>) or cohort flags (--agent-a/--agent-b, --model-a/--model-b, --prompt-a/--prompt-b).".to_string())?;
        let sb = b
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "Provide both <A> and <B> to compare.".to_string())?;
        match (
            eval::resolve_run_selector(&runs, sa),
            eval::resolve_run_selector(&runs, sb),
        ) {
            (Some(ra), Some(rb)) => eval::compare_runs(&ra, &rb, include_reused),
            _ => {
                let fa = eval::EvalFilter {
                    job: job.clone(),
                    agent: Some(sa.to_string()),
                    since: since.clone(),
                    limit,
                    include_reused,
                    group_by: eval::GroupBy::Agent,
                    ..eval::EvalFilter::default()
                };
                let fb = eval::EvalFilter {
                    job,
                    agent: Some(sb.to_string()),
                    since,
                    limit,
                    include_reused,
                    group_by: eval::GroupBy::Agent,
                    ..eval::EvalFilter::default()
                };
                let rep = eval::compare_cohorts(
                    &runs,
                    &format!("agent={sa}"),
                    &fa,
                    &format!("agent={sb}"),
                    &fb,
                );
                if rep.stats_a.tasks_total == 0 && rep.stats_b.tasks_total == 0 {
                    return Err(format!(
                        "Could not resolve '{sa}' and '{sb}' as run selectors (job_id, job:run, #index, or summary.json path) or agent names."
                    ));
                }
                rep
            }
        }
    };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        eval::print_compare_report(&report);
    }
    Ok(())
}

fn cohort_label(
    fallback: &str,
    agent: Option<&str>,
    model: Option<&str>,
    prompt: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(a) = agent.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("agent={a}"));
    }
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("model={m}"));
    }
    if let Some(p) = prompt.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("prompt={p}"));
    }
    if parts.is_empty() {
        format!("cohort-{fallback}")
    } else {
        parts.join(",")
    }
}

fn emit_run_result(result: Result<history::RunSummary, String>, json: bool) -> ExitCode {
    match result {
        Ok(summary) => {
            if json {
                match serde_json::to_string_pretty(&summary) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        let err_obj = serde_json::json!({
                            "overall_status": "ERROR",
                            "exit_code": history::EXIT_ERROR,
                            "error": format!("Failed to serialize summary JSON: {e}"),
                        });
                        println!("{err_obj}");
                        return ExitCode::from(history::EXIT_ERROR);
                    }
                }
            }
            ExitCode::from(summary.exit_code)
        }
        Err(err) => emit_json_or_stderr(&err, json),
    }
}

fn emit_json_or_stderr(err: &str, json: bool) -> ExitCode {
    if json {
        let err_obj = serde_json::json!({
            "overall_status": "ERROR",
            "exit_code": history::EXIT_ERROR,
            "error": err,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&err_obj).unwrap_or_else(|_| err_obj.to_string())
        );
    } else {
        eprintln!("ERROR: {err}");
    }
    ExitCode::from(history::EXIT_ERROR)
}

fn emit_state_result(result: Result<orchestrate::JobState, String>, json: bool) -> ExitCode {
    match result {
        Ok(state) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".to_string())
                );
            } else {
                println!("Submitted detached job: {}", state.job_id);
                println!("State:       {}", state.state);
                if let Some(pid) = state.pid {
                    println!("PID:         {pid}");
                }
                println!("Status file: {}", state.status_path);
                println!("Logs:        {}", state.log_dir);
                println!("Check with:  autobots status {}", state.job_id);
            }
            ExitCode::SUCCESS
        }
        Err(err) => emit_json_or_stderr(&err, json),
    }
}

fn handle_init_cli(
    config_override: Option<&std::path::Path>,
    name: Option<String>,
    project: Option<String>,
    tasks: Vec<String>,
    spec_arg: Option<String>,
    out_dir: Option<PathBuf>,
    agent: Option<String>,
    branch: Option<String>,
    handoff: Option<String>,
    setup_cmd: Option<String>,
    test_cmd: Option<String>,
    timeout: Option<u64>,
    max_retries: Option<u32>,
    stop_on: Option<String>,
    dependency_mode: Option<String>,
    no_continue_session: bool,
    force: bool,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;

    let mut spec = if let Some(ref sa) = spec_arg {
        orchestrate::read_spec_input(sa)?
    } else {
        let project_dir = project
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "Provide --project <dir> or --spec <file|->.".to_string())?;
        let parsed_tasks = if tasks.is_empty() {
            vec![orchestrate::parse_task_arg("impl")?]
        } else {
            let mut out = Vec::new();
            for t in &tasks {
                out.push(orchestrate::parse_task_arg(t)?);
            }
            out
        };
        orchestrate::InlineJobSpec {
            name: name.clone(),
            project_dir,
            agent: None,
            base_branch: None,
            handoff_dir: None,
            setup_cmd: None,
            test_cmd: None,
            task_timeout_secs: None,
            max_retries: None,
            stop_on: None,
            continue_session: None,
            dependency_mode: None,
            tasks: parsed_tasks,
        }
    };

    if agent.is_some() {
        spec.agent = agent;
    }
    if branch.is_some() {
        spec.base_branch = branch;
    }
    if handoff.is_some() {
        spec.handoff_dir = handoff;
    }
    if setup_cmd.is_some() {
        spec.setup_cmd = setup_cmd;
    }
    if test_cmd.is_some() {
        spec.test_cmd = test_cmd;
    }
    if timeout.is_some() {
        spec.task_timeout_secs = timeout;
    }
    if max_retries.is_some() {
        spec.max_retries = max_retries;
    }
    if let Some(ref so) = stop_on {
        spec.stop_on = Some(config::parse_stop_conditions(so)?);
    }
    if let Some(ref dm) = dependency_mode {
        spec.dependency_mode = match dm.trim().to_ascii_lowercase().as_str() {
            "separate" => Some(config::DependencyMode::Separate),
            "dependent_auto_merge" => Some(config::DependencyMode::DependentAutoMerge),
            other => {
                return Err(format!(
                    "Invalid --dependency-mode '{other}'. Use 'separate' or 'dependent_auto_merge'."
                ))
            }
        };
    }
    if no_continue_session {
        spec.continue_session = Some(false);
    }

    let init = orchestrate::materialize_spec(
        &cfg,
        &spec,
        name.as_deref(),
        out_dir.as_deref(),
        force,
        false,
    )?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&init).map_err(|e| e.to_string())?
        );
    } else {
        println!("Initialized job: {}", init.job_name);
        println!("Directory:       {}", init.job_dir);
        println!("Manifest:        {}", init.manifest_path);
        println!("Tasks:           {}", init.tasks.join(", "));
    }
    Ok(())
}

fn handle_init_repo_cli(target_dir: &std::path::Path, json: bool) -> Result<(), String> {
    let report = folder::init_folder(target_dir)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!("Initialized .autobots/ in {}", report.repo_root);
        for p in &report.created {
            println!("  created: {p}");
        }
        for p in &report.skipped {
            println!("  skipped: {p} (already exists)");
        }
        if report.gitignore_updated {
            println!("  updated: .gitignore (+{})", folder::GITIGNORE_ENTRY);
        }
    }
    Ok(())
}

fn resolve_repo_dir(repo: Option<&std::path::Path>) -> Result<PathBuf, String> {
    match repo {
        Some(p) => Ok(p.to_path_buf()),
        None => std::env::current_dir().map_err(|e| format!("Failed to get current dir: {e}")),
    }
}

fn handle_ci_cli(
    config_override: Option<&std::path::Path>,
    pr: Option<String>,
    run: Option<String>,
    issue: Option<String>,
    repo: Option<&std::path::Path>,
    json: bool,
) -> ExitCode {
    let repo_dir = match resolve_repo_dir(repo) {
        Ok(d) => d,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    let extra_secrets = config::resolve_config_path(config_override)
        .and_then(|p| config::load_config(&p))
        .map(|c| redact::extra_secrets_from_api_key(&c.model_api_key))
        .unwrap_or_default();
    let git_exe = deps::ensure_dependencies_ex(false, true)
        .map(|t| t.git)
        .unwrap_or_else(|_| PathBuf::from("git"));
    let gh = ci::CliGhRunner::default();
    let ctx = ci::resolve_ci_context(
        &git_exe,
        &gh,
        &ci::CiQuery {
            repo_dir,
            pr,
            run,
            issue,
            extra_secrets,
        },
    );
    if json {
        match serde_json::to_string_pretty(&ctx) {
            Ok(s) => println!("{s}"),
            Err(e) => return emit_json_or_stderr(&e.to_string(), true),
        }
    } else {
        println!("{}", ci::format_ci_context_text(&ctx));
    }
    if ctx.status == ci::CiStatus::Ok || ctx.status == ci::CiStatus::NoFailure {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn handle_drive_cli(
    config_override: Option<&std::path::Path>,
    issue: Option<&str>,
    ci_ref: Option<&str>,
    local: Option<PathBuf>,
    repo: Option<&std::path::Path>,
    base_branch: Option<String>,
    confirm_config: bool,
    json: bool,
) -> ExitCode {
    let repo_dir = match resolve_repo_dir(repo) {
        Ok(d) => d,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    let global_cfg =
        match config::resolve_config_path(config_override).and_then(|p| config::load_config(&p)) {
            Ok(c) => c,
            Err(e) => return emit_json_or_stderr(&e, json),
        };
    let tc = match deps::ensure_dependencies_ex(false, true) {
        Ok(t) => t,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    let extra_secrets = redact::extra_secrets_from_api_key(&global_cfg.model_api_key);
    let (resolved_issue_id, ci_context) = if let Some(target) = ci_ref {
        let gh_runner = ci::CliGhRunner::default();
        let (pr, run) = if target.contains("/actions/runs/")
            || (target.chars().all(|c| c.is_ascii_digit()) && target.len() >= 8)
        {
            (None, Some(target.to_string()))
        } else {
            (Some(target.to_string()), None)
        };
        let ctx = ci::resolve_ci_context(
            &tc.git,
            &gh_runner,
            &ci::CiQuery {
                repo_dir: repo_dir.clone(),
                pr,
                run,
                issue: issue.map(str::to_string),
                extra_secrets: extra_secrets.clone(),
            },
        );
        if ctx.status != ci::CiStatus::Ok {
            let msg = format!(
                "CI resolution returned {:?}: {}",
                ctx.status,
                ctx.message.as_deref().unwrap_or("cannot proceed")
            );
            return emit_json_or_stderr(&msg, json);
        }
        let id = if let Some(pr_num) = ctx.pr {
            format!("ci-pr-{pr_num}")
        } else if let Some(first) = ctx.failures.first() {
            format!("ci-run-{}", first.run_id)
        } else {
            "ci-fix".to_string()
        };
        (id, Some(ctx))
    } else {
        let id = match issue {
            Some(i) => i.to_string(),
            None => return emit_json_or_stderr("Provide <ISSUE> or --ci <pr|run>.", json),
        };
        (id, None)
    };
    let opts = controller::DriveOptions {
        repo: repo_dir.clone(),
        issue_id: resolved_issue_id.clone(),
        local_issue_file: local.clone(),
        base_branch,
        ci_context,
        confirm_config,
        interactive: !json,
        codegraph_bin: None,
        extra_secrets,
    };
    let mut caller = controller::PiModelCaller {
        invocation: deps::resolve_pi_invocation(&tc),
        pi_exe: tc.pi.clone(),
        cwd: repo_dir.clone(),
        logs_dir: folder::issue_logs_dir(&repo_dir, &resolved_issue_id),
        explicit_keys: std::collections::BTreeMap::new(),
        extra_secrets: opts.extra_secrets.clone(),
    };
    let gh_cli = controller::CliGitHubClient {
        git_exe: tc.git.clone(),
        gh_exe: PathBuf::from("gh"),
    };
    let gh_local = controller::LocalOnlyGitHubClient;
    let gh: &dyn controller::GitHubClient = if local.is_some() { &gh_local } else { &gh_cli };
    match controller::drive_issue_with_deps(&opts, &global_cfg, &tc.git, gh, &mut caller) {
        Ok(rep) => {
            if json {
                match serde_json::to_string_pretty(&rep) {
                    Ok(s) => println!("{s}"),
                    Err(e) => return emit_json_or_stderr(&e.to_string(), true),
                }
            } else {
                println!("Issue #{} -> {:?}", rep.issue_id, rep.status);
                if let Some(ref b) = rep.branch {
                    println!("  branch: {b}");
                }
                if let Some(ref tc_sha) = rep.test_commit {
                    println!("  test_commit: {tc_sha}");
                }
                if let Some(ref qid) = rep.question_id {
                    println!(
                        "  question ({qid}): {}",
                        rep.question.as_deref().unwrap_or("")
                    );
                }
                if let Some(ref diff) = rep.test_diff {
                    if !diff.trim().is_empty() {
                        println!("\n{diff}");
                    }
                }
                println!(
                    "  spent_usd: ${:.4} (unconfirmed: ${:.4})",
                    rep.spent_usd, rep.unconfirmed_usd
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => emit_json_or_stderr(&e, json),
    }
}

fn handle_approve_cli(issue: &str, repo: Option<&std::path::Path>, json: bool) -> ExitCode {
    let repo_dir = match resolve_repo_dir(repo) {
        Ok(d) => d,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    match controller::approve_issue(&repo_dir, issue, std::path::Path::new("git"), &[]) {
        Ok(rec) => {
            if json {
                match serde_json::to_string_pretty(&rec) {
                    Ok(s) => println!("{s}"),
                    Err(e) => return emit_json_or_stderr(&e.to_string(), true),
                }
            } else {
                println!("Approved issue #{issue} (test_commit={}).", rec.test_commit);
            }
            ExitCode::SUCCESS
        }
        Err(e) => emit_json_or_stderr(&e, json),
    }
}

fn handle_answer_cli(
    issue: &str,
    question_id: &str,
    file: &std::path::Path,
    repo: Option<&std::path::Path>,
    json: bool,
) -> ExitCode {
    let repo_dir = match resolve_repo_dir(repo) {
        Ok(d) => d,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    match controller::answer_issue(&repo_dir, issue, question_id, file, &[]) {
        Ok(state) => {
            if json {
                match serde_json::to_string_pretty(&state) {
                    Ok(s) => println!("{s}"),
                    Err(e) => return emit_json_or_stderr(&e.to_string(), true),
                }
            } else {
                println!(
                    "Recorded answer for #{issue} ({question_id}) -> {:?}.",
                    state.status
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => emit_json_or_stderr(&e, json),
    }
}

fn handle_show_cli(issue: &str, repo: Option<&std::path::Path>, json: bool) -> ExitCode {
    let repo_dir = match resolve_repo_dir(repo) {
        Ok(d) => d,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    match controller::show_issue(&repo_dir, issue, std::path::Path::new("git")) {
        Ok(rep) => {
            if json {
                match serde_json::to_string_pretty(&rep) {
                    Ok(s) => println!("{s}"),
                    Err(e) => return emit_json_or_stderr(&e.to_string(), true),
                }
            } else {
                println!("Issue #{}: {:?}", rep.issue_id, rep.state.status);
                if let Some(ref qid) = rep.state.question_id {
                    println!(
                        "  open_question ({qid}): {}",
                        rep.state.question.as_deref().unwrap_or("")
                    );
                }
                if let Some(ref r) = rep.state.reason {
                    println!("  reason: {r}");
                }
                if let Some(ref err) = rep.approval_error {
                    println!("  approval: INVALID ({err})");
                } else if rep.approval_valid == Some(true) {
                    println!("  approval: valid");
                }
                println!(
                    "  spent_usd: ${:.4} (unconfirmed: ${:.4})",
                    rep.state.spent_usd, rep.state.unconfirmed_usd
                );
                println!("  events: {}", rep.events_count);
                for (task, status) in &rep.state.tasks {
                    println!("  task {task}: {status:?}");
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => emit_json_or_stderr(&e, json),
    }
}

fn handle_close_cli(issue: &str, repo: Option<&std::path::Path>, json: bool) -> ExitCode {
    let repo_dir = match resolve_repo_dir(repo) {
        Ok(d) => d,
        Err(e) => return emit_json_or_stderr(&e, json),
    };
    match controller::close_issue(&repo_dir, issue, &[]) {
        Ok(state) => {
            if json {
                match serde_json::to_string_pretty(&state) {
                    Ok(s) => println!("{s}"),
                    Err(e) => return emit_json_or_stderr(&e.to_string(), true),
                }
            } else {
                println!("Closed issue #{issue} -> {:?}.", state.status);
            }
            ExitCode::SUCCESS
        }
        Err(e) => emit_json_or_stderr(&e, json),
    }
}

fn handle_check_cli(dir: Option<&std::path::Path>, strict: bool, json: bool) -> ExitCode {
    let target = match dir {
        Some(p) => p.to_path_buf(),
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => return emit_json_or_stderr(&format!("Failed to get current dir: {e}"), json),
        },
    };
    let report = folder::check_folder(&target);
    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(e) => return emit_json_or_stderr(&e.to_string(), true),
        }
    } else {
        folder::print_check_report(&report);
    }
    let strict_fail = strict && !report.stale_knowledge.is_empty();
    if report.ok && !strict_fail {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn handle_validate_cli(
    config_override: Option<&std::path::Path>,
    job_input: Option<&str>,
    spec_arg: Option<&str>,
    agent: Option<&str>,
    branch: Option<&str>,
    handoff: Option<&str>,
    json: bool,
) -> ExitCode {
    let cfg =
        match config::resolve_config_path(config_override).and_then(|p| config::load_config(&p)) {
            Ok(c) => c,
            Err(e) => return emit_json_or_stderr(&e, json),
        };
    let spec = match spec_arg {
        Some(sa) => match orchestrate::read_spec_input(sa) {
            Ok(s) => Some(s),
            Err(e) => return emit_json_or_stderr(&e, json),
        },
        None => None,
    };
    let report = orchestrate::validate_job(&cfg, job_input, spec.as_ref(), agent, branch, handoff);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        orchestrate::print_validation_report(&report);
    }
    if report.valid {
        ExitCode::from(history::EXIT_PASS)
    } else {
        ExitCode::from(history::EXIT_FAIL)
    }
}

fn handle_status_cli(
    config_override: Option<&std::path::Path>,
    target: Option<&str>,
    run: Option<u32>,
    all: bool,
    compact: bool,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let logs_root = std::path::Path::new(&cfg.logs_dir);

    if all || target.map(|s| s.trim().is_empty()).unwrap_or(true) {
        let states = orchestrate::collect_job_states(logs_root);
        if json {
            let out = serde_json::json!({ "jobs": states });
            println!(
                "{}",
                serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
            );
        } else {
            orchestrate::print_status_list(&states);
        }
        return Ok(());
    }

    let state = orchestrate::resolve_job_state(logs_root, target.unwrap_or(""), run)?;
    if compact {
        let handoff = orchestrate::read_compact_handoff(&state)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&handoff).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_status_detail(&state);
    }
    Ok(())
}

fn handle_cancel_cli(
    config_override: Option<&std::path::Path>,
    target: &str,
    run: Option<u32>,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let state = orchestrate::cancel_job(std::path::Path::new(&cfg.logs_dir), target, run)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
        );
    } else {
        println!("Cancelled job: {}", state.job_id);
        println!("State:         {}", state.state);
        println!("Status file:   {}", state.status_path);
    }
    Ok(())
}

fn handle_logs_cli(
    config_override: Option<&std::path::Path>,
    target: &str,
    run: Option<u32>,
    task: Option<&str>,
    stream: &str,
    tail: usize,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let report = orchestrate::read_job_logs(
        std::path::Path::new(&cfg.logs_dir),
        target,
        run,
        task,
        stream,
        tail,
    )?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_logs_report(&report);
    }
    Ok(())
}

fn handle_diff_cli(
    config_override: Option<&std::path::Path>,
    target: &str,
    run: Option<u32>,
    task: Option<&str>,
    stat: bool,
    max_lines: usize,
    json: bool,
) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let report = orchestrate::read_job_diff(
        &cfg,
        std::path::Path::new(&cfg.logs_dir),
        target,
        run,
        task,
        stat,
        max_lines,
    )?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_diff_report(&report);
    }
    Ok(())
}

fn handle_feedback_cli(
    config_override: Option<&std::path::Path>,
    job_id: &str,
    verdict_raw: &str,
    reason: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let verdict = trust::FeedbackVerdict::parse(verdict_raw)?;
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let ledger = trust::ledger_path(&cfg);
    let task_type = trust::find_task_type_for_job(&ledger, job_id)?.ok_or_else(|| {
        format!(
            "Job '{job_id}' not found in trust ledger ({}).",
            ledger.display()
        )
    })?;
    let entry =
        trust::append_feedback_with_reason(&ledger, job_id, &task_type, verdict, reason, None)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Recorded feedback '{}' for {} (task_type={}) in {}",
            verdict.as_str(),
            job_id,
            task_type,
            ledger.display()
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_err_mode = matches!(
        &cli.command,
        Some(Commands::Run { json: true, .. })
            | Some(Commands::Resume { json: true, .. })
            | Some(Commands::Init { json: true, .. })
            | Some(Commands::Check { json: true, .. })
            | Some(Commands::Validate { json: true, .. })
            | Some(Commands::Status { json: true, .. })
            | Some(Commands::Cancel { json: true, .. })
            | Some(Commands::Logs { json: true, .. })
            | Some(Commands::Diff { json: true, .. })
            | Some(Commands::Health { json: true })
            | Some(Commands::History { json: true, .. })
            | Some(Commands::Config {
                action: Some(ConfigAction::Show { json: true })
            })
            | Some(Commands::Jobs { json: true })
            | Some(Commands::Agents { json: true })
            | Some(Commands::Eval { json: true, .. })
            | Some(Commands::Compare { json: true, .. })
            | Some(Commands::Feedback { json: true, .. })
            | Some(Commands::Ci { json: true, .. })
            | Some(Commands::Drive { json: true, .. })
            | Some(Commands::Approve { json: true, .. })
            | Some(Commands::Answer { json: true, .. })
            | Some(Commands::Show { json: true, .. })
            | Some(Commands::Close { json: true, .. })
    );

    match cli.command {
        Some(Commands::Init {
            name,
            project,
            tasks,
            spec,
            out_dir,
            agent,
            branch,
            handoff,
            setup_cmd,
            test_cmd,
            timeout,
            max_retries,
            stop_on,
            dependency_mode,
            no_continue_session,
            force,
            repo,
            json,
        }) => {
            let res = if repo {
                let target = if let Some(p) = project.as_deref() {
                    PathBuf::from(p)
                } else if let Some(d) = out_dir {
                    d
                } else {
                    match std::env::current_dir() {
                        Ok(d) => d,
                        Err(e) => {
                            return emit_json_or_stderr(
                                &format!("Failed to get current dir: {e}"),
                                json,
                            )
                        }
                    }
                };
                handle_init_repo_cli(&target, json)
            } else {
                handle_init_cli(
                    cli.config.as_deref(),
                    name,
                    project,
                    tasks,
                    spec,
                    out_dir,
                    agent,
                    branch,
                    handoff,
                    setup_cmd,
                    test_cmd,
                    timeout,
                    max_retries,
                    stop_on,
                    dependency_mode,
                    no_continue_session,
                    force,
                    json,
                )
            };
            match res {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => emit_json_or_stderr(&err, json),
            }
        }
        Some(Commands::Check { dir, strict, json }) => {
            handle_check_cli(dir.as_deref(), strict, json)
        }
        Some(Commands::Ci {
            pr,
            run,
            issue,
            repo,
            json,
        }) => handle_ci_cli(cli.config.as_deref(), pr, run, issue, repo.as_deref(), json),
        Some(Commands::Drive {
            issue,
            ci,
            local,
            repo,
            base_branch,
            confirm_config,
            json,
        }) => handle_drive_cli(
            cli.config.as_deref(),
            issue.as_deref(),
            ci.as_deref(),
            local,
            repo.as_deref(),
            base_branch,
            confirm_config,
            json,
        ),
        Some(Commands::Approve { issue, repo, json }) => {
            handle_approve_cli(&issue, repo.as_deref(), json)
        }
        Some(Commands::Answer {
            issue,
            question_id,
            file,
            repo,
            json,
        }) => handle_answer_cli(&issue, &question_id, &file, repo.as_deref(), json),
        Some(Commands::Show { issue, repo, json }) => {
            handle_show_cli(&issue, repo.as_deref(), json)
        }
        Some(Commands::Close { issue, repo, json }) => {
            handle_close_cli(&issue, repo.as_deref(), json)
        }
        Some(Commands::Validate {
            job_pos,
            job,
            spec,
            agent,
            branch,
            handoff,
            json,
        }) => {
            let effective_job = job.or(job_pos);
            handle_validate_cli(
                cli.config.as_deref(),
                effective_job.as_deref(),
                spec.as_deref(),
                agent.as_deref(),
                branch.as_deref(),
                handoff.as_deref(),
                json,
            )
        }
        Some(Commands::Status {
            target,
            run,
            all,
            compact,
            json,
        }) => match handle_status_cli(
            cli.config.as_deref(),
            target.as_deref(),
            run,
            all,
            compact,
            json,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => emit_json_or_stderr(&err, json),
        },
        Some(Commands::Cancel { target, run, json }) => {
            match handle_cancel_cli(cli.config.as_deref(), &target, run, json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => emit_json_or_stderr(&err, json),
            }
        }
        Some(Commands::Logs {
            target,
            run,
            task,
            stream,
            tail,
            json,
        }) => match handle_logs_cli(
            cli.config.as_deref(),
            &target,
            run,
            task.as_deref(),
            &stream,
            tail,
            json,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => emit_json_or_stderr(&err, json),
        },
        Some(Commands::Diff {
            target,
            run,
            task,
            stat,
            max_lines,
            json,
        }) => match handle_diff_cli(
            cli.config.as_deref(),
            &target,
            run,
            task.as_deref(),
            stat,
            max_lines,
            json,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => emit_json_or_stderr(&err, json),
        },
        Some(Commands::Mcp { lean }) => match mcp::run_mcp_server(cli.config.as_deref(), lean) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("MCP ERROR: {err}");
                ExitCode::FAILURE
            }
        },
        Some(Commands::Feedback {
            job_id,
            verdict,
            reason,
            json,
        }) => match handle_feedback_cli(
            cli.config.as_deref(),
            &job_id,
            &verdict,
            reason.as_deref(),
            json,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => emit_json_or_stderr(&err, json),
        },
        Some(Commands::Run {
            job_pos,
            agent,
            job,
            spec,
            branch,
            handoff,
            max_retries,
            stop_on,
            no_continue_session,
            no_model_start,
            shutdown,
            no_shutdown,
            detach,
            on_complete,
            sentinel,
            webhook,
            notify,
            no_notify,
            worker_run_dir,
            worker_run_number,
            non_interactive,
            json,
        }) => {
            let parsed_stop_on = match stop_on.as_deref() {
                Some(raw) => match config::parse_stop_conditions(raw) {
                    Ok(v) => Some(v),
                    Err(e) => return emit_json_or_stderr(&e, json),
                },
                None => None,
            };
            let materialized_job = if let Some(ref sa) = spec {
                let cfg = match config::resolve_config_path(cli.config.as_deref())
                    .and_then(|p| config::load_config(&p))
                {
                    Ok(c) => c,
                    Err(e) => return emit_json_or_stderr(&e, json),
                };
                let parsed_spec = match orchestrate::read_spec_input(sa) {
                    Ok(s) => s,
                    Err(e) => return emit_json_or_stderr(&e, json),
                };
                match orchestrate::materialize_spec(&cfg, &parsed_spec, None, None, false, true) {
                    Ok(init) => Some(init.job_dir),
                    Err(e) => return emit_json_or_stderr(&e, json),
                }
            } else {
                None
            };
            let effective_job = materialized_job.or(job).or(job_pos);
            let shutdown_override = if shutdown {
                Some(true)
            } else if no_shutdown {
                Some(false)
            } else {
                None
            };
            let notify_override = if notify {
                Some(true)
            } else if no_notify {
                Some(false)
            } else {
                None
            };
            let preallocated_run = match (worker_run_number, worker_run_dir.clone()) {
                (Some(n), Some(d)) => Some((n, d)),
                _ => None,
            };
            let opts = runner::RunOptions {
                config_override: cli.config.as_deref(),
                agent_override: agent.as_deref(),
                job_override: effective_job.as_deref(),
                branch_override: branch.as_deref(),
                handoff_override: handoff.as_deref(),
                max_retries_override: max_retries,
                stop_on_override: parsed_stop_on.as_deref(),
                no_continue_session,
                no_model_start,
                shutdown_override,
                non_interactive: non_interactive || detach,
                json_output: json,
                on_complete_override: on_complete.as_deref(),
                sentinel_override: sentinel.as_deref(),
                webhook_override: webhook.as_deref(),
                notify_override,
                preallocated_run,
            };
            if detach {
                return emit_state_result(runner::detach_run(&opts), json);
            }
            let res = runner::run_job(&opts);
            if let Err(ref err) = res {
                if let (Some(n), Some(d)) = (worker_run_number, worker_run_dir.as_deref()) {
                    runner::record_worker_error(
                        cli.config.as_deref(),
                        d,
                        n,
                        on_complete.as_deref(),
                        sentinel.as_deref(),
                        webhook.as_deref(),
                        notify_override,
                        err,
                    );
                }
            }
            emit_run_result(res, json)
        }
        Some(Commands::Resume {
            target,
            run,
            log_dir,
            agent,
            max_retries,
            stop_on,
            no_continue_session,
            no_model_start,
            shutdown,
            no_shutdown,
            detach,
            on_complete,
            sentinel,
            webhook,
            notify,
            no_notify,
            worker_run_dir,
            worker_run_number,
            non_interactive,
            json,
        }) => {
            let parsed_stop_on = match stop_on.as_deref() {
                Some(raw) => match config::parse_stop_conditions(raw) {
                    Ok(v) => Some(v),
                    Err(e) => return emit_json_or_stderr(&e, json),
                },
                None => None,
            };
            let shutdown_override = if shutdown {
                Some(true)
            } else if no_shutdown {
                Some(false)
            } else {
                None
            };
            let notify_override = if notify {
                Some(true)
            } else if no_notify {
                Some(false)
            } else {
                None
            };
            let preallocated_run = match (worker_run_number, worker_run_dir.clone()) {
                (Some(n), Some(d)) => Some((n, d)),
                _ => None,
            };
            let opts = runner::ResumeOptions {
                config_override: cli.config.as_deref(),
                target: target.as_deref(),
                run_number: run,
                log_dir_override: log_dir.as_deref(),
                agent_override: agent.as_deref(),
                max_retries_override: max_retries,
                stop_on_override: parsed_stop_on.as_deref(),
                no_continue_session,
                no_model_start,
                shutdown_override,
                non_interactive: non_interactive || detach,
                json_output: json,
                on_complete_override: on_complete.as_deref(),
                sentinel_override: sentinel.as_deref(),
                webhook_override: webhook.as_deref(),
                notify_override,
                preallocated_run,
            };
            if detach {
                return emit_state_result(runner::detach_resume(&opts), json);
            }
            let res = runner::resume_job(&opts);
            if let Err(ref err) = res {
                if let (Some(n), Some(d)) = (worker_run_number, worker_run_dir.as_deref()) {
                    runner::record_worker_error(
                        cli.config.as_deref(),
                        d,
                        n,
                        on_complete.as_deref(),
                        sentinel.as_deref(),
                        webhook.as_deref(),
                        notify_override,
                        err,
                    );
                }
            }
            emit_run_result(res, json)
        }
        other => {
            let result = match other {
                Some(Commands::CheckDeps { install }) => deps::run_check(install),
                Some(Commands::Setup { skip_install }) => {
                    setup::run_setup(cli.config.as_deref(), skip_install)
                }
                Some(Commands::Health { json }) => {
                    if json {
                        match config::resolve_config_path(cli.config.as_deref())
                            .and_then(|p| config::load_config(&p))
                        {
                            Ok(cfg) => {
                                let out = runner::check_model_health_json(&cfg);
                                let ok = out.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                                println!(
                                    "{}",
                                    serde_json::to_string_pretty(&out)
                                        .unwrap_or_else(|_| out.to_string())
                                );
                                if ok {
                                    Ok(())
                                } else {
                                    return ExitCode::FAILURE;
                                }
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        config::resolve_config_path(cli.config.as_deref())
                            .and_then(|p| config::load_config(&p))
                            .and_then(|cfg| runner::check_model_health(&cfg))
                    }
                }
                Some(Commands::Jobs { json }) => handle_jobs_cli(cli.config.as_deref(), json),
                Some(Commands::Agents { json }) => handle_agents_cli(cli.config.as_deref(), json),
                Some(Commands::History { index, json }) => {
                    handle_history_cli(cli.config.as_deref(), index, json)
                }
                Some(Commands::Eval {
                    job,
                    agent,
                    model,
                    prompt_version,
                    since,
                    limit,
                    group_by,
                    include_reused,
                    json,
                }) => handle_eval_cli(
                    cli.config.as_deref(),
                    job,
                    agent,
                    model,
                    prompt_version,
                    since,
                    limit,
                    &group_by,
                    include_reused,
                    json,
                ),
                Some(Commands::Compare {
                    a,
                    b,
                    agent_a,
                    agent_b,
                    model_a,
                    model_b,
                    prompt_a,
                    prompt_b,
                    job,
                    since,
                    limit,
                    include_reused,
                    json,
                }) => handle_compare_cli(
                    cli.config.as_deref(),
                    a,
                    b,
                    agent_a,
                    agent_b,
                    model_a,
                    model_b,
                    prompt_a,
                    prompt_b,
                    job,
                    since,
                    limit,
                    include_reused,
                    json,
                ),
                Some(Commands::Config { action }) => {
                    handle_config_cli(cli.config.as_deref(), action)
                }
                Some(Commands::Init { .. })
                | Some(Commands::Check { .. })
                | Some(Commands::Ci { .. })
                | Some(Commands::Drive { .. })
                | Some(Commands::Approve { .. })
                | Some(Commands::Answer { .. })
                | Some(Commands::Show { .. })
                | Some(Commands::Close { .. })
                | Some(Commands::Validate { .. })
                | Some(Commands::Status { .. })
                | Some(Commands::Cancel { .. })
                | Some(Commands::Logs { .. })
                | Some(Commands::Diff { .. })
                | Some(Commands::Mcp { .. })
                | Some(Commands::Feedback { .. })
                | Some(Commands::Run { .. })
                | Some(Commands::Resume { .. }) => unreachable!(),
                None => shell::run_shell(cli.config.as_deref()),
            };

            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    if json_err_mode {
                        let _ = emit_json_or_stderr(&err, true);
                    } else {
                        eprintln!("ERROR: {err}");
                    }
                    ExitCode::FAILURE
                }
            }
        }
    }
}
