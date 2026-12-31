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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustConfig {
    #[serde(default = "default_promote_after")]
    pub promote_after_accepted: usize,
    #[serde(default = "default_sample_every")]
    pub sample_every: usize,
}

fn default_promote_after() -> usize {
    20
}

fn default_sample_every() -> usize {
    5
}

impl Default for TrustConfig {
    fn default() -> Self {
        Self {
            promote_after_accepted: default_promote_after(),
            sample_every: default_sample_every(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImproveConfig {
    #[serde(default = "default_improve_min_cause_count")]
    pub min_cause_count: usize,
    #[serde(default = "default_improve_max_kept_changes")]
    pub max_kept_changes: usize,
    #[serde(default = "default_improve_max_consecutive_failures")]
    pub max_consecutive_failures: usize,
    #[serde(default = "default_improve_replay_repeats")]
    pub replay_repeats: usize,
    #[serde(default = "default_improve_replay_success_sample")]
    pub replay_success_sample: usize,
    #[serde(default = "default_improve_replay_holdout_sample")]
    pub replay_holdout_sample: usize,
    #[serde(default = "default_improve_token_budget")]
    pub token_budget: u64,
    #[serde(default = "default_improve_time_budget_secs")]
    pub time_budget_secs: u64,
    #[serde(default = "default_improve_fixed_later_commits")]
    pub fixed_later_window_commits: usize,
    #[serde(default = "default_improve_fixed_later_days")]
    pub fixed_later_window_days: u64,
    #[serde(default = "default_improve_watch_jobs")]
    pub watch_jobs: usize,
    #[serde(default = "default_improve_watch_drop_points")]
    pub watch_drop_points: f64,
    #[serde(default = "default_improve_trigger_after_jobs")]
    pub trigger_after_jobs: usize,
    #[serde(default)]
    pub trigger_cmd: String,
    #[serde(default)]
    pub auto_trigger: bool,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default = "default_improve_context_budget_min")]
    pub context_budget_min: usize,
    #[serde(default = "default_improve_context_budget_max")]
    pub context_budget_max: usize,
}

fn default_improve_min_cause_count() -> usize {
    3
}
fn default_improve_max_kept_changes() -> usize {
    3
}
fn default_improve_max_consecutive_failures() -> usize {
    2
}
fn default_improve_replay_repeats() -> usize {
    3
}
fn default_improve_replay_success_sample() -> usize {
    2
}
fn default_improve_replay_holdout_sample() -> usize {
    1
}
fn default_improve_token_budget() -> u64 {
    200_000
}
fn default_improve_time_budget_secs() -> u64 {
    1800
}
fn default_improve_fixed_later_commits() -> usize {
    20
}
fn default_improve_fixed_later_days() -> u64 {
    7
}
fn default_improve_watch_jobs() -> usize {
    20
}
fn default_improve_watch_drop_points() -> f64 {
    10.0
}
fn default_improve_trigger_after_jobs() -> usize {
    20
}
fn default_improve_context_budget_min() -> usize {
    2000
}
fn default_improve_context_budget_max() -> usize {
    32000
}

impl Default for ImproveConfig {
    fn default() -> Self {
        Self {
            min_cause_count: default_improve_min_cause_count(),
            max_kept_changes: default_improve_max_kept_changes(),
            max_consecutive_failures: default_improve_max_consecutive_failures(),
            replay_repeats: default_improve_replay_repeats(),
            replay_success_sample: default_improve_replay_success_sample(),
            replay_holdout_sample: default_improve_replay_holdout_sample(),
            token_budget: default_improve_token_budget(),
            time_budget_secs: default_improve_time_budget_secs(),
            fixed_later_window_commits: default_improve_fixed_later_commits(),
            fixed_later_window_days: default_improve_fixed_later_days(),
            watch_jobs: default_improve_watch_jobs(),
            watch_drop_points: default_improve_watch_drop_points(),
            trigger_after_jobs: default_improve_trigger_after_jobs(),
            trigger_cmd: String::new(),
            auto_trigger: false,
            allowed_models: Vec::new(),
            context_budget_min: default_improve_context_budget_min(),
            context_budget_max: default_improve_context_budget_max(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ModelPrice {
    #[serde(default)]
    pub input_per_1m_usd: f64,
    #[serde(default)]
    pub output_per_1m_usd: f64,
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
    #[serde(default)]
    pub model_unload_cmd: String,
    #[serde(default = "default_model_timeout")]
    pub model_start_timeout: u64,
    #[serde(default = "default_task_timeout")]
    pub task_timeout_secs: u64,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default)]
    pub retry_stop_on: Vec<String>,
    #[serde(default)]
    pub root_sandbox_dir: String,
    #[serde(default)]
    pub handoff_dir: String,
    #[serde(default)]
    pub handoff_include_patch: bool,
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
    #[serde(default)]
    pub on_complete_cmd: String,
    #[serde(default)]
    pub webhook_url: String,
    #[serde(default)]
    pub notify_on_complete: bool,
    #[serde(default = "default_agent_profiles")]
    pub agent_profiles: BTreeMap<String, AgentProfile>,
    #[serde(default)]
    pub trust: TrustConfig,
    #[serde(default)]
    pub improve: ImproveConfig,
    #[serde(default)]
    pub model_prices: BTreeMap<String, ModelPrice>,
    #[serde(default = "default_max_receipt_chars")]
    pub max_receipt_chars: usize,
    #[serde(default = "default_delegate_max_wait_secs")]
    pub delegate_max_wait_secs: u64,
}

fn default_max_receipt_chars() -> usize {
    2000
}

fn default_delegate_max_wait_secs() -> u64 {
    50
}

impl Config {
    /// Estimate worker cost in USD from configured per-1M token pricing for `model`.
    /// Returns `None` if no matching model price is configured.
    pub fn estimate_model_cost_usd(
        &self,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Option<f64> {
        let target = model.trim();
        if target.is_empty() {
            return None;
        }
        let price = self
            .model_prices
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(target))
            .map(|(_, v)| v)?;
        let cost = (input_tokens as f64 / 1_000_000.0) * price.input_per_1m_usd
            + (output_tokens as f64 / 1_000_000.0) * price.output_per_1m_usd;
        Some(cost)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model_provider: default_provider(),
            model_name: String::new(),
            model_api: default_api(),
            model_base_url: default_base_url(),
            model_health_url: default_health_url(),
            model_api_key: default_api_key(),
            model_load_bat: String::new(),
            model_unload_cmd: String::new(),
            model_start_timeout: default_model_timeout(),
            task_timeout_secs: default_task_timeout(),
            max_retries: 0,
            retry_stop_on: Vec::new(),
            root_sandbox_dir: String::new(),
            handoff_dir: String::new(),
            handoff_include_patch: false,
            base_branch: default_base_branch(),
            dependency_mode: DependencyMode::Separate,
            agents_dir: String::new(),
            extra_agents_dirs: Vec::new(),
            skills_dir: String::new(),
            base_dir: String::new(),
            jobs_dir: String::new(),
            logs_dir: String::new(),
            on_complete_cmd: String::new(),
            webhook_url: String::new(),
            notify_on_complete: false,
            agent_profiles: default_agent_profiles(),
            trust: TrustConfig::default(),
            improve: ImproveConfig::default(),
            model_prices: BTreeMap::new(),
            max_receipt_chars: default_max_receipt_chars(),
            delegate_max_wait_secs: default_delegate_max_wait_secs(),
        }
    }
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
    Ok(user_profile_dir()?.join(".autobots"))
}

pub fn resolve_config_path(override_path: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = override_path {
        return Ok(p.to_path_buf());
    }
    if let Ok(env_path) = env::var("AUTOBOTS_CONFIG") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    Ok(default_base_dir()?.join("config.json"))
}

pub fn load_config(path: &Path) -> Result<Config, String> {
    let raw = fs::read_to_string(path).map_err(|e| {
        format!(
            "Failed to read config {}: {e}. Run `autobots setup` first.",
            path.display()
        )
    })?;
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
        cfg.agents_dir = Path::new(&cfg.base_dir)
            .join("agents")
            .to_string_lossy()
            .to_string();
    }
    if cfg.skills_dir.trim().is_empty() {
        cfg.skills_dir = Path::new(&cfg.base_dir)
            .join("skills")
            .to_string_lossy()
            .to_string();
    }
    if cfg.jobs_dir.trim().is_empty() {
        cfg.jobs_dir = Path::new(&cfg.base_dir)
            .join("jobs")
            .to_string_lossy()
            .to_string();
    }
    if cfg.logs_dir.trim().is_empty() {
        cfg.logs_dir = Path::new(&cfg.base_dir)
            .join("logs")
            .to_string_lossy()
            .to_string();
    }
    if cfg.base_branch.trim().is_empty() {
        cfg.base_branch = "main".to_string();
    }
    if cfg.task_timeout_secs == 0 {
        cfg.task_timeout_secs = default_task_timeout();
    }
    if cfg.agent_profiles.is_empty() {
        cfg.agent_profiles = default_agent_profiles();
    }

    Ok(cfg)
}

pub fn save_config(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create config directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let content = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(path, format!("{content}\n"))
        .map_err(|e| format!("Failed to write config {}: {e}", path.display()))
}

pub fn normalize_base_url(raw: &str) -> String {
    let mut v = raw
        .trim()
        .trim_matches('"')
        .trim_end_matches('/')
        .to_string();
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

pub fn effective_handoff_dir(
    job_dir: &Path,
    cfg_default: Option<&str>,
    job_override: Option<&str>,
    cli_override: Option<&str>,
) -> PathBuf {
    for candidate in [cli_override, job_override, cfg_default] {
        if let Some(raw) = candidate {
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
    }
    job_dir.join("hand off")
}

pub fn effective_base_branch(
    cfg_default: Option<&str>,
    job_override: Option<&str>,
    cli_override: Option<&str>,
) -> String {
    for candidate in [cli_override, job_override, cfg_default] {
        if let Some(branch) = candidate {
            let trimmed = branch.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "main".to_string()
}

pub fn effective_worktrees_root(
    cfg: &Config,
    job_name: &str,
    run_number: u32,
    run_log_dir: &Path,
) -> (PathBuf, String) {
    let trimmed = cfg.root_sandbox_dir.trim().trim_matches('"');
    if !trimmed.is_empty() {
        let root = PathBuf::from(trimmed)
            .join(job_name)
            .join(format!("run-{run_number}"))
            .join("worktrees");
        (root, trimmed.to_string())
    } else {
        (run_log_dir.join("worktrees"), String::new())
    }
}

// --- config editing ---

pub fn print_config(cfg: &Config, cfg_path: &Path) {
    println!("Config file:         {}", cfg_path.display());
    println!(
        "model_load_bat:      {}",
        if cfg.model_load_bat.is_empty() {
            "(none)"
        } else {
            &cfg.model_load_bat
        }
    );
    println!(
        "model_unload_cmd:    {}",
        if cfg.model_unload_cmd.trim().is_empty() {
            "(none)"
        } else {
            &cfg.model_unload_cmd
        }
    );
    println!(
        "model_name:          {}",
        if cfg.model_name.is_empty() {
            "(unset)"
        } else {
            &cfg.model_name
        }
    );
    println!("model_base_url:      {}", cfg.model_base_url);
    println!("model_health_url:    {}", cfg.model_health_url);
    println!("model_provider:      {}", cfg.model_provider);
    println!("model_api:           {}", cfg.model_api);
    println!(
        "model_api_key:       {}",
        crate::redact::mask_secret(&cfg.model_api_key)
    );
    println!("model_start_timeout: {}", cfg.model_start_timeout);
    println!("task_timeout_secs:   {}", cfg.task_timeout_secs);
    println!("max_retries:         {}", cfg.max_retries);
    println!(
        "retry_stop_on:       {}",
        if cfg.retry_stop_on.is_empty() {
            "(none - retry all failures)".to_string()
        } else {
            cfg.retry_stop_on.join(", ")
        }
    );
    println!(
        "root_sandbox_dir:    {}",
        if cfg.root_sandbox_dir.trim().is_empty() {
            "(default: run log dir)"
        } else {
            &cfg.root_sandbox_dir
        }
    );
    println!(
        "handoff_dir:         {}",
        if cfg.handoff_dir.trim().is_empty() {
            "(default: job folder)"
        } else {
            &cfg.handoff_dir
        }
    );
    println!("handoff_include_patch: {}", cfg.handoff_include_patch);
    println!("base_branch:         {}", cfg.base_branch);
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
    println!(
        "on_complete_cmd:     {}",
        if cfg.on_complete_cmd.trim().is_empty() {
            "(none)"
        } else {
            &cfg.on_complete_cmd
        }
    );
    println!(
        "webhook_url:         {}",
        if cfg.webhook_url.trim().is_empty() {
            "(none)"
        } else {
            &cfg.webhook_url
        }
    );
    println!("notify_on_complete:  {}", cfg.notify_on_complete);
    let profile_names: Vec<&str> = cfg.agent_profiles.keys().map(String::as_str).collect();
    println!(
        "agent_profiles:      {}",
        if profile_names.is_empty() {
            "(none)".to_string()
        } else {
            profile_names.join(", ")
        }
    );
}

pub fn parse_csv_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed == "-" {
        return Vec::new();
    }
    trimmed
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn upsert_agent_profile(
    cfg: &mut Config,
    raw_name: &str,
    tools: Option<&str>,
    exclude_tools: Option<&str>,
    extensions: Option<&str>,
    skills: Option<&str>,
) -> Result<String, String> {
    let name = raw_name.trim().to_string();
    if name.is_empty() {
        return Err("Agent profile name cannot be empty.".to_string());
    }
    let entry = cfg.agent_profiles.entry(name.clone()).or_default();
    if let Some(v) = tools {
        entry.tools = parse_csv_list(v);
    }
    if let Some(v) = exclude_tools {
        entry.exclude_tools = parse_csv_list(v);
    }
    if let Some(v) = extensions {
        entry.extensions = parse_csv_list(v);
    }
    if let Some(v) = skills {
        entry.skills = parse_csv_list(v);
    }
    Ok(name)
}

pub fn remove_agent_profile(cfg: &mut Config, raw_name: &str) -> Result<bool, String> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err("Agent profile name cannot be empty.".to_string());
    }
    Ok(cfg.agent_profiles.remove(name).is_some())
}

pub fn print_agent_profiles(cfg: &Config) {
    if cfg.agent_profiles.is_empty() {
        println!("No agent profiles configured.");
        return;
    }
    for (name, profile) in &cfg.agent_profiles {
        println!(
            "{name}: tools=[{}] exclude_tools=[{}] extensions=[{}] skills=[{}]",
            profile.tools.join(", "),
            profile.exclude_tools.join(", "),
            profile.extensions.join(", "),
            profile.skills.join(", ")
        );
    }
}

pub fn print_agent_profile(cfg: &Config, raw_name: &str) -> Result<(), String> {
    let name = raw_name.trim();
    let profile = cfg
        .agent_profiles
        .get(name)
        .ok_or_else(|| format!("Agent profile '{name}' not found."))?;
    println!("Profile:       {name}");
    println!(
        "tools:         {}",
        if profile.tools.is_empty() {
            "(default)".to_string()
        } else {
            profile.tools.join(", ")
        }
    );
    println!(
        "exclude_tools: {}",
        if profile.exclude_tools.is_empty() {
            "(none)".to_string()
        } else {
            profile.exclude_tools.join(", ")
        }
    );
    println!(
        "extensions:    {}",
        if profile.extensions.is_empty() {
            "(none)".to_string()
        } else {
            profile.extensions.join(", ")
        }
    );
    println!(
        "skills:        {}",
        if profile.skills.is_empty() {
            "(none)".to_string()
        } else {
            profile.skills.join(", ")
        }
    );
    Ok(())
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
        return Err(format!(
            "Directory is already the base agents_dir: {resolved}"
        ));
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

pub fn normalize_stop_condition(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "unsecure" | "security" | "out_of_bounds" | "out-of-bounds" => Ok("unsecure".to_string()),
        "timeout" | "timed_out" | "timed-out" => Ok("timeout".to_string()),
        "blocked" => Ok("blocked".to_string()),
        "fail" | "worker_fail" | "worker-fail" => Ok("worker_fail".to_string()),
        "test" | "test_fail" | "test_failed" | "test-failed" => Ok("test_failed".to_string()),
        "process" | "process_fail" | "process_failed" | "process-failed" => {
            Ok("process_failed".to_string())
        }
        other => Err(format!(
            "Unknown stop condition '{other}'. Valid values: unsecure, timeout, blocked, worker_fail, test_failed, process_failed (or 'none' to clear)."
        )),
    }
}

pub fn parse_stop_conditions(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed == "-" || trimmed.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in trimmed.split(',') {
        let s = item.trim();
        if s.is_empty() {
            continue;
        }
        let norm = normalize_stop_condition(s)?;
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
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
            cfg.model_api_key = if val.is_empty() {
                "local".to_string()
            } else {
                val.to_string()
            };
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
        "max_retries" => {
            let retries: u32 = val
                .parse()
                .map_err(|_| "max_retries must be a non-negative integer.".to_string())?;
            cfg.max_retries = retries;
        }
        "retry_stop_on" => {
            cfg.retry_stop_on = parse_stop_conditions(val)?;
        }
        "root_sandbox_dir" => cfg.root_sandbox_dir = clearable.to_string(),
        "handoff_dir" => cfg.handoff_dir = clearable.to_string(),
        "handoff_include_patch" => match val.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => cfg.handoff_include_patch = true,
            "false" | "0" | "no" | "off" => cfg.handoff_include_patch = false,
            _ => {
                return Err(
                    "handoff_include_patch must be a boolean ('true' or 'false').".to_string(),
                )
            }
        },
        "model_unload_cmd" => cfg.model_unload_cmd = clearable.to_string(),
        "base_branch" => {
            if val.is_empty() {
                return Err("base_branch cannot be empty.".to_string());
            }
            cfg.base_branch = val.to_string();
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
        "on_complete_cmd" => cfg.on_complete_cmd = clearable.to_string(),
        "webhook_url" => cfg.webhook_url = clearable.to_string(),
        "notify_on_complete" => match val.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => cfg.notify_on_complete = true,
            "false" | "0" | "no" | "off" => cfg.notify_on_complete = false,
            _ => {
                return Err("notify_on_complete must be a boolean ('true' or 'false').".to_string())
            }
        },
        other => {
            return Err(format!(
                "Unknown config key '{other}'. Valid keys: model_load_bat, model_unload_cmd, model_name, model_base_url, model_health_url, model_provider, model_api, model_api_key, model_start_timeout, task_timeout_secs, max_retries, retry_stop_on, root_sandbox_dir, handoff_dir, handoff_include_patch, base_branch, dependency_mode, jobs_dir, agents_dir, skills_dir, logs_dir, on_complete_cmd, webhook_url, notify_on_complete"
            ));
        }
    }

    Ok(needs_pi_sync)
}

// --- pi models sync ---

pub fn sync_pi_models_json(cfg: &Config) -> Result<(), String> {
    sync_pi_models_json_ex(cfg, false)
}

pub fn sync_pi_models_json_ex(cfg: &Config, quiet: bool) -> Result<(), String> {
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
        if !quiet {
            println!("Synced Pi provider config: {}", models_path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> Config {
        Config {
            model_provider: default_provider(),
            model_name: "test-model".to_string(),
            model_api: default_api(),
            model_base_url: default_base_url(),
            model_health_url: default_health_url(),
            model_api_key: default_api_key(),
            model_load_bat: String::new(),
            model_unload_cmd: String::new(),
            model_start_timeout: default_model_timeout(),
            task_timeout_secs: default_task_timeout(),
            max_retries: 0,
            retry_stop_on: Vec::new(),
            root_sandbox_dir: String::new(),
            handoff_dir: String::new(),
            handoff_include_patch: false,
            base_branch: default_base_branch(),
            dependency_mode: DependencyMode::Separate,
            agents_dir: "agents".to_string(),
            extra_agents_dirs: Vec::new(),
            skills_dir: "skills".to_string(),
            base_dir: "base".to_string(),
            jobs_dir: "jobs".to_string(),
            logs_dir: "logs".to_string(),
            on_complete_cmd: String::new(),
            webhook_url: String::new(),
            notify_on_complete: false,
            agent_profiles: default_agent_profiles(),
            trust: TrustConfig::default(),
            improve: ImproveConfig::default(),
            model_prices: BTreeMap::new(),
            max_receipt_chars: default_max_receipt_chars(),
            delegate_max_wait_secs: default_delegate_max_wait_secs(),
        }
    }

    #[test]
    fn update_config_supports_step1_keys_and_error_lists_all() {
        let mut cfg = test_config();

        update_config_value(&mut cfg, "root_sandbox_dir", r"C:\sandbox").unwrap();
        assert_eq!(cfg.root_sandbox_dir, r"C:\sandbox");
        update_config_value(&mut cfg, "root_sandbox_dir", "-").unwrap();
        assert_eq!(cfg.root_sandbox_dir, "");

        update_config_value(&mut cfg, "handoff_dir", r"C:\handoffs").unwrap();
        assert_eq!(cfg.handoff_dir, r"C:\handoffs");
        update_config_value(&mut cfg, "handoff_dir", "-").unwrap();
        assert_eq!(cfg.handoff_dir, "");

        update_config_value(&mut cfg, "base_branch", "develop").unwrap();
        assert_eq!(cfg.base_branch, "develop");
        assert!(update_config_value(&mut cfg, "base_branch", "").is_err());

        let err = update_config_value(&mut cfg, "not_a_real_key", "x").unwrap_err();
        for key in [
            "skills_dir",
            "root_sandbox_dir",
            "handoff_dir",
            "base_branch",
        ] {
            assert!(err.contains(key), "missing {key} in error: {err}");
        }
    }

    #[test]
    fn precedence_helpers_respect_cli_job_config_default() {
        assert_eq!(
            effective_base_branch(Some("cfg-branch"), Some("job-branch"), Some("cli-branch")),
            "cli-branch"
        );
        assert_eq!(
            effective_base_branch(Some("cfg-branch"), Some("job-branch"), None),
            "job-branch"
        );
        assert_eq!(
            effective_base_branch(Some("cfg-branch"), None, None),
            "cfg-branch"
        );
        assert_eq!(effective_base_branch(None, None, None), "main");

        let job_dir = Path::new(r"C:\jobs\demo");
        assert_eq!(
            effective_handoff_dir(job_dir, Some(r"C:\cfg"), Some(r"C:\job"), Some(r"C:\cli")),
            PathBuf::from(r"C:\cli\hand off")
        );
        assert_eq!(
            effective_handoff_dir(job_dir, Some(r"C:\cfg"), Some(r"C:\job\hand off"), None),
            PathBuf::from(r"C:\job\hand off")
        );
        assert_eq!(
            effective_handoff_dir(job_dir, Some(r"C:\cfg"), None, None),
            PathBuf::from(r"C:\cfg\hand off")
        );
        assert_eq!(
            effective_handoff_dir(job_dir, None, None, None),
            job_dir.join("hand off")
        );
    }

    #[test]
    fn worktrees_root_uses_root_sandbox_dir_when_set() {
        let mut cfg = test_config();
        let log_dir = Path::new(r"C:\logs\demo\1");
        let (default_root, effective) = effective_worktrees_root(&cfg, "demo", 1, log_dir);
        assert_eq!(default_root, log_dir.join("worktrees"));
        assert_eq!(effective, "");

        cfg.root_sandbox_dir = r"C:\sandbox".to_string();
        let (sandbox_root, effective) = effective_worktrees_root(&cfg, "demo", 2, log_dir);
        assert_eq!(
            sandbox_root,
            PathBuf::from(r"C:\sandbox")
                .join("demo")
                .join("run-2")
                .join("worktrees")
        );
        assert_eq!(effective, r"C:\sandbox");
    }

    #[test]
    fn agent_profile_crud_roundtrip() {
        let mut cfg = test_config();
        upsert_agent_profile(
            &mut cfg,
            "reviewer",
            Some("read, grep"),
            Some("edit, write"),
            None,
            Some("skills/a.md"),
        )
        .unwrap();
        let p = cfg.agent_profiles.get("reviewer").unwrap();
        assert_eq!(p.tools, vec!["read", "grep"]);
        assert_eq!(p.exclude_tools, vec!["edit", "write"]);
        assert_eq!(p.skills, vec!["skills/a.md"]);

        upsert_agent_profile(&mut cfg, "reviewer", Some("-"), None, None, None).unwrap();
        assert!(cfg.agent_profiles.get("reviewer").unwrap().tools.is_empty());

        assert!(remove_agent_profile(&mut cfg, "reviewer").unwrap());
        assert!(!remove_agent_profile(&mut cfg, "reviewer").unwrap());
    }

    #[test]
    fn retry_config_keys_and_stop_conditions_validate() {
        let mut cfg = test_config();
        update_config_value(&mut cfg, "max_retries", "3").unwrap();
        assert_eq!(cfg.max_retries, 3);
        assert!(update_config_value(&mut cfg, "max_retries", "-1").is_err());

        update_config_value(&mut cfg, "retry_stop_on", "security, timeout, blocked").unwrap();
        assert_eq!(cfg.retry_stop_on, vec!["unsecure", "timeout", "blocked"]);
        update_config_value(&mut cfg, "retry_stop_on", "none").unwrap();
        assert!(cfg.retry_stop_on.is_empty());
        assert!(update_config_value(&mut cfg, "retry_stop_on", "bogus").is_err());

        let err = update_config_value(&mut cfg, "nope", "x").unwrap_err();
        assert!(err.contains("max_retries"));
        assert!(err.contains("retry_stop_on"));
    }

    #[test]
    fn callback_config_keys_update_and_clear() {
        let mut cfg = test_config();
        update_config_value(&mut cfg, "on_complete_cmd", "echo done").unwrap();
        assert_eq!(cfg.on_complete_cmd, "echo done");
        update_config_value(&mut cfg, "on_complete_cmd", "-").unwrap();
        assert_eq!(cfg.on_complete_cmd, "");

        update_config_value(&mut cfg, "webhook_url", "http://127.0.0.1:9000/hook").unwrap();
        assert_eq!(cfg.webhook_url, "http://127.0.0.1:9000/hook");
        update_config_value(&mut cfg, "webhook_url", "-").unwrap();
        assert_eq!(cfg.webhook_url, "");

        update_config_value(&mut cfg, "notify_on_complete", "true").unwrap();
        assert!(cfg.notify_on_complete);
        update_config_value(&mut cfg, "notify_on_complete", "false").unwrap();
        assert!(!cfg.notify_on_complete);
        assert!(update_config_value(&mut cfg, "notify_on_complete", "maybe").is_err());

        let err = update_config_value(&mut cfg, "bad", "x").unwrap_err();
        for key in ["on_complete_cmd", "webhook_url", "notify_on_complete"] {
            assert!(err.contains(key), "missing {key} in error: {err}");
        }
    }
}
