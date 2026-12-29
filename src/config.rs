use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

// --- schema ---

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DependencyMode {
    #[default]
    Separate,
    DependentAutoMerge,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentProfile {
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub exclude_tools: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_provider")]
    pub model_provider: String,
    #[serde(default)]
    pub model_name: String,
    #[serde(default = "default_api")]
    pub model_api: String,
    #[serde(default = "default_base_url")]
    pub model_base_url: String,
    #[serde(default = "default_health_url")]
    pub model_health_url: String,
    #[serde(default = "default_api_key")]
    pub model_api_key: String,
    #[serde(default)]
    pub model_load_bat: String,
    #[serde(default = "default_model_timeout")]
    pub model_start_timeout: u64,
    #[serde(default = "default_task_timeout")]
    pub task_timeout_secs: u64,
    #[serde(default)]
    pub root_sandbox_dir: String,
    #[serde(default)]
    pub handoff_dir: String,
    #[serde(default = "default_base_branch")]
    pub base_branch: String,
    #[serde(default)]
    pub dependency_mode: DependencyMode,
    #[serde(default)]
    pub agents_dir: String,
    #[serde(default)]
    pub extra_agents_dirs: Vec<String>,
    #[serde(default)]
    pub skills_dir: String,
    #[serde(default)]
    pub base_dir: String,
    #[serde(default)]
    pub jobs_dir: String,
    #[serde(default)]
    pub logs_dir: String,
    #[serde(default = "default_agent_profiles")]
    pub agent_profiles: BTreeMap<String, AgentProfile>,
}

fn default_provider() -> String {
    "local".to_string()
}

fn default_api() -> String {
    "openai-completions".to_string()
}

fn default_base_url() -> String {
    "http://127.0.0.1:8080/v1".to_string()
}

fn default_health_url() -> String {
    "http://127.0.0.1:8080/health".to_string()
}

fn default_api_key() -> String {
    "local".to_string()
}

fn default_model_timeout() -> u64 {
    180
}

fn default_task_timeout() -> u64 {
    600
}

fn default_base_branch() -> String {
    "main".to_string()
}

pub fn default_agent_profiles() -> BTreeMap<String, AgentProfile> {
    let mut map = BTreeMap::new();
    map.insert(
        "cinis".to_string(),
        AgentProfile {
            tools: vec![
                "read".into(),
                "edit".into(),
                "write".into(),
                "powershell".into(),
                "grep".into(),
                "find".into(),
                "ls".into(),
            ],
            exclude_tools: Vec::new(),
            extensions: Vec::new(),
            skills: Vec::new(),
        },
    );
    map.insert(
        "argus".to_string(),
        AgentProfile {
            tools: Vec::new(),
            exclude_tools: vec![
                "edit".into(),
                "write".into(),
                "powershell".into(),
                "bash".into(),
            ],
            extensions: Vec::new(),
            skills: Vec::new(),
        },
    );
    map.insert(
        "sisyphus".to_string(),
        AgentProfile {
            tools: vec![
                "read".into(),
                "edit".into(),
                "write".into(),
                "powershell".into(),
                "grep".into(),
                "find".into(),
                "ls".into(),
            ],
            exclude_tools: Vec::new(),
            extensions: Vec::new(),
            skills: Vec::new(),
        },
    );
    map
}

// --- paths and io ---

pub fn user_profile_dir() -> Result<PathBuf, String> {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| "USERPROFILE environment variable is not set.".to_string())
}

pub fn default_base_dir() -> Result<PathBuf, String> {
    Ok(user_profile_dir()?.join(".automationjob"))
}

pub fn resolve_config_path(override_path: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = override_path {
        return Ok(p.to_path_buf());
    }
    if let Ok(env_path) = env::var("AUTOMATIONJOB_CONFIG") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    Ok(default_base_dir()?.join("config.json"))
}

pub fn load_config(path: &Path) -> Result<Config, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read config {}: {e}. Run `automationjob setup` first.", path.display()))?;
    let mut cfg: Config = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?;

    let base_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    if cfg.base_dir.trim().is_empty() {
        cfg.base_dir = base_dir.to_string_lossy().to_string();
    }
    if cfg.agents_dir.trim().is_empty() {
        cfg.agents_dir = Path::new(&cfg.base_dir).join("agents").to_string_lossy().to_string();
    }
    if cfg.skills_dir.trim().is_empty() {
        cfg.skills_dir = Path::new(&cfg.base_dir).join("skills").to_string_lossy().to_string();
    }
    if cfg.jobs_dir.trim().is_empty() {
        cfg.jobs_dir = Path::new(&cfg.base_dir).join("jobs").to_string_lossy().to_string();
    }
    if cfg.logs_dir.trim().is_empty() {
        cfg.logs_dir = Path::new(&cfg.base_dir).join("logs").to_string_lossy().to_string();
    }
    if cfg.base_branch.trim().is_empty() {
        cfg.base_branch = "main".to_string();
    }
    if cfg.task_timeout_secs == 0 {
        cfg.task_timeout_secs = default_task_timeout();
    }
    if cfg.agent_profiles.is_empty() {
        cfg.agent_profiles = default_agent_profiles();
    } else {
        for (name, profile) in default_agent_profiles() {
            cfg.agent_profiles.entry(name).or_insert(profile);
        }
    }

    Ok(cfg)
}

pub fn save_config(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config directory {}: {e}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(path, format!("{content}\n"))
        .map_err(|e| format!("Failed to write config {}: {e}", path.display()))
}

pub fn normalize_base_url(raw: &str) -> String {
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

pub fn derive_health_url(base_url: &str) -> String {
    let Some((scheme, rest)) = base_url.split_once("://") else {
        return String::new();
    };
    let host_port = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host_port}/health")
}

pub fn effective_handoff_dir(job_dir: &Path, job_override: Option<&str>) -> PathBuf {
    if let Some(raw) = job_override {
        let trimmed = raw.trim().trim_matches('"');
        if !trimmed.is_empty() {
            let configured = PathBuf::from(trimmed);
            let is_named_handoff = configured
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("hand off"))
                .unwrap_or(false);
            return if is_named_handoff {
                configured
            } else {
                configured.join("hand off")
            };
        }
    }
    job_dir.join("hand off")
}

pub fn effective_base_branch(job_override: Option<&str>, cli_or_prompt: Option<&str>) -> String {
    if let Some(branch) = cli_or_prompt {
        let trimmed = branch.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(branch) = job_override {
        let trimmed = branch.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "main".to_string()
}

// --- config editing ---

pub fn print_config(cfg: &Config, cfg_path: &Path) {
    println!("Config file:         {}", cfg_path.display());
    println!("model_load_bat:      {}", if cfg.model_load_bat.is_empty() { "(none)" } else { &cfg.model_load_bat });
    println!("model_name:          {}", if cfg.model_name.is_empty() { "(unset)" } else { &cfg.model_name });
    println!("model_base_url:      {}", cfg.model_base_url);
    println!("model_health_url:    {}", cfg.model_health_url);
    println!("model_provider:      {}", cfg.model_provider);
    println!("model_api:           {}", cfg.model_api);
    println!("model_api_key:       {}", cfg.model_api_key);
    println!("model_start_timeout: {}", cfg.model_start_timeout);
    println!("task_timeout_secs:   {}", cfg.task_timeout_secs);
    println!(
        "dependency_mode:     {}",
        match cfg.dependency_mode {
            DependencyMode::Separate => "separate",
            DependencyMode::DependentAutoMerge => "dependent_auto_merge",
        }
    );
    println!("agents_dir:          {}", cfg.agents_dir);
    println!(
        "extra_agents_dirs:   {}",
        if cfg.extra_agents_dirs.is_empty() {
            "(none)".to_string()
        } else {
            cfg.extra_agents_dirs.join("; ")
        }
    );
    println!("skills_dir:          {}", cfg.skills_dir);
    println!("jobs_dir:            {}", cfg.jobs_dir);
    println!("logs_dir:            {}", cfg.logs_dir);
}

pub fn add_extra_agents_dir(cfg: &mut Config, raw_path: &str) -> Result<String, String> {
    let trimmed = raw_path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("Agent directory path cannot be empty.".to_string());
    }
    let dir = Path::new(trimmed);
    if !dir.is_dir() {
        return Err(format!("Agent directory does not exist: {}", dir.display()));
    }
    let resolved = dir
        .canonicalize()
        .map(|p| {
            let s = p.to_string_lossy().to_string();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
        })
        .unwrap_or_else(|_| trimmed.to_string());

    if cfg.agents_dir.eq_ignore_ascii_case(&resolved) {
        return Err(format!("Directory is already the base agents_dir: {resolved}"));
    }
    if cfg
        .extra_agents_dirs
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&resolved))
    {
        return Ok(resolved);
    }
    cfg.extra_agents_dirs.push(resolved.clone());
    Ok(resolved)
}

pub fn remove_extra_agents_dir(cfg: &mut Config, raw_path: &str) -> Result<bool, String> {
    let trimmed = raw_path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("Agent directory path cannot be empty.".to_string());
    }
    let norm_target = trimmed.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let before = cfg.extra_agents_dirs.len();
    cfg.extra_agents_dirs.retain(|existing| {
        existing.trim_end_matches(['\\', '/']).to_ascii_lowercase() != norm_target
    });
    Ok(cfg.extra_agents_dirs.len() < before)
}

pub fn update_config_value(cfg: &mut Config, key: &str, raw_value: &str) -> Result<bool, String> {
    let val = raw_value.trim().trim_matches('"');
    let clearable = if val == "-" { "" } else { val };
    let mut needs_pi_sync = false;

    match key.trim().to_ascii_lowercase().as_str() {
        "model_load_bat" => cfg.model_load_bat = clearable.to_string(),
        "model_name" => {
            if val.is_empty() {
                return Err("model_name cannot be empty.".to_string());
            }
            cfg.model_name = val.to_string();
            needs_pi_sync = true;
        }
        "model_base_url" => {
            let normalized = normalize_base_url(val);
            cfg.model_health_url = derive_health_url(&normalized);
            cfg.model_base_url = normalized;
            needs_pi_sync = true;
        }
        "model_health_url" => cfg.model_health_url = clearable.to_string(),
        "model_provider" => {
            if val.is_empty() {
                return Err("model_provider cannot be empty.".to_string());
            }
            cfg.model_provider = val.to_string();
            needs_pi_sync = true;
        }
        "model_api" => {
            if val.is_empty() {
                return Err("model_api cannot be empty.".to_string());
            }
            cfg.model_api = val.to_string();
            needs_pi_sync = true;
        }
        "model_api_key" => {
            cfg.model_api_key = if val.is_empty() { "local".to_string() } else { val.to_string() };
            needs_pi_sync = true;
        }
        "model_start_timeout" => {
            let secs: u64 = val
                .parse()
                .map_err(|_| "model_start_timeout must be a positive integer.".to_string())?;
            if secs == 0 {
                return Err("model_start_timeout must be greater than 0.".to_string());
            }
            cfg.model_start_timeout = secs;
        }
        "task_timeout_secs" => {
            let secs: u64 = val
                .parse()
                .map_err(|_| "task_timeout_secs must be a positive integer.".to_string())?;
            if secs == 0 {
                return Err("task_timeout_secs must be greater than 0.".to_string());
            }
            cfg.task_timeout_secs = secs;
        }
        "dependency_mode" => match val.to_ascii_lowercase().as_str() {
            "separate" => cfg.dependency_mode = DependencyMode::Separate,
            "dependent_auto_merge" => cfg.dependency_mode = DependencyMode::DependentAutoMerge,
            _ => {
                return Err(
                    "dependency_mode must be 'separate' or 'dependent_auto_merge'.".to_string(),
                )
            }
        },
        "jobs_dir" => {
            if val.is_empty() {
                return Err("jobs_dir cannot be empty.".to_string());
            }
            cfg.jobs_dir = val.to_string();
        }
        "agents_dir" => {
            if val.is_empty() {
                return Err("agents_dir cannot be empty.".to_string());
            }
            cfg.agents_dir = val.to_string();
        }
        "skills_dir" => {
            if val.is_empty() {
                return Err("skills_dir cannot be empty.".to_string());
            }
            cfg.skills_dir = val.to_string();
        }
        "logs_dir" => {
            if val.is_empty() {
                return Err("logs_dir cannot be empty.".to_string());
            }
            cfg.logs_dir = val.to_string();
        }
        other => {
            return Err(format!(
                "Unknown config key '{other}'. Valid keys: model_load_bat, model_name, model_base_url, model_health_url, model_provider, model_api, model_api_key, model_start_timeout, task_timeout_secs, dependency_mode, jobs_dir, agents_dir, logs_dir"
            ));
        }
    }

    Ok(needs_pi_sync)
}

// --- pi models sync ---

pub fn sync_pi_models_json(cfg: &Config) -> Result<(), String> {
    let base_url = cfg.model_base_url.trim();
    let model_name = cfg.model_name.trim();
    if base_url.is_empty() || model_name.is_empty() {
        return Ok(());
    }

    let pi_agent_dir = user_profile_dir()?.join(".pi").join("agent");
    fs::create_dir_all(&pi_agent_dir)
        .map_err(|e| format!("Failed to create {}: {e}", pi_agent_dir.display()))?;
    let models_path = pi_agent_dir.join("models.json");

    let mut root: serde_json::Value = if models_path.is_file() {
        fs::read_to_string(&models_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    if !root.is_object() {
        root = serde_json::json!({});
    }
    let obj = root.as_object_mut().unwrap();
    obj.entry("$schema")
        .or_insert_with(|| serde_json::json!("https://pi.dev/schemas/models.schema.json"));
    let providers = obj
        .entry("providers")
        .or_insert_with(|| serde_json::json!({}));
    if !providers.is_object() {
        *providers = serde_json::json!({});
    }
    providers.as_object_mut().unwrap().insert(
        cfg.model_provider.clone(),
        serde_json::json!({
            "baseUrl": base_url,
            "api": cfg.model_api,
            "apiKey": cfg.model_api_key,
            "models": [
                {
                    "id": model_name,
                    "name": model_name
                }
            ]
        }),
    );

    let serialized = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("Failed to serialize models.json: {e}"))?;
    let desired = format!("{serialized}\n");
    let unchanged = fs::read_to_string(&models_path).ok().as_deref() == Some(desired.as_str());
    if !unchanged {
        fs::write(&models_path, desired)
            .map_err(|e| format!("Failed to write {}: {e}", models_path.display()))?;
        println!("Synced Pi provider config: {}", models_path.display());
    }
    Ok(())
}
