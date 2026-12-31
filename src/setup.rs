use crate::agents;
use crate::config::{
    add_extra_agents_dir, default_agent_profiles, default_base_dir, derive_health_url, load_config,
    normalize_base_url, resolve_config_path, save_config, sync_pi_models_json, Config,
    DependencyMode,
};
use crate::deps;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

// --- prompts ---

fn read_default(prompt: &str, default_val: &str) -> String {
    if default_val.is_empty() {
        print!("{prompt}: ");
    } else {
        print!("{prompt} [{default_val}]: ");
    }
    let _ = io::stdout().flush();
    let mut input = String::new();
    let _ = io::stdin().read_line(&mut input);
    let trimmed = input.trim().trim_matches('"');
    if trimmed.is_empty() {
        default_val.to_string()
    } else {
        trimmed.to_string()
    }
}

// --- path registration ---

fn ensure_user_path_entry() {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let Some(exe_dir) = exe.parent() else {
        return;
    };
    let dir_str = exe_dir.to_string_lossy().to_string();
    let escaped = dir_str.replace('\'', "''");
    let script = format!(
        "$dir = '{escaped}'.TrimEnd('\\'); \
         $current = [Environment]::GetEnvironmentVariable('Path', 'User'); \
         if ($null -eq $current) {{ $current = '' }}; \
         $parts = $current -split ';' | ForEach-Object {{ $_.Trim().TrimEnd('\\') }} | Where-Object {{ $_ -ne '' }}; \
         if ($parts -notcontains $dir) {{ \
             $newPath = if ($current.Trim() -eq '') {{ $dir }} else {{ $current.TrimEnd(';') + ';' + $dir }}; \
             [Environment]::SetEnvironmentVariable('Path', $newPath, 'User'); \
             Write-Output 'ADDED' \
         }} else {{ \
             Write-Output 'EXISTS' \
         }}"
    );

    if let Ok(out) = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
    {
        if out.status.success() {
            let status = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if status == "ADDED" {
                println!("Added to user PATH: {dir_str}");
                println!("Open a new terminal to run `autobots` from anywhere.");
            } else if status == "EXISTS" {
                println!("Already on user PATH: {dir_str}");
            }
        }
    }
}

// --- setup flow ---

pub fn run_setup(config_override: Option<&Path>, skip_install: bool) -> Result<(), String> {
    let _tc = deps::ensure_dependencies(!skip_install)?;

    let cfg_path = resolve_config_path(config_override)?;
    let base_dir = cfg_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_base_dir().unwrap_or_else(|_| Path::new(".").to_path_buf()));

    let existing = load_config(&cfg_path).ok();

    let model_load_bat = read_default(
        "1) Model loader .bat path (empty or '-' for none)",
        existing
            .as_ref()
            .map(|c| c.model_load_bat.as_str())
            .unwrap_or(""),
    );
    let model_load_bat = if model_load_bat == "-" {
        String::new()
    } else {
        model_load_bat
    };

    let model_name = loop {
        let val = read_default(
            "2) Model name",
            existing
                .as_ref()
                .map(|c| c.model_name.as_str())
                .unwrap_or(""),
        );
        if !val.trim().is_empty() {
            break val;
        }
        println!("   Model name is required.");
    };

    let base_url_input = read_default(
        "3) Model API base URL",
        existing
            .as_ref()
            .map(|c| c.model_base_url.as_str())
            .unwrap_or("http://127.0.0.1:8080/v1"),
    );
    let model_base_url = normalize_base_url(&base_url_input);
    let model_health_url = derive_health_url(&model_base_url);

    let extra_agent_input = read_default("4) Additional agents directory (empty to skip)", "");

    let base_agents_dir = base_dir.join("agents").to_string_lossy().to_string();
    let agents_dir = existing
        .as_ref()
        .map(|c| c.agents_dir.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(base_agents_dir);
    let skills_dir = existing
        .as_ref()
        .map(|c| c.skills_dir.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| base_dir.join("skills").to_string_lossy().to_string());
    let jobs_dir = existing
        .as_ref()
        .map(|c| c.jobs_dir.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| base_dir.join("jobs").to_string_lossy().to_string());
    let logs_dir = existing
        .as_ref()
        .map(|c| c.logs_dir.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| base_dir.join("logs").to_string_lossy().to_string());

    let mut cfg = Config {
        model_provider: existing
            .as_ref()
            .map(|c| c.model_provider.clone())
            .unwrap_or_else(|| "local".to_string()),
        model_name,
        model_api: existing
            .as_ref()
            .map(|c| c.model_api.clone())
            .unwrap_or_else(|| "openai-completions".to_string()),
        model_base_url,
        model_health_url,
        model_api_key: existing
            .as_ref()
            .map(|c| c.model_api_key.clone())
            .unwrap_or_else(|| "local".to_string()),
        model_load_bat,
        model_unload_cmd: existing
            .as_ref()
            .map(|c| c.model_unload_cmd.clone())
            .unwrap_or_default(),
        model_start_timeout: existing
            .as_ref()
            .map(|c| c.model_start_timeout)
            .unwrap_or(180),
        task_timeout_secs: existing
            .as_ref()
            .map(|c| c.task_timeout_secs)
            .unwrap_or(600),
        max_retries: existing.as_ref().map(|c| c.max_retries).unwrap_or(0),
        retry_stop_on: existing
            .as_ref()
            .map(|c| c.retry_stop_on.clone())
            .unwrap_or_default(),
        root_sandbox_dir: existing
            .as_ref()
            .map(|c| c.root_sandbox_dir.clone())
            .unwrap_or_default(),
        handoff_dir: existing
            .as_ref()
            .map(|c| c.handoff_dir.clone())
            .unwrap_or_default(),
        handoff_include_patch: existing
            .as_ref()
            .map(|c| c.handoff_include_patch)
            .unwrap_or(false),
        base_branch: existing
            .as_ref()
            .map(|c| c.base_branch.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "main".to_string()),
        dependency_mode: existing
            .as_ref()
            .map(|c| c.dependency_mode)
            .unwrap_or(DependencyMode::Separate),
        agents_dir: agents_dir.clone(),
        extra_agents_dirs: existing
            .as_ref()
            .map(|c| c.extra_agents_dirs.clone())
            .unwrap_or_default(),
        skills_dir: skills_dir.clone(),
        base_dir: base_dir.to_string_lossy().to_string(),
        jobs_dir: jobs_dir.clone(),
        logs_dir: logs_dir.clone(),
        on_complete_cmd: existing
            .as_ref()
            .map(|c| c.on_complete_cmd.clone())
            .unwrap_or_default(),
        webhook_url: existing
            .as_ref()
            .map(|c| c.webhook_url.clone())
            .unwrap_or_default(),
        notify_on_complete: existing
            .as_ref()
            .map(|c| c.notify_on_complete)
            .unwrap_or(false),
        agent_profiles: existing
            .as_ref()
            .map(|c| c.agent_profiles.clone())
            .unwrap_or_else(default_agent_profiles),
        trust: crate::config::TrustConfig::default(),
        model_prices: existing
            .as_ref()
            .map(|c| c.model_prices.clone())
            .unwrap_or_default(),
        max_receipt_chars: existing
            .as_ref()
            .map(|c| c.max_receipt_chars)
            .unwrap_or(2000),
        delegate_max_wait_secs: existing
            .as_ref()
            .map(|c| c.delegate_max_wait_secs)
            .unwrap_or(50),
        improve: existing.map(|c| c.improve).unwrap_or_default(),
    };

    if !extra_agent_input.trim().is_empty() {
        let added = add_extra_agents_dir(&mut cfg, &extra_agent_input)?;
        println!("Added extra agents directory: {added}");
    }

    for dir in [
        &base_dir,
        Path::new(&agents_dir),
        Path::new(&skills_dir),
        Path::new(&jobs_dir),
        Path::new(&logs_dir),
    ] {
        fs::create_dir_all(dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    }

    save_config(&cfg_path, &cfg)?;
    sync_pi_models_json(&cfg)?;

    println!("\nSyncing packaged agents into {}", agents_dir);
    let _ = agents::sync_packaged_agents(Path::new(&agents_dir), false)?;

    println!("Syncing packaged skills into {}", skills_dir);
    let _ = agents::sync_packaged_skills(Path::new(&skills_dir), false)?;

    ensure_user_path_entry();

    println!("\n=== SETUP COMPLETE ===");
    println!("Config:   {}", cfg_path.display());
    println!("Agents:   {}", agents_dir);
    if !cfg.extra_agents_dirs.is_empty() {
        println!("Extra:    {}", cfg.extra_agents_dirs.join("; "));
    }
    println!("Skills:   {}", skills_dir);
    println!("Jobs:     {}", jobs_dir);
    println!("Logs:     {}", logs_dir);
    println!("Tip:      Run `autobots` to open the terminal shell, or `/config` to change settings later.");
    Ok(())
}
