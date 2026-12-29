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
        no_model_start: bool,
        #[arg(long)]
        shutdown: bool,
        #[arg(long)]
        no_shutdown: bool,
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
    }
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

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Some(Commands::CheckDeps { install }) => deps::run_check(install),
        Some(Commands::Setup { skip_install }) => setup::run_setup(cli.config.as_deref(), skip_install),
        Some(Commands::Health) => {
            let res = config::resolve_config_path(cli.config.as_deref())
                .and_then(|p| config::load_config(&p))
                .and_then(|cfg| runner::check_model_health(&cfg));
            res
        }
        Some(Commands::History { index }) => handle_history_cli(cli.config.as_deref(), index),
        Some(Commands::Config { action }) => handle_config_cli(cli.config.as_deref(), action),
        Some(Commands::Run {
            job_pos,
            agent,
            job,
            branch,
            handoff,
            no_model_start,
            shutdown,
            no_shutdown,
        }) => {
            let effective_job = job.or(job_pos);
            let shutdown_override = if shutdown {
                Some(true)
            } else if no_shutdown {
                Some(false)
            } else {
                None
            };
            runner::run_job(
                cli.config.as_deref(),
                agent.as_deref(),
                effective_job.as_deref(),
                branch.as_deref(),
                handoff.as_deref(),
                no_model_start,
                shutdown_override,
            )
        }
        None => shell::run_shell(cli.config.as_deref()),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ERROR: {err}");
            ExitCode::FAILURE
        }
    }
}
