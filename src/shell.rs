use crate::agents;
use crate::config::{
    add_extra_agents_dir, load_config, print_config, remove_extra_agents_dir, resolve_config_path,
    save_config, sync_pi_models_json, update_config_value,
};
use crate::deps;
use crate::history;
use crate::job;
use crate::runner;
use crate::setup;
use std::io::{self, Write};
use std::path::Path;

// --- argument splitting ---

fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quote_char = '"';

    for ch in line.chars() {
        if in_quotes {
            if ch == quote_char {
                in_quotes = false;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

// --- banner and help ---

fn print_banner(config_override: Option<&Path>) {
    println!("automationjob v{}", env!("CARGO_PKG_VERSION"));
    if let Ok(cfg_path) = resolve_config_path(config_override) {
        if let Ok(cfg) = load_config(&cfg_path) {
            let model = if cfg.model_name.trim().is_empty() {
                "(unset)"
            } else {
                cfg.model_name.trim()
            };
            println!("Model:  {model} ({})", cfg.model_base_url);
            println!("Config: {}", cfg_path.display());
            println!("Jobs:   {}", cfg.jobs_dir);
        } else {
            println!("Config not initialized yet. Type /setup to configure.");
        }
    }
    println!("Type /help for commands, /run to start a job, /health to check model, /exit to quit.\n");
}

fn print_help() {
    println!("Commands:");
    println!("  /run [job] [--agent <name>] [--branch <branch>] [--handoff <dir>] [--no-model-start] [--shutdown]");
    println!("      Run a job by name (in jobs dir), folder path, or job.json path");
    println!("  /history [number]");
    println!("      Browse past job runs and inspect individual agent task results");
    println!("  /health");
    println!("      Check model server connection health");
    println!("  /jobs");
    println!("      List jobs in the default jobs directory");
    println!("  /agents");
    println!("      List available agents across base and extra agent directories");
    println!("  /config");
    println!("      Show global configuration");
    println!("  /config set <key> <value>");
    println!("      Update a global configuration value (use '-' to clear optional values)");
    println!("  /config add-agent-dir <path>");
    println!("      Add an additional agents directory (base agents dir remains valid)");
    println!("  /config remove-agent-dir <path>");
    println!("      Remove an additional agents directory");
    println!("  /setup [--skip-install]");
    println!("      Run interactive initial setup");
    println!("  /deps [--install]");
    println!("      Check required dependencies");
    println!("  /clear");
    println!("      Clear the screen");
    println!("  /help");
    println!("      Show this help message");
    println!("  /exit | /quit");
    println!("      Exit automationjob");
}

// --- command handlers ---

fn handle_config(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let mut cfg = load_config(&cfg_path)?;

    if args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("show")) {
        print_config(&cfg, &cfg_path);
        return Ok(());
    }

    match args[0].to_ascii_lowercase().as_str() {
        "set" => {
            if args.len() < 3 {
                return Err("Usage: /config set <key> <value>".to_string());
            }
            let key = &args[1];
            let value = args[2..].join(" ");
            let needs_pi_sync = update_config_value(&mut cfg, key, &value)?;
            save_config(&cfg_path, &cfg)?;
            if needs_pi_sync {
                sync_pi_models_json(&cfg)?;
            }
            println!("Updated {key}.");
            Ok(())
        }
        "add-agent-dir" => {
            if args.len() < 2 {
                return Err("Usage: /config add-agent-dir <path>".to_string());
            }
            let path = args[1..].join(" ");
            let added = add_extra_agents_dir(&mut cfg, &path)?;
            save_config(&cfg_path, &cfg)?;
            println!("Added extra agents directory: {added}");
            Ok(())
        }
        "remove-agent-dir" => {
            if args.len() < 2 {
                return Err("Usage: /config remove-agent-dir <path>".to_string());
            }
            let path = args[1..].join(" ");
            if remove_extra_agents_dir(&mut cfg, &path)? {
                save_config(&cfg_path, &cfg)?;
                println!("Removed extra agents directory: {path}");
            } else {
                println!("Directory not found in extra_agents_dirs: {path}");
            }
            Ok(())
        }
        _ => Err(
            "Usage: /config [show] | /config set <key> <value> | /config add-agent-dir <path> | /config remove-agent-dir <path>"
                .to_string(),
        ),
    }
}

fn handle_run(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let mut job_override: Option<String> = None;
    let mut agent_override: Option<String> = None;
    let mut branch_override: Option<String> = None;
    let mut handoff_override: Option<String> = None;
    let mut no_model_start = false;
    let mut shutdown_override: Option<bool> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent" => {
                i += 1;
                agent_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent".to_string())?,
                );
            }
            "--job" => {
                i += 1;
                job_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --job".to_string())?,
                );
            }
            "--branch" => {
                i += 1;
                branch_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --branch".to_string())?,
                );
            }
            "--handoff" => {
                i += 1;
                handoff_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --handoff".to_string())?,
                );
            }
            "--no-model-start" => {
                no_model_start = true;
            }
            "--shutdown" => {
                shutdown_override = Some(true);
            }
            "--no-shutdown" => {
                shutdown_override = Some(false);
            }
            other if !other.starts_with('-') && job_override.is_none() => {
                job_override = Some(other.to_string());
            }
            other => {
                return Err(format!("Unknown /run option: {other}"));
            }
        }
        i += 1;
    }

    runner::run_job(
        config_override,
        agent_override.as_deref(),
        job_override.as_deref(),
        branch_override.as_deref(),
        handoff_override.as_deref(),
        no_model_start,
        shutdown_override,
    )
}

fn handle_health(config_override: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    runner::check_model_health(&cfg)
}

fn handle_history(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let runs = history::collect_runs(Path::new(&cfg.logs_dir));

    if let Some(first) = args.first() {
        let idx: usize = first
            .parse()
            .map_err(|_| format!("Invalid history index '{first}'. Use a number from /history."))?;
        if idx == 0 || idx > runs.len() {
            return Err(format!("History index {idx} out of range (1..={}).", runs.len()));
        }
        history::print_run_detail(&runs[idx - 1]);
        return Ok(());
    }

    history::print_runs(&runs);
    Ok(())
}

fn handle_jobs(config_override: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let jobs = job::list_jobs(Path::new(&cfg.jobs_dir));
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

fn handle_agents(config_override: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let list = agents::list_agents_multi(Path::new(&cfg.agents_dir), &cfg.extra_agents_dirs);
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

// --- repl loop ---

pub fn run_shell(config_override: Option<&Path>) -> Result<(), String> {
    print_banner(config_override);

    loop {
        print!("automationjob> ");
        let _ = io::stdout().flush();

        let mut line = String::new();
        let bytes = io::stdin()
            .read_line(&mut line)
            .map_err(|e| format!("Failed to read input: {e}"))?;
        if bytes == 0 {
            break;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let parts = split_args(trimmed);
        if parts.is_empty() {
            continue;
        }

        let cmd = parts[0].trim_start_matches('/').to_ascii_lowercase();
        let args = &parts[1..];

        let res = match cmd.as_str() {
            "exit" | "quit" | "q" => break,
            "help" | "h" | "?" => {
                print_help();
                Ok(())
            }
            "clear" | "cls" => {
                print!("\x1B[2J\x1B[1;1H");
                let _ = io::stdout().flush();
                Ok(())
            }
            "setup" => {
                let skip_install = args.iter().any(|a| a == "--skip-install");
                setup::run_setup(config_override, skip_install)
            }
            "config" => handle_config(config_override, args),
            "run" => handle_run(config_override, args),
            "health" => handle_health(config_override),
            "history" | "logs" | "runs" => handle_history(config_override, args),
            "jobs" => handle_jobs(config_override),
            "agents" => handle_agents(config_override),
            "deps" => {
                let install = args.iter().any(|a| a == "--install");
                deps::run_check(install)
            }
            _ => Err(format!(
                "Unknown command '{}'. Type /help for available commands.",
                parts[0]
            )),
        };

        if let Err(err) = res {
            eprintln!("ERROR: {err}");
        }
    }

    Ok(())
}
