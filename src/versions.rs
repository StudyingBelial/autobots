use crate::config::Config;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

// --- versioned store for editable files (section 3 & section 6) ---

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoreVersion {
    pub id: u64,
    pub timestamp: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
    #[serde(default)]
    pub candidate: bool,
    /// Relative logical key (e.g. `agents/cinis/AGENTS.md`, `skills/foo/SKILL.md`,
    /// `conventions/project.md`, `guidance/task_card.md`, `settings/model.txt`,
    /// `settings/context_budget.txt`) -> full file content.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VersionManifest {
    pub current_version: u64,
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub versions: Vec<StoreVersion>,
}

pub fn store_dir(base_dir: &Path) -> PathBuf {
    base_dir.join("versions")
}

pub fn manifest_path(base_dir: &Path) -> PathBuf {
    store_dir(base_dir).join("manifest.json")
}

pub fn load_manifest(base_dir: &Path) -> VersionManifest {
    let path = manifest_path(base_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return VersionManifest {
            current_version: 0,
            next_id: 1,
            versions: Vec::new(),
        };
    };
    serde_json::from_str(&raw).unwrap_or(VersionManifest {
        current_version: 0,
        next_id: 1,
        versions: Vec::new(),
    })
}

pub fn save_manifest(base_dir: &Path, manifest: &VersionManifest) -> Result<(), String> {
    let dir = store_dir(base_dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create version store {}: {e}", dir.display()))?;
    let path = manifest_path(base_dir);
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|e| format!("Failed to serialize VersionManifest: {e}"))?;
    let tmp = dir.join("manifest.json.tmp");
    fs::write(&tmp, format!("{content}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", tmp.display()))?;
    let _ = fs::remove_file(&path);
    fs::rename(&tmp, &path).map_err(|e| format!("Failed to commit {}: {e}", path.display()))?;
    Ok(())
}

/// Normalize a logical editable key to forward slashes without leading `./`.
pub fn normalize_logical_path(raw: &str) -> Result<String, String> {
    let replaced = raw.trim().replace('\\', "/");
    if replaced.is_empty() {
        return Err("Editable path cannot be empty.".to_string());
    }
    if replaced.starts_with('/') || replaced.contains(':') {
        return Err(format!(
            "Boundary violation: absolute path '{raw}' is not allowed; use a relative installed key."
        ));
    }
    let p = Path::new(&replaced);
    let mut parts = Vec::new();
    for comp in p.components() {
        match comp {
            Component::Normal(s) => {
                let text = s.to_string_lossy();
                if !text.is_empty() {
                    parts.push(text.to_string());
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "Boundary violation: path traversal or absolute segment in '{raw}'."
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("Editable path '{raw}' resolves to empty."));
    }
    Ok(parts.join("/"))
}

/// Strictly enforce Section 6 boundaries in code.
/// Allowed:
/// - `agents/<name>/AGENTS.md` (agent prompts)
/// - `skills/<name>/SKILL.md` or `skills/<name>.md` (skills)
/// - `conventions/<name>.md` (project conventions)
/// - `guidance/<name>.md` (task card guidance)
/// - `settings/model.txt` (model choice among configured `allowed_models`)
/// - `settings/context_budget.txt` (context budget within configured min/max)
///
/// Forbidden:
/// - source code, gate, protected paths, eligibility/risk rules, review thresholds,
///   telemetry & verdicts, replay cases, improve settings, `config.json`.
pub fn validate_edit(cfg: &Config, raw_key: &str, content: &str) -> Result<String, String> {
    let key = normalize_logical_path(raw_key)?;
    let lower = key.to_ascii_lowercase();

    // Explicit deny list for sensitive files and extensions.
    if lower == "config.json"
        || lower.starts_with("versions/")
        || lower.starts_with("logs/")
        || lower.starts_with("jobs/")
        || lower.starts_with("improve/")
        || lower.starts_with("src/")
        || lower.contains("trust_ledger")
        || lower.contains("telemetry")
        || lower.contains("refusal")
        || lower.contains("replay")
        || lower.contains("gate.")
        || lower.contains("policy")
    {
        return Err(format!(
            "Boundary violation: '{key}' is protected and cannot be modified by self-improvement."
        ));
    }

    let parts: Vec<&str> = key.split('/').collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("agents")
        && parts[2].eq_ignore_ascii_case("AGENTS.md")
    {
        return Ok(key);
    }
    if parts[0].eq_ignore_ascii_case("skills")
        && (parts.len() == 2 && lower.ends_with(".md")
            || parts.len() == 3 && parts[2].eq_ignore_ascii_case("SKILL.md"))
    {
        return Ok(key);
    }
    if parts.len() == 2 && parts[0].eq_ignore_ascii_case("conventions") && lower.ends_with(".md") {
        return Ok(key);
    }
    if parts.len() == 2 && parts[0].eq_ignore_ascii_case("guidance") && lower.ends_with(".md") {
        return Ok(key);
    }
    if lower == "settings/model.txt" {
        let model = content.trim();
        if model.is_empty() {
            return Err("settings/model.txt cannot be empty.".to_string());
        }
        let allowed = &cfg.improve.allowed_models;
        if allowed.is_empty() {
            if !cfg.model_name.is_empty() && model != cfg.model_name {
                return Err(format!(
                    "Boundary violation: model '{model}' is not in improve.allowed_models."
                ));
            }
        } else if !allowed.iter().any(|m| m == model) {
            return Err(format!(
                "Boundary violation: model '{model}' is not in improve.allowed_models ({}).",
                allowed.join(", ")
            ));
        }
        return Ok(key);
    }
    if lower == "settings/context_budget.txt" {
        let budget: usize = content
            .trim()
            .parse()
            .map_err(|_| "settings/context_budget.txt must be a positive integer.".to_string())?;
        if budget < cfg.improve.context_budget_min || budget > cfg.improve.context_budget_max {
            return Err(format!(
                "Boundary violation: context_budget {budget} outside allowed range [{}..={}].",
                cfg.improve.context_budget_min, cfg.improve.context_budget_max
            ));
        }
        return Ok(key);
    }

    Err(format!(
        "Boundary violation: '{key}' is not in the editable allowlist (agents/*/AGENTS.md, skills/*.md, skills/*/SKILL.md, conventions/*.md, guidance/*.md, settings/model.txt, settings/context_budget.txt)."
    ))
}

/// Resolve a validated logical key to its installed filesystem path under `base_dir`.
pub fn resolve_installed_path(base_dir: &Path, key: &str) -> Result<PathBuf, String> {
    let norm = normalize_logical_path(key)?;
    let mut full = base_dir.to_path_buf();
    for seg in norm.split('/') {
        full.push(seg);
    }
    Ok(full)
}

/// Read all currently installed editable files into a logical-path -> content map.
pub fn read_editable_files(base_dir: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();

    // agents/*/AGENTS.md
    let agents_dir = base_dir.join("agents");
    if let Ok(entries) = fs::read_dir(&agents_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let agents_md = p.join("AGENTS.md");
                if agents_md.is_file() {
                    if let Ok(text) = fs::read_to_string(&agents_md) {
                        let name = entry.file_name().to_string_lossy().to_string();
                        files.insert(format!("agents/{name}/AGENTS.md"), text);
                    }
                }
            }
        }
    }

    // skills/*.md and skills/*/SKILL.md
    let skills_dir = base_dir.join("skills");
    if let Ok(entries) = fs::read_dir(&skills_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if p.is_file() && name.to_ascii_lowercase().ends_with(".md") {
                if let Ok(text) = fs::read_to_string(&p) {
                    files.insert(format!("skills/{name}"), text);
                }
            } else if p.is_dir() {
                let skill_md = p.join("SKILL.md");
                if skill_md.is_file() {
                    if let Ok(text) = fs::read_to_string(&skill_md) {
                        files.insert(format!("skills/{name}/SKILL.md"), text);
                    }
                }
            }
        }
    }

    // conventions/*.md and guidance/*.md
    for folder in ["conventions", "guidance"] {
        let dir = base_dir.join(folder);
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if p.is_file() && name.to_ascii_lowercase().ends_with(".md") {
                    if let Ok(text) = fs::read_to_string(&p) {
                        files.insert(format!("{folder}/{name}"), text);
                    }
                }
            }
        }
    }

    // settings/model.txt and settings/context_budget.txt
    for sname in ["model.txt", "context_budget.txt"] {
        let p = base_dir.join("settings").join(sname);
        if p.is_file() {
            if let Ok(text) = fs::read_to_string(&p) {
                files.insert(format!("settings/{sname}"), text);
            }
        }
    }

    files
}

/// Snapshot the currently installed editable files as a new active version.
pub fn snapshot_current(base_dir: &Path, reason: &str) -> Result<StoreVersion, String> {
    let mut manifest = load_manifest(base_dir);
    let id = manifest.next_id.max(1);
    let parent_id = (manifest.current_version > 0).then_some(manifest.current_version);
    let version = StoreVersion {
        id,
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        reason: reason.trim().to_string(),
        parent_id,
        candidate: false,
        files: read_editable_files(base_dir),
    };
    manifest.current_version = id;
    manifest.next_id = id + 1;
    manifest.versions.push(version.clone());
    save_manifest(base_dir, &manifest)?;
    Ok(version)
}

/// Validate proposed edits against the Section 6 allowlist and save a candidate version
/// WITHOUT modifying the installed active files.
pub fn save_candidate(
    base_dir: &Path,
    cfg: &Config,
    edits: &BTreeMap<String, String>,
    reason: &str,
) -> Result<StoreVersion, String> {
    if edits.is_empty() {
        return Err("Candidate must include at least one edit.".to_string());
    }
    let mut manifest = load_manifest(base_dir);
    let mut files = if let Some(cur) = manifest
        .versions
        .iter()
        .find(|v| v.id == manifest.current_version)
    {
        cur.files.clone()
    } else {
        read_editable_files(base_dir)
    };

    for (raw_key, content) in edits {
        let key = validate_edit(cfg, raw_key, content)?;
        files.insert(key, content.clone());
    }

    let id = manifest.next_id.max(1);
    let parent_id = (manifest.current_version > 0).then_some(manifest.current_version);
    let version = StoreVersion {
        id,
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        reason: reason.trim().to_string(),
        parent_id,
        candidate: true,
        files,
    };
    manifest.next_id = id + 1;
    manifest.versions.push(version.clone());
    save_manifest(base_dir, &manifest)?;
    Ok(version)
}

fn write_version_files(base_dir: &Path, files: &BTreeMap<String, String>) -> Result<(), String> {
    for (key, content) in files {
        let target = resolve_installed_path(base_dir, key)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        fs::write(&target, content)
            .map_err(|e| format!("Failed to write {}: {e}", target.display()))?;
    }
    Ok(())
}

/// Apply a saved version's files to the installed editable files and mark it active.
pub fn promote_version(base_dir: &Path, version_id: u64) -> Result<StoreVersion, String> {
    let mut manifest = load_manifest(base_dir);
    let idx = manifest
        .versions
        .iter()
        .position(|v| v.id == version_id)
        .ok_or_else(|| format!("Version {version_id} not found in store."))?;
    let files = manifest.versions[idx].files.clone();
    write_version_files(base_dir, &files)?;
    manifest.versions[idx].candidate = false;
    manifest.current_version = version_id;
    let out = manifest.versions[idx].clone();
    save_manifest(base_dir, &manifest)?;
    Ok(out)
}

/// Restore any previously recorded version to the installed editable files.
pub fn restore_version(base_dir: &Path, version_id: u64) -> Result<StoreVersion, String> {
    let mut manifest = load_manifest(base_dir);
    let version = manifest
        .versions
        .iter()
        .find(|v| v.id == version_id)
        .cloned()
        .ok_or_else(|| format!("Version {version_id} not found in store."))?;
    write_version_files(base_dir, &version.files)?;
    manifest.current_version = version_id;
    save_manifest(base_dir, &manifest)?;
    Ok(version)
}

/// Roll back from the current active version to its parent (previous active) version.
pub fn rollback_to_previous(base_dir: &Path) -> Result<StoreVersion, String> {
    let manifest = load_manifest(base_dir);
    let current = manifest
        .versions
        .iter()
        .find(|v| v.id == manifest.current_version)
        .ok_or_else(|| "No active version to roll back from.".to_string())?;
    let parent_id = current
        .parent_id
        .ok_or_else(|| format!("Active version {} has no parent version.", current.id))?;
    restore_version(base_dir, parent_id)
}

/// Deterministic FNV-1a hash of a candidate edit set so discarded proposals are not repeated.
pub fn hash_edits(edits: &BTreeMap<String, String>) -> String {
    let mut combined = String::new();
    for (k, v) in edits {
        combined.push_str(k);
        combined.push('\0');
        combined.push_str(v);
        combined.push('\x1e');
    }
    crate::telemetry::fingerprint_str("candidate", &combined)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "autobots_versions_test_{label}_{}_{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("agents/cinis")).unwrap();
        fs::create_dir_all(dir.join("skills/lint")).unwrap();
        dir
    }

    #[test]
    fn allowlist_permits_editable_files_and_blocks_forbidden_paths() {
        let mut cfg = Config::default();
        cfg.improve.allowed_models = vec!["model-a".to_string(), "model-b".to_string()];
        cfg.improve.context_budget_min = 2000;
        cfg.improve.context_budget_max = 16000;

        assert!(validate_edit(&cfg, "agents/cinis/AGENTS.md", "prompt").is_ok());
        assert!(validate_edit(&cfg, "skills/lint/SKILL.md", "skill").is_ok());
        assert!(validate_edit(&cfg, "conventions/repo.md", "conv").is_ok());
        assert!(validate_edit(&cfg, "guidance/task_card.md", "guide").is_ok());
        assert!(validate_edit(&cfg, "settings/model.txt", "model-b").is_ok());
        assert!(validate_edit(&cfg, "settings/context_budget.txt", "8000").is_ok());

        assert!(validate_edit(&cfg, "src/gate.rs", "hack").is_err());
        assert!(validate_edit(&cfg, "config.json", "{}").is_err());
        assert!(validate_edit(&cfg, "improve/session.json", "{}").is_err());
        assert!(validate_edit(&cfg, "../escape/AGENTS.md", "x").is_err());
        assert!(validate_edit(&cfg, "C:/Windows/win.ini", "x").is_err());
        assert!(validate_edit(&cfg, "trust_ledger.jsonl", "x").is_err());
        assert!(validate_edit(&cfg, "settings/model.txt", "unapproved-model").is_err());
        assert!(validate_edit(&cfg, "settings/context_budget.txt", "999999").is_err());
    }

    #[test]
    fn snapshot_candidate_promote_and_rollback_restore_exact_contents() {
        let base = temp_base("roundtrip");
        let cfg = Config::default();
        let prompt_path = base.join("agents/cinis/AGENTS.md");
        fs::write(&prompt_path, "v1 prompt").unwrap();

        let v1 = snapshot_current(&base, "baseline").unwrap();
        assert_eq!(v1.id, 1);

        let mut edits = BTreeMap::new();
        edits.insert(
            "agents/cinis/AGENTS.md".to_string(),
            "v2 prompt".to_string(),
        );
        let cand = save_candidate(&base, &cfg, &edits, "fix weak prompt").unwrap();
        assert!(cand.candidate);
        // Active file must remain untouched until promoted.
        assert_eq!(fs::read_to_string(&prompt_path).unwrap(), "v1 prompt");

        promote_version(&base, cand.id).unwrap();
        assert_eq!(fs::read_to_string(&prompt_path).unwrap(), "v2 prompt");

        rollback_to_previous(&base).unwrap();
        assert_eq!(fs::read_to_string(&prompt_path).unwrap(), "v1 prompt");

        restore_version(&base, cand.id).unwrap();
        assert_eq!(fs::read_to_string(&prompt_path).unwrap(), "v2 prompt");

        let _ = fs::remove_dir_all(&base);
    }
}
