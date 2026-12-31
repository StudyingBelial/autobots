use crate::agents;
use crate::config::{
    add_extra_agents_dir, load_config, parse_stop_conditions, print_agent_profile,
    print_agent_profiles, print_config, remove_agent_profile, remove_extra_agents_dir,
    resolve_config_path, save_config, sync_pi_models_json, update_config_value,
    upsert_agent_profile,
};
use crate::deps;
use crate::eval;
use crate::history;
use crate::job;
use crate::orchestrate;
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
    println!("autobots v{}", env!("CARGO_PKG_VERSION"));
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
    println!(
        "Type /help for commands, /run to start a job, /health to check model, /exit to quit.\n"
    );
}

fn print_help() {
    println!("Commands:");
    println!("  /run [job] [--spec <file|->] [--agent <name>] [--branch <branch>] [--handoff <dir>] [--max-retries <n>] [--stop-on <list>] [--no-continue-session] [--no-model-start] [--shutdown|--no-shutdown] [--detach] [--on-complete <cmd>] [--sentinel <path>] [--webhook <url>] [--notify|--no-notify] [--non-interactive|--yes] [--json]");
    println!("      Run a job by name (in jobs dir), folder path, job.json path, or inline spec");
    println!("  /resume [job|log-dir] [--run <n>] [--log-dir <path>] [--agent <name>] [--max-retries <n>] [--stop-on <list>] [--no-continue-session] [--no-model-start] [--shutdown|--no-shutdown] [--detach] [--on-complete <cmd>] [--sentinel <path>] [--webhook <url>] [--notify|--no-notify] [--non-interactive|--yes] [--json]");
    println!("      Resume a previous run, reusing cleanly passed tasks and re-running failed/blocked ones");
    println!("  /init <name> --project <dir> [--task <name[:prompt]>]... [--spec <file|->] [--agent <name>] [--force] [--json]");
    println!("      Scaffold a job folder and instructions without manual authoring");
    println!("  /validate [job] [--spec <file|->] [--agent <name>] [--branch <branch>] [--handoff <dir>] [--json]");
    println!(
        "      Pre-flight validate manifest, git state, bounds, and agents without running Pi"
    );
    println!("  /status [job_id|job] [--run <n>] [--all] [--compact] [--json]");
    println!("      Inspect active or finished jobs (and compact handoffs)");
    println!("  /cancel <job_id|job> [--run <n>] [--json]");
    println!("      Cancel a running or queued job");
    println!(
        "  /logs <job_id|job> [--run <n>] [--task <name>] [--stream <s>] [--tail <n>] [--json]"
    );
    println!("      Tail worker, setup, or task logs (events, stderr, test, test-stdout, test-stderr, all)");
    println!(
        "  /diff <job_id|job> [--run <n>] [--task <name>] [--stat] [--max-lines <n>] [--json]"
    );
    println!("      Show git diff stat/patch for a job run or task");
    println!("  /history [number]");
    println!("      Browse past job runs and inspect individual agent task results");
    println!("  /eval [--job <name>] [--agent <name>] [--model <name>] [--prompt-version <v>] [--since <YYYY-MM-DD>] [--limit <n>] [--group-by agent|model|agent-model|all] [--include-reused] [--json]");
    println!("      Show pass-rate, retry, security, token, tool-call, and duration metrics (alias: /stats)");
    println!("  /compare <A> <B> [--agent-a .. --agent-b ..] [--model-a .. --model-b ..] [--prompt-a .. --prompt-b ..] [--job <name>] [--include-reused] [--json]");
    println!(
        "      Compare two runs (job_id, job:run, #index, path) or two agent/model/prompt cohorts"
    );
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
    println!("  /config profile list|show <name>|set <name> [--tools ...] [--exclude-tools ...] [--extensions ...] [--skills ...]|remove <name>");
    println!("      Manage agent profiles in config.json");
    println!("  /setup [--skip-install]");
    println!("      Run interactive initial setup");
    println!("  /deps [--install]");
    println!("      Check required dependencies");
    println!("  /clear");
    println!("      Clear the screen");
    println!("  /help");
    println!("      Show this help message");
    println!("  /exit | /quit");
    println!("      Exit autobots");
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
        "profile" => {
            let sub = args.get(1).map(|s| s.to_ascii_lowercase());
            match sub.as_deref() {
                None | Some("list") => {
                    print_agent_profiles(&cfg);
                    Ok(())
                }
                Some("show") => {
                    let name = args
                        .get(2)
                        .ok_or_else(|| "Usage: /config profile show <name>".to_string())?;
                    print_agent_profile(&cfg, name)
                }
                Some("remove") => {
                    let name = args
                        .get(2)
                        .ok_or_else(|| "Usage: /config profile remove <name>".to_string())?;
                    if remove_agent_profile(&mut cfg, name)? {
                        save_config(&cfg_path, &cfg)?;
                        println!("Removed agent profile '{name}'.");
                    } else {
                        println!("Agent profile not found: {name}");
                    }
                    Ok(())
                }
                Some("set") => {
                    let name = args
                        .get(2)
                        .ok_or_else(|| "Usage: /config profile set <name> [--tools a,b] [--exclude-tools c,d] [--extensions e,f] [--skills s,t]".to_string())?;
                    let mut tools: Option<String> = None;
                    let mut exclude_tools: Option<String> = None;
                    let mut extensions: Option<String> = None;
                    let mut skills: Option<String> = None;
                    let mut i = 3;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--tools" => {
                                i += 1;
                                tools = Some(args.get(i).cloned().ok_or_else(|| "Missing value for --tools".to_string())?);
                            }
                            "--exclude-tools" => {
                                i += 1;
                                exclude_tools = Some(args.get(i).cloned().ok_or_else(|| "Missing value for --exclude-tools".to_string())?);
                            }
                            "--extensions" => {
                                i += 1;
                                extensions = Some(args.get(i).cloned().ok_or_else(|| "Missing value for --extensions".to_string())?);
                            }
                            "--skills" => {
                                i += 1;
                                skills = Some(args.get(i).cloned().ok_or_else(|| "Missing value for --skills".to_string())?);
                            }
                            other => return Err(format!("Unknown /config profile set option: {other}")),
                        }
                        i += 1;
                    }
                    let updated = upsert_agent_profile(
                        &mut cfg,
                        name,
                        tools.as_deref(),
                        exclude_tools.as_deref(),
                        extensions.as_deref(),
                        skills.as_deref(),
                    )?;
                    save_config(&cfg_path, &cfg)?;
                    println!("Updated agent profile '{updated}'.");
                    Ok(())
                }
                _ => Err("Usage: /config profile list|show <name>|set <name> [flags]|remove <name>".to_string()),
            }
        }
        _ => Err(
            "Usage: /config [show] | /config set <key> <value> | /config add-agent-dir <path> | /config remove-agent-dir <path> | /config profile ..."
                .to_string(),
        ),
    }
}

fn handle_run(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let mut job_override: Option<String> = None;
    let mut spec_arg: Option<String> = None;
    let mut agent_override: Option<String> = None;
    let mut branch_override: Option<String> = None;
    let mut handoff_override: Option<String> = None;
    let mut max_retries_override: Option<u32> = None;
    let mut stop_on_override: Option<Vec<String>> = None;
    let mut no_continue_session = false;
    let mut no_model_start = false;
    let mut shutdown_override: Option<bool> = None;
    let mut detach = false;
    let mut on_complete_override: Option<String> = None;
    let mut sentinel_override: Option<String> = None;
    let mut webhook_override: Option<String> = None;
    let mut notify_override: Option<bool> = None;
    let mut non_interactive = false;
    let mut json_output = false;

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
            "--spec" => {
                i += 1;
                spec_arg = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --spec".to_string())?,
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
            "--max-retries" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --max-retries".to_string())?;
                max_retries_override =
                    Some(raw.parse().map_err(|_| {
                        "--max-retries must be a non-negative integer.".to_string()
                    })?);
            }
            "--stop-on" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --stop-on".to_string())?;
                stop_on_override = Some(parse_stop_conditions(raw)?);
            }
            "--no-continue-session" => {
                no_continue_session = true;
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
            "--detach" => {
                detach = true;
            }
            "--on-complete" => {
                i += 1;
                on_complete_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --on-complete".to_string())?,
                );
            }
            "--sentinel" => {
                i += 1;
                sentinel_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --sentinel".to_string())?,
                );
            }
            "--webhook" => {
                i += 1;
                webhook_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --webhook".to_string())?,
                );
            }
            "--notify" => {
                notify_override = Some(true);
            }
            "--no-notify" => {
                notify_override = Some(false);
            }
            "--non-interactive" | "--yes" | "-y" => {
                non_interactive = true;
            }
            "--json" => {
                json_output = true;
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

    if let Some(ref sa) = spec_arg {
        let cfg_path = resolve_config_path(config_override)?;
        let cfg = load_config(&cfg_path)?;
        let parsed = orchestrate::read_spec_input(sa)?;
        let init = orchestrate::materialize_spec(&cfg, &parsed, None, None, false, true)?;
        job_override = Some(init.job_dir);
    }

    let opts = runner::RunOptions {
        config_override,
        agent_override: agent_override.as_deref(),
        job_override: job_override.as_deref(),
        branch_override: branch_override.as_deref(),
        handoff_override: handoff_override.as_deref(),
        max_retries_override,
        stop_on_override: stop_on_override.as_deref(),
        no_continue_session,
        no_model_start,
        shutdown_override,
        non_interactive: non_interactive || detach,
        json_output,
        on_complete_override: on_complete_override.as_deref(),
        sentinel_override: sentinel_override.as_deref(),
        webhook_override: webhook_override.as_deref(),
        notify_override,
        preallocated_run: None,
    };
    if detach {
        let state = runner::detach_run(&opts)?;
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "Submitted detached job: {} (status: {})",
                state.job_id, state.status_path
            );
        }
        return Ok(());
    }
    let summary = runner::run_job(&opts)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

fn handle_resume(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let mut target: Option<String> = None;
    let mut run_number: Option<u32> = None;
    let mut log_dir_override: Option<std::path::PathBuf> = None;
    let mut agent_override: Option<String> = None;
    let mut max_retries_override: Option<u32> = None;
    let mut stop_on_override: Option<Vec<String>> = None;
    let mut no_continue_session = false;
    let mut no_model_start = false;
    let mut shutdown_override: Option<bool> = None;
    let mut detach = false;
    let mut on_complete_override: Option<String> = None;
    let mut sentinel_override: Option<String> = None;
    let mut webhook_override: Option<String> = None;
    let mut notify_override: Option<bool> = None;
    let mut non_interactive = false;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --run".to_string())?;
                run_number = Some(
                    raw.parse()
                        .map_err(|_| "--run must be a positive integer.".to_string())?,
                );
            }
            "--log-dir" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --log-dir".to_string())?;
                log_dir_override = Some(std::path::PathBuf::from(raw));
            }
            "--agent" => {
                i += 1;
                agent_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent".to_string())?,
                );
            }
            "--max-retries" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --max-retries".to_string())?;
                max_retries_override =
                    Some(raw.parse().map_err(|_| {
                        "--max-retries must be a non-negative integer.".to_string()
                    })?);
            }
            "--stop-on" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --stop-on".to_string())?;
                stop_on_override = Some(parse_stop_conditions(raw)?);
            }
            "--no-continue-session" => {
                no_continue_session = true;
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
            "--detach" => {
                detach = true;
            }
            "--on-complete" => {
                i += 1;
                on_complete_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --on-complete".to_string())?,
                );
            }
            "--sentinel" => {
                i += 1;
                sentinel_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --sentinel".to_string())?,
                );
            }
            "--webhook" => {
                i += 1;
                webhook_override = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --webhook".to_string())?,
                );
            }
            "--notify" => {
                notify_override = Some(true);
            }
            "--no-notify" => {
                notify_override = Some(false);
            }
            "--non-interactive" | "--yes" | "-y" => {
                non_interactive = true;
            }
            "--json" => {
                json_output = true;
            }
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_string());
            }
            other => {
                return Err(format!("Unknown /resume option: {other}"));
            }
        }
        i += 1;
    }

    let opts = runner::ResumeOptions {
        config_override,
        target: target.as_deref(),
        run_number,
        log_dir_override: log_dir_override.as_deref(),
        agent_override: agent_override.as_deref(),
        max_retries_override,
        stop_on_override: stop_on_override.as_deref(),
        no_continue_session,
        no_model_start,
        shutdown_override,
        non_interactive: non_interactive || detach,
        json_output,
        on_complete_override: on_complete_override.as_deref(),
        sentinel_override: sentinel_override.as_deref(),
        webhook_override: webhook_override.as_deref(),
        notify_override,
        preallocated_run: None,
    };
    if detach {
        let state = runner::detach_resume(&opts)?;
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "Submitted detached resume: {} (status: {})",
                state.job_id, state.status_path
            );
        }
        return Ok(());
    }
    let summary = runner::resume_job(&opts)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

fn handle_init(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;

    let mut name: Option<String> = None;
    let mut project: Option<String> = None;
    let mut tasks: Vec<String> = Vec::new();
    let mut spec_arg: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut force = false;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--project" => {
                i += 1;
                project = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --project".to_string())?,
                );
            }
            "--task" => {
                i += 1;
                tasks.push(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --task".to_string())?,
                );
            }
            "--spec" => {
                i += 1;
                spec_arg = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --spec".to_string())?,
                );
            }
            "--agent" => {
                i += 1;
                agent = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent".to_string())?,
                );
            }
            "--force" => force = true,
            "--json" => json_output = true,
            other if !other.starts_with('-') && name.is_none() => name = Some(other.to_string()),
            other => return Err(format!("Unknown /init option: {other}")),
        }
        i += 1;
    }

    let mut spec = if let Some(ref sa) = spec_arg {
        orchestrate::read_spec_input(sa)?
    } else {
        let project_dir = project.ok_or_else(|| {
            "Usage: /init <name> --project <dir> [--task <name[:prompt]>]... | --spec <file>"
                .to_string()
        })?;
        let parsed_tasks = if tasks.is_empty() {
            vec![orchestrate::parse_task_arg("impl")?]
        } else {
            tasks
                .iter()
                .map(|t| orchestrate::parse_task_arg(t))
                .collect::<Result<Vec<_>, _>>()?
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
    let init = orchestrate::materialize_spec(&cfg, &spec, name.as_deref(), None, force, false)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&init).map_err(|e| e.to_string())?
        );
    } else {
        println!("Initialized job '{}' at {}", init.job_name, init.job_dir);
    }
    Ok(())
}

fn handle_validate(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;

    let mut job_input: Option<String> = None;
    let mut spec_arg: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut handoff: Option<String> = None;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--job" => {
                i += 1;
                job_input = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --job".to_string())?,
                );
            }
            "--spec" => {
                i += 1;
                spec_arg = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --spec".to_string())?,
                );
            }
            "--agent" => {
                i += 1;
                agent = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent".to_string())?,
                );
            }
            "--branch" => {
                i += 1;
                branch = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --branch".to_string())?,
                );
            }
            "--handoff" => {
                i += 1;
                handoff = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --handoff".to_string())?,
                );
            }
            "--json" => json_output = true,
            other if !other.starts_with('-') && job_input.is_none() => {
                job_input = Some(other.to_string())
            }
            other => return Err(format!("Unknown /validate option: {other}")),
        }
        i += 1;
    }

    let spec = match spec_arg {
        Some(ref sa) => Some(orchestrate::read_spec_input(sa)?),
        None => None,
    };
    let report = orchestrate::validate_job(
        &cfg,
        job_input.as_deref(),
        spec.as_ref(),
        agent.as_deref(),
        branch.as_deref(),
        handoff.as_deref(),
    );
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_validation_report(&report);
    }
    Ok(())
}

fn handle_status(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let logs_root = Path::new(&cfg.logs_dir);

    let mut target: Option<String> = None;
    let mut run: Option<u32> = None;
    let mut all = false;
    let mut compact = false;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --run".to_string())?;
                run = Some(
                    raw.parse()
                        .map_err(|_| "--run must be a positive integer.".to_string())?,
                );
            }
            "--all" => all = true,
            "--compact" => compact = true,
            "--json" => json_output = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_string())
            }
            other => return Err(format!("Unknown /status option: {other}")),
        }
        i += 1;
    }

    if all || target.is_none() {
        let states = orchestrate::collect_job_states(logs_root);
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "jobs": states }))
                    .map_err(|e| e.to_string())?
            );
        } else {
            orchestrate::print_status_list(&states);
        }
        return Ok(());
    }

    let state = orchestrate::resolve_job_state(logs_root, target.as_deref().unwrap_or(""), run)?;
    if compact {
        let handoff = orchestrate::read_compact_handoff(&state)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&handoff).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_status_detail(&state);
    }
    Ok(())
}

fn handle_cancel(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let logs_root = Path::new(&cfg.logs_dir);

    let mut target: Option<String> = None;
    let mut run: Option<u32> = None;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --run".to_string())?;
                run = Some(
                    raw.parse()
                        .map_err(|_| "--run must be a positive integer.".to_string())?,
                );
            }
            "--json" => json_output = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_string())
            }
            other => return Err(format!("Unknown /cancel option: {other}")),
        }
        i += 1;
    }

    let target =
        target.ok_or_else(|| "Usage: /cancel <job_id|job> [--run <n>] [--json]".to_string())?;
    let state = orchestrate::cancel_job(logs_root, &target, run)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
        );
    } else {
        println!("Cancelled job '{}' (state={}).", state.job_id, state.state);
    }
    Ok(())
}

fn handle_logs(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let logs_root = Path::new(&cfg.logs_dir);

    let mut target: Option<String> = None;
    let mut run: Option<u32> = None;
    let mut task: Option<String> = None;
    let mut stream = String::new();
    let mut tail: usize = 200;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --run".to_string())?;
                run = Some(
                    raw.parse()
                        .map_err(|_| "--run must be a positive integer.".to_string())?,
                );
            }
            "--task" => {
                i += 1;
                task = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --task".to_string())?,
                );
            }
            "--stream" => {
                i += 1;
                stream = args
                    .get(i)
                    .cloned()
                    .ok_or_else(|| "Missing value for --stream".to_string())?;
            }
            "--tail" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --tail".to_string())?;
                tail = raw
                    .parse()
                    .map_err(|_| "--tail must be a non-negative integer.".to_string())?;
            }
            "--json" => json_output = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_string())
            }
            other => return Err(format!("Unknown /logs option: {other}")),
        }
        i += 1;
    }

    let target = target.ok_or_else(|| {
        "Usage: /logs <job_id|job> [--run <n>] [--task <name>] [--stream <s>] [--tail <n>] [--json]"
            .to_string()
    })?;
    let report =
        orchestrate::read_job_logs(logs_root, &target, run, task.as_deref(), &stream, tail)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_logs_report(&report);
    }
    Ok(())
}

fn handle_diff(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let logs_root = Path::new(&cfg.logs_dir);

    let mut target: Option<String> = None;
    let mut run: Option<u32> = None;
    let mut task: Option<String> = None;
    let mut stat_only = false;
    let mut max_lines: usize = 400;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --run".to_string())?;
                run = Some(
                    raw.parse()
                        .map_err(|_| "--run must be a positive integer.".to_string())?,
                );
            }
            "--task" => {
                i += 1;
                task = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --task".to_string())?,
                );
            }
            "--stat" => stat_only = true,
            "--max-lines" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --max-lines".to_string())?;
                max_lines = raw
                    .parse()
                    .map_err(|_| "--max-lines must be a non-negative integer.".to_string())?;
            }
            "--json" => json_output = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_string())
            }
            other => return Err(format!("Unknown /diff option: {other}")),
        }
        i += 1;
    }

    let target = target.ok_or_else(|| {
        "Usage: /diff <job_id|job> [--run <n>] [--task <name>] [--stat] [--max-lines <n>] [--json]"
            .to_string()
    })?;
    let report = orchestrate::read_job_diff(
        &cfg,
        logs_root,
        &target,
        run,
        task.as_deref(),
        stat_only,
        max_lines,
    )?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        orchestrate::print_diff_report(&report);
    }
    Ok(())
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
            return Err(format!(
                "History index {idx} out of range (1..={}).",
                runs.len()
            ));
        }
        history::print_run_detail(&runs[idx - 1]);
        return Ok(());
    }

    history::print_runs(&runs);
    Ok(())
}

fn handle_eval(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let runs = history::collect_runs(Path::new(&cfg.logs_dir));

    let mut filter = eval::EvalFilter::default();
    let mut json_output = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--job" => {
                i += 1;
                filter.job = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --job".to_string())?,
                );
            }
            "--agent" => {
                i += 1;
                filter.agent = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent".to_string())?,
                );
            }
            "--model" => {
                i += 1;
                filter.model = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --model".to_string())?,
                );
            }
            "--prompt-version" => {
                i += 1;
                filter.prompt_version = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --prompt-version".to_string())?,
                );
            }
            "--since" => {
                i += 1;
                filter.since = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --since".to_string())?,
                );
            }
            "--limit" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --limit".to_string())?;
                filter.limit = Some(
                    raw.parse()
                        .map_err(|_| "--limit must be a positive integer.".to_string())?,
                );
            }
            "--group-by" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --group-by".to_string())?;
                filter.group_by = eval::GroupBy::parse(raw)?;
            }
            "--include-reused" => filter.include_reused = true,
            "--json" => json_output = true,
            other => return Err(format!("Unknown /eval option: {other}")),
        }
        i += 1;
    }

    let report = eval::compute_eval_report(&runs, &filter);
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        eval::print_eval_report(&report);
    }
    Ok(())
}

fn handle_compare(config_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let cfg_path = resolve_config_path(config_override)?;
    let cfg = load_config(&cfg_path)?;
    let runs = history::collect_runs(Path::new(&cfg.logs_dir));

    let mut pos: Vec<String> = Vec::new();
    let mut agent_a: Option<String> = None;
    let mut agent_b: Option<String> = None;
    let mut model_a: Option<String> = None;
    let mut model_b: Option<String> = None;
    let mut prompt_a: Option<String> = None;
    let mut prompt_b: Option<String> = None;
    let mut job: Option<String> = None;
    let mut since: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut include_reused = false;
    let mut json_output = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent-a" => {
                i += 1;
                agent_a = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent-a".to_string())?,
                );
            }
            "--agent-b" => {
                i += 1;
                agent_b = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --agent-b".to_string())?,
                );
            }
            "--model-a" => {
                i += 1;
                model_a = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --model-a".to_string())?,
                );
            }
            "--model-b" => {
                i += 1;
                model_b = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --model-b".to_string())?,
                );
            }
            "--prompt-a" => {
                i += 1;
                prompt_a = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --prompt-a".to_string())?,
                );
            }
            "--prompt-b" => {
                i += 1;
                prompt_b = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --prompt-b".to_string())?,
                );
            }
            "--job" => {
                i += 1;
                job = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --job".to_string())?,
                );
            }
            "--since" => {
                i += 1;
                since = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| "Missing value for --since".to_string())?,
                );
            }
            "--limit" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "Missing value for --limit".to_string())?;
                limit = Some(
                    raw.parse()
                        .map_err(|_| "--limit must be a positive integer.".to_string())?,
                );
            }
            "--include-reused" => include_reused = true,
            "--json" => json_output = true,
            other if !other.starts_with('-') => pos.push(other.to_string()),
            other => return Err(format!("Unknown /compare option: {other}")),
        }
        i += 1;
    }

    let has_cohort_flags = agent_a.is_some()
        || agent_b.is_some()
        || model_a.is_some()
        || model_b.is_some()
        || prompt_a.is_some()
        || prompt_b.is_some();

    let report = if has_cohort_flags {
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
        eval::compare_cohorts(&runs, "A", &fa, "B", &fb)
    } else if pos.len() >= 2 {
        match (
            eval::resolve_run_selector(&runs, &pos[0]),
            eval::resolve_run_selector(&runs, &pos[1]),
        ) {
            (Some(ra), Some(rb)) => eval::compare_runs(&ra, &rb, include_reused),
            _ => {
                let fa = eval::EvalFilter {
                    job: job.clone(),
                    agent: Some(pos[0].clone()),
                    since: since.clone(),
                    limit,
                    include_reused,
                    group_by: eval::GroupBy::Agent,
                    ..eval::EvalFilter::default()
                };
                let fb = eval::EvalFilter {
                    job,
                    agent: Some(pos[1].clone()),
                    since,
                    limit,
                    include_reused,
                    group_by: eval::GroupBy::Agent,
                    ..eval::EvalFilter::default()
                };
                let rep = eval::compare_cohorts(
                    &runs,
                    &format!("agent={}", pos[0]),
                    &fa,
                    &format!("agent={}", pos[1]),
                    &fb,
                );
                if rep.stats_a.tasks_total == 0 && rep.stats_b.tasks_total == 0 {
                    return Err(format!(
                        "Could not resolve '{}' and '{}' as runs or agent names.",
                        pos[0], pos[1]
                    ));
                }
                rep
            }
        }
    } else {
        return Err(
            "Usage: /compare <A> <B> [--json] or /compare --agent-a <a> --agent-b <b>".to_string(),
        );
    };

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        eval::print_compare_report(&report);
    }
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
        print!("autobots> ");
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
            "resume" => handle_resume(config_override, args),
            "init" => handle_init(config_override, args),
            "validate" => handle_validate(config_override, args),
            "status" => handle_status(config_override, args),
            "cancel" => handle_cancel(config_override, args),
            "logs" => handle_logs(config_override, args),
            "diff" => handle_diff(config_override, args),
            "health" => handle_health(config_override),
            "history" | "runs" => handle_history(config_override, args),
            "eval" | "stats" => handle_eval(config_override, args),
            "compare" => handle_compare(config_override, args),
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
