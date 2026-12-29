mod agents;
mod audit;
mod config;
mod deps;
mod git;
mod handoff;
mod job;
mod runner;
mod sandbox;
mod setup;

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
    Run {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        no_model_start: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Some(Commands::CheckDeps { install }) => deps::run_check(install),
        Some(Commands::Setup { skip_install }) => setup::run_setup(cli.config.as_deref(), skip_install),
        Some(Commands::Run {
            agent,
            job,
            no_model_start,
        }) => runner::run_job(cli.config.as_deref(), agent.as_deref(), job.as_deref(), no_model_start),
        None => runner::run_job(cli.config.as_deref(), None, None, false),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ERROR: {err}");
            ExitCode::FAILURE
        }
    }
}
