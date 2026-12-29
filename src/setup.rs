use crate::agents;
use crate::config::{
    default_agent_profiles, default_base_dir, load_config, resolve_config_path, save_config,
    sync_pi_models_json, Config, DependencyMode,
};
use crate::deps;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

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

fn normalize_base_url(raw: &str) -> String {
    let mut v = raw.trim().trim_matches('"').trim_end_matches('/').to_string();
    if v.is_empty() {
        return "http://127.0.0.1:8080/v1".to_string();
    }
    if !v.starts_with("http://") && !v.starts_with("https://") {
        v = format!("http://{v}");
    }
    if !v.ends_with("/v1") && v.matches('/').count() == 2 {
        v.push_str("/v1");
    }
    v
}

fn derive_health_url(base_url: &str) -> String {
    let Some((scheme, rest)) = base_url.split_once("://") else {
        return String::new();
    };
    let host_port = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host_port}/health")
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

    let root_sandbox_dir = read_default(
        "4) Root sandbox directory (empty for none)",
        existing
            .as_ref()
            .map(|c| c.root_sandbox_dir.as_str())
            .unwrap_or(""),
    );

    let handoff_dir = read_default(
        "5) Handoff directory (empty = <project_dir>\\hand off)",
        existing
            .as_ref()
            .map(|c| c.handoff_dir.as_str())
            .unwrap_or(""),
    );

    let base_branch = read_default(
        "6) Default base branch",
        existing
            .as_ref()
            .map(|c| c.base_branch.as_str())
            .unwrap_or("main"),
    );
    let base_branch = if base_branch.trim().is_empty() {
        "main".to_string()
    } else {
        base_branch
    };

    let default_jobs = base_dir.join("jobs").to_string_lossy().to_string();
    let jobs_dir = read_default(
        "7) Jobs directory",
        existing
            .as_ref()
            .map(|c| c.jobs_dir.as_str())
            .unwrap_or(&default_jobs),
    );

    let agents_dir = base_dir.join("agents").to_string_lossy().to_string();
    let logs_dir = base_dir.join("logs").to_string_lossy().to_string();

    let cfg = Config {
        model_provider: "local".to_string(),
        model_name,
        model_api: "openai-completions".to_string(),
        model_base_url,
        model_health_url,
        model_api_key: "local".to_string(),
        model_load_bat,
        model_start_timeout: existing.as_ref().map(|c| c.model_start_timeout).unwrap_or(180),
        task_timeout_secs: existing.as_ref().map(|c| c.task_timeout_secs).unwrap_or(600),
        root_sandbox_dir,
        handoff_dir,
        base_branch,
        dependency_mode: existing
            .as_ref()
            .map(|c| c.dependency_mode)
            .unwrap_or(DependencyMode::Separate),
        agents_dir: agents_dir.clone(),
        base_dir: base_dir.to_string_lossy().to_string(),
        jobs_dir: jobs_dir.clone(),
        logs_dir: logs_dir.clone(),
        agent_profiles: existing
            .map(|c| c.agent_profiles)
            .unwrap_or_else(default_agent_profiles),
    };

    for dir in [&base_dir, Path::new(&agents_dir), Path::new(&jobs_dir), Path::new(&logs_dir)] {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    }

    save_config(&cfg_path, &cfg)?;
    sync_pi_models_json(&cfg)?;
    println!("\nSyncing packaged agents into {}", agents_dir);
    let _ = agents::sync_packaged_agents(Path::new(&agents_dir), false)?;

    println!("\n=== SETUP COMPLETE ===");
    println!("Config:   {}", cfg_path.display());
    println!("Agents:   {}", agents_dir);
    println!("Jobs:     {}", jobs_dir);
    println!("Logs:     {}", logs_dir);
    Ok(())
}
