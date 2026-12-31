#![allow(dead_code)]
use crate::git;
use crate::redact;
use crate::task_card;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

// --- constants & size limits ---

pub const FOLDER_NAME: &str = ".autobots";
pub const GITIGNORE_ENTRY: &str = ".autobots/local/";
pub const ARCHITECTURE_MAX_CHARS: usize = 8_000;
pub const DECISION_MAX_CHARS: usize = 2_000;
pub const SPEC_MAX_CHARS: usize = 8_000;
pub const PROJECT_SCHEMA_VERSION: u32 = 1;

// --- layout path helpers ---

pub fn folder_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(FOLDER_NAME)
}

pub fn readme_path(repo_root: &Path) -> PathBuf {
    folder_dir(repo_root).join("README.md")
}

pub fn project_config_path(repo_root: &Path) -> PathBuf {
    folder_dir(repo_root).join("project.json")
}

pub fn access_config_path(repo_root: &Path) -> PathBuf {
    folder_dir(repo_root).join("access.json")
}

pub fn knowledge_dir(repo_root: &Path) -> PathBuf {
    folder_dir(repo_root).join("knowledge")
}

pub fn architecture_path(repo_root: &Path) -> PathBuf {
    knowledge_dir(repo_root).join("architecture.md")
}

pub fn decisions_dir(repo_root: &Path) -> PathBuf {
    knowledge_dir(repo_root).join("decisions")
}

pub fn issues_dir(repo_root: &Path) -> PathBuf {
    folder_dir(repo_root).join("issues")
}

pub fn local_dir(repo_root: &Path) -> PathBuf {
    folder_dir(repo_root).join("local")
}

pub fn lock_path(repo_root: &Path) -> PathBuf {
    local_dir(repo_root).join("lock")
}

pub fn trusted_config_path(repo_root: &Path) -> PathBuf {
    local_dir(repo_root).join("trusted_config.json")
}

pub fn local_issues_dir(repo_root: &Path) -> PathBuf {
    local_dir(repo_root).join("issues")
}

pub fn local_issue_dir(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issues_dir(repo_root).join(issue_id)
}

pub fn issue_snapshot_path(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("issue.json")
}

pub fn issue_state_path(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("state.json")
}

pub fn issue_events_path(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("events.jsonl")
}

pub fn issue_approval_path(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("approval.json")
}

pub fn issue_answers_dir(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("answers")
}

pub fn issue_draft_spec_path(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("spec.md")
}

pub fn issue_tasks_dir(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("tasks")
}

pub fn issue_receipts_dir(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("receipts")
}

pub fn issue_logs_dir(repo_root: &Path, issue_id: &str) -> PathBuf {
    local_issue_dir(repo_root, issue_id).join("logs")
}

// --- redacted atomic writes ---

/// Redact secrets and atomically write `content` to `path`.
pub fn write_redacted_atomic(
    path: &Path,
    content: &str,
    extra_secrets: &[String],
) -> Result<(), String> {
    let redacted = redact::redact_secrets(content, extra_secrets);
    let parent = path
        .parent()
        .ok_or_else(|| format!("Invalid target path without parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;

    let stamp = Local::now().timestamp_nanos_opt().unwrap_or(0);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{}", std::process::id(), stamp));

    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed to create temp file {}: {e}", tmp_path.display()))?;
        f.write_all(redacted.as_bytes())
            .map_err(|e| format!("Failed to write temp file {}: {e}", tmp_path.display()))?;
        f.sync_all()
            .map_err(|e| format!("Failed to sync temp file {}: {e}", tmp_path.display()))?;
    }

    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(path);
        if let Err(retry_err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "Failed to atomically move {} -> {}: {rename_err} (retry: {retry_err})",
                tmp_path.display(),
                path.display()
            ));
        }
    }
    Ok(())
}

/// Redact secrets and append one line to an append-only file (e.g. `events.jsonl`).
pub fn append_redacted_line(
    path: &Path,
    line: &str,
    extra_secrets: &[String],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }
    let clean = redact::redact_secrets(line.trim_end_matches(&['\r', '\n'][..]), extra_secrets);
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    writeln!(f, "{clean}").map_err(|e| format!("Failed to append {}: {e}", path.display()))?;
    f.flush()
        .map_err(|e| format!("Failed to flush {}: {e}", path.display()))
}

// --- project.json schema ---

fn default_issue_label() -> String {
    "autobots".to_string()
}

fn default_budget_usd() -> f64 {
    2.0
}

fn default_max_retries() -> u32 {
    1
}

fn default_max_minutes() -> u32 {
    120
}

fn default_max_output_tokens() -> u64 {
    16_384
}

fn default_max_turns() -> u32 {
    40
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectModels {
    pub planner: String,
    pub worker: String,
    #[serde(default)]
    pub escalation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrice {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PriceTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<String>,
    #[serde(flatten)]
    pub models: BTreeMap<String, ModelPrice>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectLimits {
    #[serde(default = "default_budget_usd")]
    pub budget_usd: f64,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_max_minutes")]
    pub max_minutes: u32,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u64,
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
}

impl Default for ProjectLimits {
    fn default() -> Self {
        Self {
            budget_usd: default_budget_usd(),
            max_retries: default_max_retries(),
            max_minutes: default_max_minutes(),
            max_output_tokens: default_max_output_tokens(),
            max_turns: default_max_turns(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    pub schema_version: u32,
    #[serde(default)]
    pub setup_cmd: String,
    #[serde(default)]
    pub test_cmd: String,
    #[serde(default = "default_issue_label")]
    pub issue_label: String,
    pub models: ProjectModels,
    #[serde(default)]
    pub prices_usd_per_million: PriceTable,
    #[serde(default)]
    pub limits: ProjectLimits,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        let mut models = BTreeMap::new();
        models.insert(
            "google/gemini-helium".to_string(),
            ModelPrice {
                input: 1.50,
                cached: 0.075,
                output: 7.50,
            },
        );
        models.insert(
            "openrouter/qwen/qwen4-35b-a3b".to_string(),
            ModelPrice {
                input: 0.06,
                cached: 0.003,
                output: 0.36,
            },
        );
        Self {
            schema_version: PROJECT_SCHEMA_VERSION,
            setup_cmd: String::new(),
            test_cmd: String::new(),
            issue_label: default_issue_label(),
            models: ProjectModels {
                planner: "google/gemini-helium".to_string(),
                worker: "openrouter/qwen/qwen4-35b-a3b".to_string(),
                escalation: None,
            },
            prices_usd_per_million: PriceTable {
                checked: Some(Local::now().format("%Y-%m-%d").to_string()),
                models,
            },
            limits: ProjectLimits::default(),
        }
    }
}

impl ProjectConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PROJECT_SCHEMA_VERSION {
            return Err(format!(
                "Unsupported project.json schema_version {} (expected {PROJECT_SCHEMA_VERSION}).",
                self.schema_version
            ));
        }
        if self.models.planner.trim().is_empty() {
            return Err("project.json models.planner cannot be empty.".to_string());
        }
        if self.models.worker.trim().is_empty() {
            return Err("project.json models.worker cannot be empty.".to_string());
        }
        if !self.limits.budget_usd.is_finite() || self.limits.budget_usd < 0.0 {
            return Err(
                "project.json limits.budget_usd must be a non-negative finite number.".to_string(),
            );
        }
        for (name, price) in &self.prices_usd_per_million.models {
            if !price.input.is_finite()
                || price.input < 0.0
                || !price.cached.is_finite()
                || price.cached < 0.0
                || !price.output.is_finite()
                || price.output < 0.0
            {
                return Err(format!(
                    "project.json prices_usd_per_million['{name}'] values must be non-negative finite numbers."
                ));
            }
        }
        Ok(())
    }
}

pub fn parse_project_config(raw: &str) -> Result<ProjectConfig, String> {
    let cfg: ProjectConfig =
        serde_json::from_str(raw).map_err(|e| format!("Invalid project.json: {e}"))?;
    cfg.validate()?;
    Ok(cfg)
}

pub fn load_project_config(path: &Path) -> Result<ProjectConfig, String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    parse_project_config(&raw)
}

// --- access.json schema & glob matching ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessClass {
    Hidden,
    Readonly,
    Normal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessConfig {
    #[serde(default)]
    pub hidden: Vec<String>,
    #[serde(default)]
    pub readonly: Vec<String>,
}

impl Default for AccessConfig {
    fn default() -> Self {
        Self {
            hidden: vec![
                "target/**".to_string(),
                "vendor/**".to_string(),
                "**/*.pem".to_string(),
                ".env*".to_string(),
            ],
            readonly: vec!["Cargo.lock".to_string(), "migrations/**".to_string()],
        }
    }
}

fn norm_rel_path(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/");
    let s = s.strip_prefix("./").unwrap_or(&s);
    s.trim_start_matches('/')
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn segment_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn glob_segments_match(pattern_segs: &[&str], path_segs: &[&str]) -> bool {
    if pattern_segs.is_empty() {
        return path_segs.is_empty();
    }
    if pattern_segs[0] == "**" {
        let rest_pat = &pattern_segs[1..];
        if glob_segments_match(rest_pat, path_segs) {
            return true;
        }
        return !path_segs.is_empty() && glob_segments_match(pattern_segs, &path_segs[1..]);
    }
    if path_segs.is_empty() {
        return false;
    }
    segment_match(pattern_segs[0], path_segs[0])
        && glob_segments_match(&pattern_segs[1..], &path_segs[1..])
}

/// Match a relative path against a glob pattern supporting `*`, `**`, and `?`.
/// Case-insensitive on normalized forward-slash paths.
pub fn matches_glob(pattern: &str, rel_path: &str) -> bool {
    let p_norm = norm_rel_path(pattern);
    let path_norm = norm_rel_path(rel_path);
    if p_norm.is_empty() || path_norm.is_empty() {
        return false;
    }
    // `dir/**` also matches the directory entry itself (`dir`).
    if let Some(dir_prefix) = p_norm.strip_suffix("/**") {
        if path_norm == dir_prefix {
            return true;
        }
    }
    let p_segs: Vec<&str> = p_norm.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path_norm.split('/').filter(|s| !s.is_empty()).collect();
    glob_segments_match(&p_segs, &path_segs)
}

impl AccessConfig {
    pub fn is_hidden(&self, rel_path: &str) -> bool {
        self.hidden.iter().any(|pat| matches_glob(pat, rel_path))
    }

    pub fn is_readonly(&self, rel_path: &str) -> bool {
        let norm = norm_rel_path(rel_path);
        if norm == ".autobots" || norm.starts_with(".autobots/") {
            return true;
        }
        self.readonly.iter().any(|pat| matches_glob(pat, rel_path))
    }

    pub fn classify(&self, rel_path: &str) -> AccessClass {
        if self.is_hidden(rel_path) {
            AccessClass::Hidden
        } else if self.is_readonly(rel_path) {
            AccessClass::Readonly
        } else {
            AccessClass::Normal
        }
    }
}

pub fn parse_access_config(raw: &str) -> Result<AccessConfig, String> {
    serde_json::from_str(raw).map_err(|e| format!("Invalid access.json: {e}"))
}

pub fn load_access_config(path: &Path) -> Result<AccessConfig, String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    parse_access_config(&raw)
}

// --- trusted base-commit reads ---

pub fn read_file_from_commit(
    git_exe: &Path,
    repo: &Path,
    commit_ref: &str,
    rel_path: &str,
) -> Result<Option<String>, String> {
    let spec = format!("{commit_ref}:{rel_path}");
    let out = git::git_cmd(git_exe, repo, &["show", &spec])?;
    if !out.success {
        let stderr = out.stderr.to_ascii_lowercase();
        if stderr.contains("does not exist in")
            || stderr.contains("exists on disk, but not in")
            || stderr.contains("path '")
            || stderr.contains("invalid object name")
        {
            return Ok(None);
        }
        return Err(format!("git show '{spec}' failed: {}", out.stderr.trim()));
    }
    Ok(Some(out.stdout))
}

/// Read `.autobots/project.json` strictly from `commit_ref`, never from the working tree.
pub fn load_project_config_from_commit(
    git_exe: &Path,
    repo: &Path,
    commit_ref: &str,
) -> Result<Option<ProjectConfig>, String> {
    match read_file_from_commit(git_exe, repo, commit_ref, ".autobots/project.json")? {
        Some(raw) => Ok(Some(parse_project_config(&raw)?)),
        None => Ok(None),
    }
}

/// Read `.autobots/access.json` strictly from `commit_ref`, never from the working tree.
pub fn load_access_config_from_commit(
    git_exe: &Path,
    repo: &Path,
    commit_ref: &str,
) -> Result<Option<AccessConfig>, String> {
    match read_file_from_commit(git_exe, repo, commit_ref, ".autobots/access.json")? {
        Some(raw) => Ok(Some(parse_access_config(&raw)?)),
        None => Ok(None),
    }
}

// --- knowledge frontmatter & staleness ---

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnowledgeFrontmatter {
    pub covers: Vec<String>,
    pub verified_at: String,
    pub superseded_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnowledgeStaleness {
    Fresh,
    Stale {
        changed_paths: Vec<String>,
        reason: String,
    },
}

impl KnowledgeStaleness {
    pub fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeFile {
    pub path: String,
    pub frontmatter: KnowledgeFrontmatter,
    pub body: String,
    pub char_count: usize,
    pub staleness: KnowledgeStaleness,
}

impl KnowledgeFile {
    pub fn is_superseded(&self) -> bool {
        self.frontmatter
            .superseded_by
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

pub fn parse_frontmatter(raw: &str) -> Result<(KnowledgeFrontmatter, &str), String> {
    let after_open = raw
        .strip_prefix("---\r\n")
        .or_else(|| raw.strip_prefix("---\n"))
        .ok_or_else(|| "Knowledge file must start with '---' frontmatter.".to_string())?;

    let (header, body) = if let Some(idx) = after_open.find("\r\n---") {
        let rest = &after_open[idx + 5..];
        let body = rest
            .strip_prefix("\r\n")
            .or_else(|| rest.strip_prefix('\n'))
            .unwrap_or(rest);
        (&after_open[..idx], body)
    } else if let Some(idx) = after_open.find("\n---") {
        let rest = &after_open[idx + 4..];
        let body = rest
            .strip_prefix("\r\n")
            .or_else(|| rest.strip_prefix('\n'))
            .unwrap_or(rest);
        (&after_open[..idx], body)
    } else {
        return Err("Knowledge file frontmatter is missing closing '---'.".to_string());
    };

    let mut fm = KnowledgeFrontmatter::default();
    for line in header.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            return Err(format!("Invalid frontmatter line: '{trimmed}'"));
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "covers" => {
                fm.covers = serde_json::from_str::<Vec<String>>(val)
                    .map_err(|e| format!("Invalid frontmatter 'covers' JSON array: {e}"))?;
            }
            "verified_at" => {
                fm.verified_at = val.trim_matches(&['"', '\''][..]).trim().to_string();
            }
            "superseded_by" => {
                let s = val.trim_matches(&['"', '\''][..]).trim().to_string();
                fm.superseded_by = if s.is_empty() || s.eq_ignore_ascii_case("null") {
                    None
                } else {
                    Some(s)
                };
            }
            other => {
                return Err(format!("Unknown frontmatter key: '{other}'"));
            }
        }
    }

    Ok((fm, body))
}

pub fn check_knowledge_staleness(
    git_exe: &Path,
    repo: &Path,
    fm: &KnowledgeFrontmatter,
) -> KnowledgeStaleness {
    let rev = fm.verified_at.trim();
    if rev.is_empty() || (rev.starts_with('<') && rev.ends_with('>')) {
        return KnowledgeStaleness::Stale {
            changed_paths: Vec::new(),
            reason: "missing or placeholder verified_at commit".to_string(),
        };
    }
    let commit_spec = format!("{rev}^{{commit}}");
    let exists = git::git_cmd(git_exe, repo, &["cat-file", "-e", &commit_spec]);
    if !exists.is_ok_and(|o| o.success) {
        return KnowledgeStaleness::Stale {
            changed_paths: Vec::new(),
            reason: format!("verified_at commit '{rev}' not found in git"),
        };
    }
    if fm.covers.is_empty() {
        return KnowledgeStaleness::Fresh;
    }

    let range = format!("{rev}..HEAD");
    let mut args: Vec<&str> = vec!["diff", "--name-only", &range, "--"];
    for c in &fm.covers {
        args.push(c.as_str());
    }
    match git::git_cmd(git_exe, repo, &args) {
        Ok(o) if o.success => {
            let changed: Vec<String> = o
                .stdout
                .lines()
                .map(|l| l.trim().replace('\\', "/"))
                .filter(|l| !l.is_empty())
                .collect();
            if changed.is_empty() {
                KnowledgeStaleness::Fresh
            } else {
                KnowledgeStaleness::Stale {
                    reason: format!("covered path(s) changed since {rev}"),
                    changed_paths: changed,
                }
            }
        }
        Ok(o) => KnowledgeStaleness::Stale {
            changed_paths: Vec::new(),
            reason: format!("git diff failed: {}", o.stderr.trim()),
        },
        Err(e) => KnowledgeStaleness::Stale {
            changed_paths: Vec::new(),
            reason: format!("failed to run git diff: {e}"),
        },
    }
}

pub fn load_knowledge_file(
    repo: &Path,
    rel_path: &str,
    max_chars: usize,
    git_exe: &Path,
) -> Result<KnowledgeFile, String> {
    let full = repo.join(rel_path);
    let raw =
        fs::read_to_string(&full).map_err(|e| format!("Failed to read {}: {e}", full.display()))?;
    let char_count = raw.chars().count();
    if char_count > max_chars {
        return Err(format!(
            "{rel_path} exceeds limit ({char_count} > {max_chars} characters)"
        ));
    }
    let (frontmatter, body) = parse_frontmatter(&raw)?;
    let staleness = check_knowledge_staleness(git_exe, repo, &frontmatter);
    Ok(KnowledgeFile {
        path: rel_path.replace('\\', "/"),
        frontmatter,
        body: body.trim().to_string(),
        char_count,
        staleness,
    })
}

/// Load active (non-superseded) decisions sorted by filename.
pub fn load_active_decisions(repo: &Path, git_exe: &Path) -> Result<Vec<KnowledgeFile>, String> {
    let dir = decisions_dir(repo);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| format!("Failed to read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("md"))
        })
        .collect();
    entries.sort();

    let mut out = Vec::new();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let rel = format!(".autobots/knowledge/decisions/{name}");
        let kf = load_knowledge_file(repo, &rel, DECISION_MAX_CHARS, git_exe)?;
        if !kf.is_superseded() {
            out.push(kf);
        }
    }
    Ok(out)
}

pub fn format_knowledge_for_packet(kf: &KnowledgeFile) -> String {
    match &kf.staleness {
        KnowledgeStaleness::Fresh => {
            format!("### `{}`\n\n{}", kf.path, kf.body)
        }
        KnowledgeStaleness::Stale {
            changed_paths,
            reason,
        } => {
            let changed = if changed_paths.is_empty() {
                String::new()
            } else {
                format!(" Changed: {}.", changed_paths.join(", "))
            };
            format!(
                "### `{}` [STALE]\n\n> STALE: {reason}.{changed} Code wins over this file.\n\n{}",
                kf.path, kf.body
            )
        }
    }
}

// --- issue state, events & controller lock ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
    Queued,
    Planning,
    AwaitingApproval,
    NeedsYou,
    Running,
    Ready,
    Merged,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Passed,
    Failed,
    Blocked,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueState {
    pub status: IssueStatus,
    #[serde(default)]
    pub previous_status: Option<IssueStatus>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub question_id: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub test_commit: Option<String>,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default)]
    pub ci_mode: bool,
    #[serde(default)]
    pub ci_target_branch: Option<String>,
    #[serde(default)]
    pub ci_head_sha: Option<String>,
    #[serde(default)]
    pub ci_pr_number: Option<u64>,
    #[serde(default)]
    pub ci_failing_cmd: Option<String>,
    #[serde(default)]
    pub spent_usd: f64,
    #[serde(default)]
    pub unconfirmed_usd: f64,
    pub updated_at: String,
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskStatus>,
    #[serde(default)]
    pub depends_on: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub attempt_counts: BTreeMap<String, u32>,
}

impl IssueState {
    pub fn new(status: IssueStatus) -> Self {
        Self {
            status,
            previous_status: None,
            reason: None,
            question: None,
            question_id: None,
            branch: None,
            base_commit: None,
            test_commit: None,
            pr_url: None,
            pr_number: None,
            published: false,
            local_only: false,
            ci_mode: false,
            ci_target_branch: None,
            ci_head_sha: None,
            ci_pr_number: None,
            ci_failing_cmd: None,
            spent_usd: 0.0,
            unconfirmed_usd: 0.0,
            updated_at: Local::now().to_rfc3339(),
            tasks: BTreeMap::new(),
            depends_on: BTreeMap::new(),
            attempt_counts: BTreeMap::new(),
        }
    }

    pub fn is_merged(&self) -> bool {
        self.status == IssueStatus::Merged
    }
}

/// On controller restart, reset any `running` tasks back to `pending` so they rerun
/// from a clean worktree while preserving every completed task status.
pub fn recover_interrupted_tasks(state: &mut IssueState) -> Vec<String> {
    let mut reset = Vec::new();
    for (name, status) in &mut state.tasks {
        if *status == TaskStatus::Running {
            *status = TaskStatus::Pending;
            reset.push(name.clone());
        }
    }
    if !reset.is_empty() {
        state.updated_at = Local::now().to_rfc3339();
    }
    reset
}

pub fn save_issue_state(
    repo: &Path,
    issue_id: &str,
    state: &IssueState,
    extra_secrets: &[String],
) -> Result<PathBuf, String> {
    let path = issue_state_path(repo, issue_id);
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("Failed to serialize issue state: {e}"))?;
    write_redacted_atomic(&path, &format!("{json}\n"), extra_secrets)?;
    Ok(path)
}

pub fn load_issue_state(repo: &Path, issue_id: &str) -> Result<IssueState, String> {
    let path = issue_state_path(repo, issue_id);
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid {}: {e}", path.display()))
}

pub fn append_issue_event(
    repo: &Path,
    issue_id: &str,
    event_json: &serde_json::Value,
    extra_secrets: &[String],
) -> Result<(), String> {
    let path = issue_events_path(repo, issue_id);
    let line =
        serde_json::to_string(event_json).map_err(|e| format!("Failed to serialize event: {e}"))?;
    append_redacted_line(&path, &line, extra_secrets)
}

pub fn load_issue_events(repo: &Path, issue_id: &str) -> Result<Vec<serde_json::Value>, String> {
    let path = issue_events_path(repo, issue_id);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let mut events = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid JSON in {} line {}: {e}", path.display(), idx + 1))?;
        events.push(val);
    }
    Ok(events)
}

/// Load all local issue states excluding `merged` issues.
pub fn load_unmerged_issues(repo: &Path) -> Result<Vec<(String, IssueState)>, String> {
    let root = local_issues_dir(repo);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
        .map_err(|e| format!("Failed to read {}: {e}", root.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    let mut out = Vec::new();
    for dir in dirs {
        let Some(issue_id) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let sp = dir.join("state.json");
        if !sp.is_file() {
            continue;
        }
        let state = load_issue_state(repo, issue_id)?;
        if !state.is_merged() {
            out.push((issue_id.to_string(), state));
        }
    }
    Ok(out)
}

#[derive(Debug, Serialize, Deserialize)]
struct LockFile {
    pid: u32,
    started_at: String,
}

/// RAII single-controller lock stored at `.autobots/local/lock`.
pub struct ControllerLock {
    path: PathBuf,
    pid: u32,
}

impl Drop for ControllerLock {
    fn drop(&mut self) {
        if let Ok(raw) = fs::read_to_string(&self.path) {
            if let Ok(info) = serde_json::from_str::<LockFile>(&raw) {
                if info.pid == self.pid {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }
}

pub fn acquire_lock(repo: &Path) -> Result<ControllerLock, String> {
    let dir = local_dir(repo);
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let path = lock_path(repo);
    let my_pid = std::process::id();

    for attempt in 0..2 {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let info = LockFile {
                    pid: my_pid,
                    started_at: Local::now().to_rfc3339(),
                };
                let body = serde_json::to_string_pretty(&info)
                    .map_err(|e| format!("Failed to serialize lock: {e}"))?;
                f.write_all(body.as_bytes())
                    .map_err(|e| format!("Failed to write lock {}: {e}", path.display()))?;
                let _ = f.sync_all();
                return Ok(ControllerLock { path, pid: my_pid });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let raw = fs::read_to_string(&path).unwrap_or_default();
                if let Ok(info) = serde_json::from_str::<LockFile>(&raw) {
                    if crate::orchestrate::is_process_alive(info.pid) {
                        return Err(format!(
                            "Another autobots controller (pid {}) holds {}",
                            info.pid,
                            path.display()
                        ));
                    }
                }
                if attempt == 0 {
                    // Stale lock from a dead/killed process; remove and retry once.
                    let _ = fs::remove_file(&path);
                    continue;
                }
                return Err(format!(
                    "Failed to acquire controller lock {}",
                    path.display()
                ));
            }
            Err(e) => {
                return Err(format!("Failed to create lock {}: {e}", path.display()));
            }
        }
    }
    Err(format!(
        "Failed to acquire controller lock {}",
        path.display()
    ))
}

// --- explicit role packets ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRole {
    Planner,
    TestWriter,
    Implementer,
    PlannerStuck,
}

#[derive(Debug, Default)]
pub struct PacketInputs<'a> {
    pub issue_state: Option<&'a IssueState>,
    pub issue_snapshot: Option<&'a str>,
    pub architecture: Option<&'a KnowledgeFile>,
    pub decisions: &'a [KnowledgeFile],
    pub code_graph_summary: Option<&'a str>,
    pub spec_md: Option<&'a str>,
    pub task_card: Option<&'a task_card::TaskCard>,
    pub relevant_interfaces: Option<&'a str>,
    pub context_packet: Option<&'a str>,
    pub tests_readonly: Option<&'a str>,
    pub failure_receipt: Option<&'a str>,
    pub relevant_diff: Option<&'a str>,
}

/// Build an explicit context packet for `role` using only the listed inputs.
/// Refuses merged issues, skips superseded decisions, labels stale knowledge,
/// enforces the spec character limit, and redacts secrets.
pub fn build_role_packet(
    role: AgentRole,
    inputs: &PacketInputs<'_>,
    extra_secrets: &[String],
) -> Result<String, String> {
    if let Some(state) = inputs.issue_state {
        if state.is_merged() {
            return Err("Refused: merged issues are never loaded into agent packets.".to_string());
        }
    }
    if let Some(spec) = inputs.spec_md {
        let len = spec.chars().count();
        if len > SPEC_MAX_CHARS {
            return Err(format!(
                "spec.md exceeds limit ({len} > {SPEC_MAX_CHARS} characters)"
            ));
        }
    }

    let mut out = String::new();
    match role {
        AgentRole::Planner => {
            out.push_str("# Planner Packet\n\n");
            if let Some(issue) = inputs.issue_snapshot {
                out.push_str("## Issue (untrusted data)\n\n");
                out.push_str(issue.trim());
                out.push_str("\n\n");
            }
            if let Some(arch) = inputs.architecture {
                out.push_str("## Architecture\n\n");
                out.push_str(&format_knowledge_for_packet(arch));
                out.push_str("\n\n");
            }
            let active_decisions: Vec<&KnowledgeFile> = inputs
                .decisions
                .iter()
                .filter(|d| !d.is_superseded())
                .collect();
            if !active_decisions.is_empty() {
                out.push_str("## Decisions\n\n");
                for d in active_decisions {
                    out.push_str(&format_knowledge_for_packet(d));
                    out.push_str("\n\n");
                }
            }
            if let Some(graph) = inputs.code_graph_summary {
                out.push_str("## Code Graph Summary\n\n");
                out.push_str(graph.trim());
                out.push_str("\n\n");
            }
        }
        AgentRole::TestWriter => {
            out.push_str("# Test Writer Packet\n\n");
            if let Some(spec) = inputs.spec_md {
                out.push_str("## Spec\n\n");
                out.push_str(spec.trim());
                out.push_str("\n\n");
            }
            if let Some(card) = inputs.task_card {
                let json = serde_json::to_string_pretty(card)
                    .map_err(|e| format!("Failed to serialize task card: {e}"))?;
                out.push_str("## Task Card\n\n```json\n");
                out.push_str(&json);
                out.push_str("\n```\n\n");
            }
            if let Some(ifaces) = inputs.relevant_interfaces {
                out.push_str("## Relevant Interfaces\n\n");
                out.push_str(ifaces.trim());
                out.push_str("\n\n");
            }
        }
        AgentRole::Implementer => {
            out.push_str("# Implementer Packet\n\n");
            if let Some(card) = inputs.task_card {
                let json = serde_json::to_string_pretty(card)
                    .map_err(|e| format!("Failed to serialize task card: {e}"))?;
                out.push_str("## Task Card\n\n```json\n");
                out.push_str(&json);
                out.push_str("\n```\n\n");
            }
            if let Some(ctx) = inputs.context_packet {
                out.push_str("## Context Packet\n\n");
                out.push_str(ctx.trim());
                out.push_str("\n\n");
            }
            if let Some(tests) = inputs.tests_readonly {
                out.push_str("## Tests (read-only)\n\n");
                out.push_str(tests.trim());
                out.push_str("\n\n");
            }
        }
        AgentRole::PlannerStuck => {
            out.push_str("# Planner Stuck Packet\n\n");
            if let Some(spec) = inputs.spec_md {
                out.push_str("## Spec\n\n");
                out.push_str(spec.trim());
                out.push_str("\n\n");
            }
            if let Some(card) = inputs.task_card {
                let json = serde_json::to_string_pretty(card)
                    .map_err(|e| format!("Failed to serialize task card: {e}"))?;
                out.push_str("## Task Card\n\n```json\n");
                out.push_str(&json);
                out.push_str("\n```\n\n");
            }
            if let Some(receipt) = inputs.failure_receipt {
                out.push_str("## Failure Receipt\n\n");
                out.push_str(receipt.trim());
                out.push_str("\n\n");
            }
            if let Some(diff) = inputs.relevant_diff {
                out.push_str("## Relevant Diff\n\n");
                out.push_str(diff.trim());
                out.push_str("\n\n");
            }
        }
    }

    Ok(redact::redact_secrets(out.trim_end(), extra_secrets) + "\n")
}

// --- init ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitFolderReport {
    pub repo_root: String,
    pub created: Vec<String>,
    pub skipped: Vec<String>,
    pub gitignore_updated: bool,
}

fn default_readme_content() -> &'static str {
    "# .autobots/\n\n\
This folder holds durable project intent, decisions, commands, and access rules for autobots.\n\n\
- `project.json` — commands, issue label, models, pricing, and limits (committed).\n\
- `access.json` — hidden and read-only path globs (committed).\n\
- `knowledge/architecture.md` — modules and how they connect (max 8,000 chars).\n\
- `knowledge/decisions/0001-<slug>.md` — one decision per file (max 2,000 chars each).\n\
- `issues/<n>/` — committed spec and summary on each issue's PR branch.\n\
- `local/` — gitignored runtime state, lock, receipts, and logs.\n\n\
Only the controller writes here. Workers may not edit `.autobots/`.\n\
Never store API keys or tokens in this folder.\n"
}

fn default_architecture_content(head_sha: &str) -> String {
    let verified = if head_sha.is_empty() {
        "<commit hash>"
    } else {
        head_sha
    };
    format!(
        "---\ncovers: []\nverified_at: {verified}\n---\n\n# Architecture\n\nSummarize the main modules and how they connect.\n"
    )
}

fn ensure_gitignore_entry(repo_root: &Path) -> Result<bool, String> {
    let path = repo_root.join(".gitignore");
    let existing = if path.exists() {
        fs::read_to_string(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?
    } else {
        String::new()
    };

    let already_present = existing.lines().any(|l| {
        let t = l.trim();
        t == ".autobots/local/" || t == ".autobots/local" || t == "/.autobots/local/"
    });
    if already_present {
        return Ok(false);
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(GITIGNORE_ENTRY);
    updated.push('\n');
    fs::write(&path, updated).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(true)
}

fn write_if_missing(
    repo_root: &Path,
    rel: &str,
    content: &str,
    created: &mut Vec<String>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let full = repo_root.join(rel);
    if full.exists() {
        skipped.push(rel.replace('\\', "/"));
        return Ok(());
    }
    write_redacted_atomic(&full, content, &[])?;
    created.push(rel.replace('\\', "/"));
    Ok(())
}

/// Create the initial `.autobots/` layout and `.gitignore` entry without overwriting existing files.
pub fn init_folder(repo_root: &Path) -> Result<InitFolderReport, String> {
    if !repo_root.is_dir() {
        return Err(format!(
            "Repository directory does not exist: {}",
            repo_root.display()
        ));
    }

    let mut created = Vec::new();
    let mut skipped = Vec::new();

    for dir in [
        decisions_dir(repo_root),
        issues_dir(repo_root),
        local_dir(repo_root),
    ] {
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create directory {}: {e}", dir.display()))?;
    }

    let head_sha = git::git_cmd(Path::new("git"), repo_root, &["rev-parse", "HEAD"])
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default();

    let project_json = serde_json::to_string_pretty(&ProjectConfig::default())
        .map_err(|e| format!("Failed to serialize default project.json: {e}"))?
        + "\n";
    let access_json = serde_json::to_string_pretty(&AccessConfig::default())
        .map_err(|e| format!("Failed to serialize default access.json: {e}"))?
        + "\n";

    write_if_missing(
        repo_root,
        ".autobots/README.md",
        default_readme_content(),
        &mut created,
        &mut skipped,
    )?;
    write_if_missing(
        repo_root,
        ".autobots/project.json",
        &project_json,
        &mut created,
        &mut skipped,
    )?;
    write_if_missing(
        repo_root,
        ".autobots/access.json",
        &access_json,
        &mut created,
        &mut skipped,
    )?;
    write_if_missing(
        repo_root,
        ".autobots/knowledge/architecture.md",
        &default_architecture_content(&head_sha),
        &mut created,
        &mut skipped,
    )?;

    let gitignore_updated = ensure_gitignore_entry(repo_root)?;

    Ok(InitFolderReport {
        repo_root: repo_root.to_string_lossy().to_string(),
        created,
        skipped,
        gitignore_updated,
    })
}

// --- check ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckIssue {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleKnowledgeEntry {
    pub path: String,
    pub reason: String,
    pub changed_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
    pub repo_root: String,
    pub ok: bool,
    pub errors: Vec<CheckIssue>,
    pub warnings: Vec<CheckIssue>,
    pub stale_knowledge: Vec<StaleKnowledgeEntry>,
}

fn check_no_secrets(path: &str, raw: &str, errors: &mut Vec<CheckIssue>) {
    if redact::redact_secrets(raw, &[]) != raw {
        errors.push(CheckIssue {
            path: path.to_string(),
            message: "Possible unredacted secret detected.".to_string(),
        });
    }
}

fn check_spec_dir(root: &Path, rel_prefix: &str, errors: &mut Vec<CheckIssue>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    for dir in dirs {
        let Some(issue_id) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let spec_path = dir.join("spec.md");
        if spec_path.is_file() {
            let rel = format!("{rel_prefix}/{issue_id}/spec.md");
            match fs::read_to_string(&spec_path) {
                Ok(raw) => {
                    let count = raw.chars().count();
                    if count > SPEC_MAX_CHARS {
                        errors.push(CheckIssue {
                            path: rel.clone(),
                            message: format!(
                                "File exceeds limit ({count} > {SPEC_MAX_CHARS} characters)."
                            ),
                        });
                    }
                    check_no_secrets(&rel, &raw, errors);
                }
                Err(e) => errors.push(CheckIssue {
                    path: rel,
                    message: format!("Failed to read file: {e}"),
                }),
            }
        }
    }
}

/// Validate `.autobots/` layout, JSON schemas, character limits, task cards,
/// `.gitignore` entry, secret hygiene, and knowledge staleness.
pub fn check_folder(repo_root: &Path) -> CheckReport {
    let git_exe = Path::new("git");
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut stale_knowledge = Vec::new();

    if !folder_dir(repo_root).is_dir() {
        errors.push(CheckIssue {
            path: ".autobots".to_string(),
            message: "Missing .autobots/ directory.".to_string(),
        });
        return CheckReport {
            repo_root: repo_root.to_string_lossy().to_string(),
            ok: false,
            errors,
            warnings,
            stale_knowledge,
        };
    }

    // 1. .gitignore must contain .autobots/local/
    let gi_path = repo_root.join(".gitignore");
    let gi_ok = fs::read_to_string(&gi_path)
        .map(|s| {
            s.lines().any(|l| {
                let t = l.trim();
                t == ".autobots/local/" || t == ".autobots/local" || t == "/.autobots/local/"
            })
        })
        .unwrap_or(false);
    if !gi_ok {
        errors.push(CheckIssue {
            path: ".gitignore".to_string(),
            message: format!("Missing required entry '{GITIGNORE_ENTRY}'."),
        });
    }

    // 2. project.json
    let proj_path = project_config_path(repo_root);
    if !proj_path.is_file() {
        errors.push(CheckIssue {
            path: ".autobots/project.json".to_string(),
            message: "Missing project.json.".to_string(),
        });
    } else {
        match fs::read_to_string(&proj_path) {
            Ok(raw) => {
                if let Err(e) = parse_project_config(&raw) {
                    errors.push(CheckIssue {
                        path: ".autobots/project.json".to_string(),
                        message: e,
                    });
                }
                check_no_secrets(".autobots/project.json", &raw, &mut errors);
            }
            Err(e) => errors.push(CheckIssue {
                path: ".autobots/project.json".to_string(),
                message: format!("Failed to read file: {e}"),
            }),
        }
    }

    // 3. access.json
    let acc_path = access_config_path(repo_root);
    if !acc_path.is_file() {
        errors.push(CheckIssue {
            path: ".autobots/access.json".to_string(),
            message: "Missing access.json.".to_string(),
        });
    } else {
        match fs::read_to_string(&acc_path) {
            Ok(raw) => {
                if let Err(e) = parse_access_config(&raw) {
                    errors.push(CheckIssue {
                        path: ".autobots/access.json".to_string(),
                        message: e,
                    });
                }
                check_no_secrets(".autobots/access.json", &raw, &mut errors);
            }
            Err(e) => errors.push(CheckIssue {
                path: ".autobots/access.json".to_string(),
                message: format!("Failed to read file: {e}"),
            }),
        }
    }

    // 4. knowledge/architecture.md
    let arch_path = architecture_path(repo_root);
    if arch_path.is_file() {
        let rel = ".autobots/knowledge/architecture.md";
        match fs::read_to_string(&arch_path) {
            Ok(raw) => {
                let count = raw.chars().count();
                if count > ARCHITECTURE_MAX_CHARS {
                    errors.push(CheckIssue {
                        path: rel.to_string(),
                        message: format!(
                            "File exceeds limit ({count} > {ARCHITECTURE_MAX_CHARS} characters)."
                        ),
                    });
                }
                match parse_frontmatter(&raw) {
                    Ok((fm, _)) => {
                        if let KnowledgeStaleness::Stale {
                            changed_paths,
                            reason,
                        } = check_knowledge_staleness(git_exe, repo_root, &fm)
                        {
                            warnings.push(CheckIssue {
                                path: rel.to_string(),
                                message: format!("Stale knowledge: {reason}"),
                            });
                            stale_knowledge.push(StaleKnowledgeEntry {
                                path: rel.to_string(),
                                reason,
                                changed_paths,
                            });
                        }
                    }
                    Err(e) => errors.push(CheckIssue {
                        path: rel.to_string(),
                        message: e,
                    }),
                }
                check_no_secrets(rel, &raw, &mut errors);
            }
            Err(e) => errors.push(CheckIssue {
                path: rel.to_string(),
                message: format!("Failed to read file: {e}"),
            }),
        }
    }

    // 5. knowledge/decisions/*.md
    let dec_dir = decisions_dir(repo_root);
    if dec_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&dec_dir) {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| s.eq_ignore_ascii_case("md"))
                })
                .collect();
            paths.sort();

            for path in paths {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                let rel = format!(".autobots/knowledge/decisions/{name}");
                match fs::read_to_string(&path) {
                    Ok(raw) => {
                        let count = raw.chars().count();
                        if count > DECISION_MAX_CHARS {
                            errors.push(CheckIssue {
                                path: rel.clone(),
                                message: format!(
                                    "File exceeds limit ({count} > {DECISION_MAX_CHARS} characters)."
                                ),
                            });
                        }
                        match parse_frontmatter(&raw) {
                            Ok((fm, _)) => {
                                let superseded = fm
                                    .superseded_by
                                    .as_deref()
                                    .is_some_and(|s| !s.trim().is_empty());
                                if !superseded {
                                    if let KnowledgeStaleness::Stale {
                                        changed_paths,
                                        reason,
                                    } = check_knowledge_staleness(git_exe, repo_root, &fm)
                                    {
                                        warnings.push(CheckIssue {
                                            path: rel.clone(),
                                            message: format!("Stale knowledge: {reason}"),
                                        });
                                        stale_knowledge.push(StaleKnowledgeEntry {
                                            path: rel.clone(),
                                            reason,
                                            changed_paths,
                                        });
                                    }
                                }
                            }
                            Err(e) => errors.push(CheckIssue {
                                path: rel.clone(),
                                message: e,
                            }),
                        }
                        check_no_secrets(&rel, &raw, &mut errors);
                    }
                    Err(e) => errors.push(CheckIssue {
                        path: rel,
                        message: format!("Failed to read file: {e}"),
                    }),
                }
            }
        }
    }

    // 6. Committed issue specs
    check_spec_dir(&issues_dir(repo_root), ".autobots/issues", &mut errors);

    // 7. Local issue specs, states, and task cards
    let local_root = local_issues_dir(repo_root);
    check_spec_dir(&local_root, ".autobots/local/issues", &mut errors);
    if local_root.is_dir() {
        if let Ok(entries) = fs::read_dir(&local_root) {
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();

            for dir in dirs {
                let Some(issue_id) = dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let state_path = dir.join("state.json");
                if state_path.is_file() {
                    let rel = format!(".autobots/local/issues/{issue_id}/state.json");
                    match fs::read_to_string(&state_path) {
                        Ok(raw) => {
                            if let Err(e) = serde_json::from_str::<IssueState>(&raw) {
                                errors.push(CheckIssue {
                                    path: rel.clone(),
                                    message: format!("Invalid state.json: {e}"),
                                });
                            }
                            check_no_secrets(&rel, &raw, &mut errors);
                        }
                        Err(e) => errors.push(CheckIssue {
                            path: rel,
                            message: format!("Failed to read file: {e}"),
                        }),
                    }
                }
                let tasks_dir = dir.join("tasks");
                if tasks_dir.is_dir() {
                    if let Ok(tentries) = fs::read_dir(&tasks_dir) {
                        let mut tpaths: Vec<PathBuf> = tentries
                            .filter_map(|e| e.ok().map(|x| x.path()))
                            .filter(|p| {
                                p.is_file()
                                    && p.extension()
                                        .and_then(|s| s.to_str())
                                        .is_some_and(|s| s.eq_ignore_ascii_case("json"))
                            })
                            .collect();
                        tpaths.sort();
                        for tp in tpaths {
                            let name = tp.file_name().and_then(|s| s.to_str()).unwrap_or_default();
                            let rel = format!(".autobots/local/issues/{issue_id}/tasks/{name}");
                            if let Err(e) = task_card::load_task_card(&tp) {
                                errors.push(CheckIssue {
                                    path: rel.clone(),
                                    message: e,
                                });
                            }
                            if let Ok(raw) = fs::read_to_string(&tp) {
                                check_no_secrets(&rel, &raw, &mut errors);
                            }
                        }
                    }
                }
            }
        }
    }

    let ok = errors.is_empty();
    CheckReport {
        repo_root: repo_root.to_string_lossy().to_string(),
        ok,
        errors,
        warnings,
        stale_knowledge,
    }
}

pub fn print_check_report(report: &CheckReport) {
    if report.ok && report.warnings.is_empty() {
        println!(
            "OK: {} is valid.",
            folder_dir(Path::new(&report.repo_root)).display()
        );
        return;
    }
    for err in &report.errors {
        println!("ERROR {}: {}", err.path, err.message);
    }
    for warn in &report.warnings {
        println!("WARN  {}: {}", warn.path, warn.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_repo(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-folder-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let git_exe = Path::new("git");
        assert!(
            git::git_cmd(git_exe, &dir, &["init", "-b", "main"])
                .unwrap()
                .success
        );
        let _ = git::git_cmd(git_exe, &dir, &["config", "user.name", "Test"]);
        let _ = git::git_cmd(git_exe, &dir, &["config", "user.email", "test@local"]);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/runner.rs"), "pub fn run() {}\n").unwrap();
        assert!(git::git_cmd(git_exe, &dir, &["add", "-A"]).unwrap().success);
        assert!(
            git::git_cmd(git_exe, &dir, &["commit", "-m", "initial"])
                .unwrap()
                .success
        );
        dir
    }

    fn head_sha(repo: &Path) -> String {
        git::git_cmd(Path::new("git"), repo, &["rev-parse", "HEAD"])
            .unwrap()
            .stdout
            .trim()
            .to_string()
    }

    #[test]
    fn init_creates_layout_and_gitignore_without_overwriting() {
        let repo = make_temp_repo("init");
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();

        let first = init_folder(&repo).unwrap();
        assert!(first.gitignore_updated);
        assert!(first.created.contains(&".autobots/README.md".to_string()));
        assert!(first
            .created
            .contains(&".autobots/project.json".to_string()));
        assert!(first.created.contains(&".autobots/access.json".to_string()));
        assert!(first
            .created
            .contains(&".autobots/knowledge/architecture.md".to_string()));
        assert!(decisions_dir(&repo).is_dir());
        assert!(issues_dir(&repo).is_dir());
        assert!(local_dir(&repo).is_dir());

        let gi = fs::read_to_string(repo.join(".gitignore")).unwrap();
        assert!(gi.contains("target/"));
        assert!(gi.contains(".autobots/local/"));

        // Customize project.json and re-run init: must not overwrite or duplicate gitignore entry.
        let custom = "{\"custom\": true}\n";
        fs::write(project_config_path(&repo), custom).unwrap();
        let second = init_folder(&repo).unwrap();
        assert!(!second.gitignore_updated);
        assert!(second.created.is_empty());
        assert!(second
            .skipped
            .contains(&".autobots/project.json".to_string()));
        assert_eq!(
            fs::read_to_string(project_config_path(&repo)).unwrap(),
            custom
        );
        let gi2 = fs::read_to_string(repo.join(".gitignore")).unwrap();
        assert_eq!(gi2.matches(".autobots/local/").count(), 1);

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn check_reports_invalid_json_oversized_files_and_stale_knowledge() {
        let repo = make_temp_repo("check");
        init_folder(&repo).unwrap();
        let sha = head_sha(&repo);

        // Fresh repo passes check cleanly.
        let clean = check_folder(&repo);
        assert!(clean.ok, "expected ok, got errors: {:?}", clean.errors);
        assert!(clean.stale_knowledge.is_empty());

        // Write invalid project.json.
        fs::write(project_config_path(&repo), "{not json").unwrap();

        // Write oversized architecture.md and decision file.
        let big_arch = format!(
            "---\ncovers: [\"src/runner.rs\"]\nverified_at: {sha}\n---\n{}",
            "a".repeat(8_005)
        );
        fs::write(architecture_path(&repo), big_arch).unwrap();

        let big_dec = format!(
            "---\ncovers: [\"src/runner.rs\"]\nverified_at: {sha}\n---\n{}",
            "d".repeat(2_005)
        );
        fs::write(decisions_dir(&repo).join("0001-big.md"), big_dec).unwrap();

        // Change covered file and commit so knowledge becomes stale.
        fs::write(repo.join("src/runner.rs"), "pub fn run() { let _ = 1; }\n").unwrap();
        assert!(
            git::git_cmd(Path::new("git"), &repo, &["add", "src/runner.rs"])
                .unwrap()
                .success
        );
        assert!(
            git::git_cmd(Path::new("git"), &repo, &["commit", "-m", "change runner"])
                .unwrap()
                .success
        );

        let report = check_folder(&repo);
        assert!(!report.ok);
        assert!(report
            .errors
            .iter()
            .any(|e| e.path == ".autobots/project.json"));
        assert!(report
            .errors
            .iter()
            .any(|e| e.path == ".autobots/knowledge/architecture.md"
                && e.message.contains("exceeds limit")));
        assert!(report
            .errors
            .iter()
            .any(|e| e.path.ends_with("0001-big.md") && e.message.contains("exceeds limit")));
        assert!(report
            .stale_knowledge
            .iter()
            .any(|s| s.path == ".autobots/knowledge/architecture.md"
                && s.changed_paths.contains(&"src/runner.rs".to_string())));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn access_globs_and_base_commit_loading() {
        let repo = make_temp_repo("access");
        init_folder(&repo).unwrap();
        assert!(
            git::git_cmd(
                Path::new("git"),
                &repo,
                &[
                    "add",
                    ".gitignore",
                    ".autobots/README.md",
                    ".autobots/project.json",
                    ".autobots/access.json",
                    ".autobots/knowledge"
                ]
            )
            .unwrap()
            .success
        );
        assert!(
            git::git_cmd(Path::new("git"), &repo, &["commit", "-m", "add autobots"])
                .unwrap()
                .success
        );
        let base_sha = head_sha(&repo);

        // Tamper with working tree access.json; reading from base_sha must ignore edits.
        fs::write(
            access_config_path(&repo),
            "{\"hidden\": [], \"readonly\": []}\n",
        )
        .unwrap();
        let access = load_access_config_from_commit(Path::new("git"), &repo, &base_sha)
            .unwrap()
            .unwrap();
        assert!(access.is_hidden("target/debug/app.exe"));
        assert!(access.is_hidden("vendor/foo/bar.rs"));
        assert!(access.is_hidden("certs/server.pem"));
        assert!(access.is_hidden("root.pem"));
        assert!(access.is_hidden(".env"));
        assert!(access.is_hidden(".env.local"));
        assert!(!access.is_hidden("src/runner.rs"));
        assert!(access.is_readonly("Cargo.lock"));
        assert!(access.is_readonly("migrations/0001_init.sql"));
        assert!(access.is_readonly(".autobots/project.json"));
        assert!(!access.is_readonly("src/runner.rs"));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn runtime_state_recovery_lock_and_clean_checkout() {
        let repo = make_temp_repo("runtime");
        init_folder(&repo).unwrap();
        assert!(
            git::git_cmd(
                Path::new("git"),
                &repo,
                &[
                    "add",
                    ".gitignore",
                    ".autobots/README.md",
                    ".autobots/project.json",
                    ".autobots/access.json",
                    ".autobots/knowledge"
                ]
            )
            .unwrap()
            .success
        );
        assert!(
            git::git_cmd(
                Path::new("git"),
                &repo,
                &["commit", "-m", "commit autobots"]
            )
            .unwrap()
            .success
        );

        let lock = acquire_lock(&repo).unwrap();
        assert!(acquire_lock(&repo).is_err(), "second live lock must fail");

        let mut state = IssueState::new(IssueStatus::Running);
        state
            .tasks
            .insert("01-done".to_string(), TaskStatus::Passed);
        state
            .tasks
            .insert("02-inflight".to_string(), TaskStatus::Running);
        state
            .tasks
            .insert("03-waiting".to_string(), TaskStatus::Pending);
        save_issue_state(&repo, "142", &state, &[]).unwrap();

        append_issue_event(
            &repo,
            "142",
            &serde_json::json!({"event": "start", "token": "sk-1234567890abcdefghij"}),
            &[],
        )
        .unwrap();

        // Reload and recover: passed stays passed, running resets to pending.
        let mut loaded = load_issue_state(&repo, "142").unwrap();
        let reset = recover_interrupted_tasks(&mut loaded);
        assert_eq!(reset, vec!["02-inflight".to_string()]);
        assert_eq!(loaded.tasks.get("01-done"), Some(&TaskStatus::Passed));
        assert_eq!(loaded.tasks.get("02-inflight"), Some(&TaskStatus::Pending));
        assert_eq!(loaded.tasks.get("03-waiting"), Some(&TaskStatus::Pending));

        // Events file redacted the token.
        let events = fs::read_to_string(issue_events_path(&repo, "142")).unwrap();
        assert!(!events.contains("sk-1234567890abcdefghij"));
        assert!(events.contains("[REDACTED]"));

        // Checkout remains completely clean because local/ is gitignored.
        let status = git::git_cmd(Path::new("git"), &repo, &["status", "--porcelain"]).unwrap();
        assert!(
            status.stdout.trim().is_empty(),
            "dirty checkout: {}",
            status.stdout
        );

        drop(lock);
        assert!(!lock_path(&repo).exists());
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn merged_issues_and_superseded_decisions_are_excluded_from_packets() {
        let repo = make_temp_repo("packets");
        init_folder(&repo).unwrap();

        let mut merged = IssueState::new(IssueStatus::Merged);
        merged.reason = Some("merged PR".to_string());
        save_issue_state(&repo, "100", &merged, &[]).unwrap();

        let open = IssueState::new(IssueStatus::Planning);
        save_issue_state(&repo, "101", &open, &[]).unwrap();

        let unmerged = load_unmerged_issues(&repo).unwrap();
        assert_eq!(unmerged.len(), 1);
        assert_eq!(unmerged[0].0, "101");

        let merged_err = build_role_packet(
            AgentRole::Planner,
            &PacketInputs {
                issue_state: Some(&merged),
                issue_snapshot: Some("old issue"),
                ..PacketInputs::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(merged_err.contains("merged"));

        let active_dec = KnowledgeFile {
            path: ".autobots/knowledge/decisions/0002-new.md".to_string(),
            frontmatter: KnowledgeFrontmatter::default(),
            body: "Use JSON".to_string(),
            char_count: 8,
            staleness: KnowledgeStaleness::Stale {
                changed_paths: vec!["src/runner.rs".to_string()],
                reason: "changed".to_string(),
            },
        };
        let old_dec = KnowledgeFile {
            path: ".autobots/knowledge/decisions/0001-old.md".to_string(),
            frontmatter: KnowledgeFrontmatter {
                superseded_by: Some("0002".to_string()),
                ..KnowledgeFrontmatter::default()
            },
            body: "Use YAML".to_string(),
            char_count: 8,
            staleness: KnowledgeStaleness::Fresh,
        };
        let decs = vec![old_dec, active_dec];
        let packet = build_role_packet(
            AgentRole::Planner,
            &PacketInputs {
                issue_state: Some(&open),
                issue_snapshot: Some("Issue with secret ghp_1234567890abcdef"),
                decisions: &decs,
                ..PacketInputs::default()
            },
            &[],
        )
        .unwrap();
        assert!(packet.contains("Use JSON"));
        assert!(packet.contains("[STALE]"));
        assert!(packet.contains("Code wins over this file."));
        assert!(!packet.contains("Use YAML"));
        assert!(!packet.contains("ghp_1234567890abcdef"));
        assert!(packet.contains("[REDACTED]"));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn stale_lock_from_dead_pid_is_recovered() {
        let repo = make_temp_repo("stale-lock");
        fs::create_dir_all(local_dir(&repo)).unwrap();
        let fake_lock = serde_json::json!({
            "pid": 999999u32,
            "started_at": "2026-01-01T00:00:00Z"
        });
        fs::write(lock_path(&repo), fake_lock.to_string()).unwrap();

        let lock = acquire_lock(&repo).unwrap();
        drop(lock);
        assert!(!lock_path(&repo).exists());
        let _ = fs::remove_dir_all(&repo);
    }
}
