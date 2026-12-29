mod agents;
mod audit;
mod config;
mod deps;
mod git;
mod handoff;
mod history;
mod job;
mod runner;
mod sandbox;
mod setup;
mod shell;

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

// --- cli ---

#[derive(Parser)]
#[command(name = "automationjob", version, about = "Native Windows job orchestrator for Pi agents")]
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
    Health,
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
    },
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    Run {
        #[arg(value_name = "JOB")]
        job_pos: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        job: Option<String>,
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
        #[arg(long, short = 'y', alias = "yes")]
        non_interactive: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    Show,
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

fn handle_config_cli(config_override: Option<&std::path::Path>, action: Option<ConfigAction>) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let mut cfg = config::load_config(&cfg_path)?;

    match action {
        None | Some(ConfigAction::Show) => {
            config::print_config(&cfg, &cfg_path);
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
        println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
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
    let list = agents::list_agents_multi(std::path::Path::new(&cfg.agents_dir), &cfg.extra_agents_dirs);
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
        println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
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

fn handle_history_cli(config_override: Option<&std::path::Path>, index: Option<usize>) -> Result<(), String> {
    let cfg_path = config::resolve_config_path(config_override)?;
    let cfg = config::load_config(&cfg_path)?;
    let runs = history::collect_runs(std::path::Path::new(&cfg.logs_dir));

    if let Some(idx) = index {
        if idx == 0 || idx > runs.len() {
            return Err(format!("History index {idx} out of range (1..={}).", runs.len()));
        }
        history::print_run_detail(&runs[idx - 1]);
    } else {
        history::print_runs(&runs);
    }
    Ok(())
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

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_err_mode = matches!(
        &cli.command,
        Some(Commands::Run { json: true, .. })
            | Some(Commands::Resume { json: true, .. })
            | Some(Commands::Jobs { json: true })
            | Some(Commands::Agents { json: true })
    );

    match cli.command {
        Some(Commands::Run {
            job_pos,
            agent,
            job,
            branch,
            handoff,
            max_retries,
            stop_on,
            no_continue_session,
            no_model_start,
            shutdown,
            no_shutdown,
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
            let effective_job = job.or(job_pos);
            let shutdown_override = if shutdown {
                Some(true)
            } else if no_shutdown {
                Some(false)
            } else {
                None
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
                non_interactive,
                json_output: json,
            };
            emit_run_result(runner::run_job(&opts), json)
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
                non_interactive,
                json_output: json,
            };
            emit_run_result(runner::resume_job(&opts), json)
        }
        other => {
            let result = match other {
                Some(Commands::CheckDeps { install }) => deps::run_check(install),
                Some(Commands::Setup { skip_install }) => {
                    setup::run_setup(cli.config.as_deref(), skip_install)
                }
                Some(Commands::Health) => config::resolve_config_path(cli.config.as_deref())
                    .and_then(|p| config::load_config(&p))
                    .and_then(|cfg| runner::check_model_health(&cfg)),
                Some(Commands::Jobs { json }) => handle_jobs_cli(cli.config.as_deref(), json),
                Some(Commands::Agents { json }) => handle_agents_cli(cli.config.as_deref(), json),
                Some(Commands::History { index }) => {
                    handle_history_cli(cli.config.as_deref(), index)
                }
                Some(Commands::Config { action }) => {
                    handle_config_cli(cli.config.as_deref(), action)
                }
                Some(Commands::Run { .. }) | Some(Commands::Resume { .. }) => unreachable!(),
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
