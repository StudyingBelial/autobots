use crate::config::{normalize_stop_condition, DependencyMode};
use crate::task_card::{self, TaskCard};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

// --- manifest schema ---

#[derive(Debug, Clone, Deserialize)]
pub struct JobManifest {
    pub project_dir: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub handoff_dir: Option<String>,
    #[serde(default)]
    pub setup_cmd: Option<String>,
    #[serde(default)]
    pub test_cmd: Option<String>,
    #[serde(default)]
    pub task_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub stop_on: Option<Vec<String>>,
    #[serde(default)]
    pub continue_session: Option<bool>,
    #[serde(default)]
    pub dependency_mode: Option<DependencyMode>,
    pub execution_order: Vec<TaskSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskSpec {
    pub name: String,
    #[serde(default = "default_bounds")]
    pub write_bounds: Vec<String>,
    #[serde(default)]
    pub depends_on: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub test_cmd: Option<String>,
    #[serde(default, alias = "timeout_secs", alias = "timeout")]
    pub task_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub stop_on: Option<Vec<String>>,
    #[serde(default)]
    pub task_card: Option<TaskCard>,
}

fn default_bounds() -> Vec<String> {
    vec![".".to_string()]
}

#[derive(Debug, Clone)]
pub struct ValidatedTask {
    pub name: String,
    pub instructions_path: PathBuf,
    pub write_bounds: Vec<String>,
    pub depends_on: Option<String>,
    pub agent: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub test_cmd: Option<String>,
    pub task_timeout_secs: Option<u64>,
    pub max_retries: Option<u32>,
    pub stop_on: Option<Vec<String>>,
    pub task_card: Option<TaskCard>,
}

#[derive(Debug, Clone)]
pub struct LoadedJob {
    pub name: String,
    pub job_dir: PathBuf,
    pub project_dir: PathBuf,
    pub agent: Option<String>,
    pub base_branch: Option<String>,
    pub handoff_dir: Option<String>,
    pub setup_cmd: Option<String>,
    pub task_timeout_secs: Option<u64>,
    pub max_retries: Option<u32>,
    pub stop_on: Option<Vec<String>>,
    pub continue_session: Option<bool>,
    pub dependency_mode: Option<DependencyMode>,
    pub tasks: Vec<ValidatedTask>,
}

// --- validation ---

pub fn is_valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn is_pure_number(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_digit())
}

pub fn normalize_bound(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("write_bounds contains an empty path.".to_string());
    }
    if trimmed == "." {
        return Ok(".".to_string());
    }
    if trimmed.starts_with('/') || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':') {
        return Err(format!(
            "write_bounds entry must be relative to the repository root: {raw}"
        ));
    }
    let clean = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if clean.split('/').any(|part| part == "..") {
        return Err(format!("write_bounds entry cannot contain '..': {raw}"));
    }
    if clean.is_empty() {
        return Ok(".".to_string());
    }
    Ok(clean.to_string())
}

pub fn list_jobs(jobs_dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = fs::read_dir(jobs_dir) else {
        return names;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && p.join("job.json").is_file() {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names
}

pub fn resolve_job_dir(input: &str, jobs_dir: &Path) -> Result<PathBuf, String> {
    let cleaned = input.trim().trim_matches('"');
    if cleaned.is_empty() {
        return Err("Job name or path cannot be empty.".to_string());
    }
    let as_path = Path::new(cleaned);
    let candidate = if as_path.is_absolute() || cleaned.contains('/') || cleaned.contains('\\') {
        if as_path.is_file() {
            let file_name = as_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !file_name.eq_ignore_ascii_case("job.json") {
                return Err(format!(
                    "Expected a job directory or job.json file path, got: {}",
                    as_path.display()
                ));
            }
            as_path
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("Invalid job file path: {}", as_path.display()))?
        } else {
            as_path.to_path_buf()
        }
    } else {
        jobs_dir.join(cleaned)
    };
    if !candidate.is_dir() {
        return Err(format!(
            "Job directory does not exist: {}",
            candidate.display()
        ));
    }
    candidate.canonicalize().map_err(|e| {
        format!(
            "Failed to resolve job directory {}: {e}",
            candidate.display()
        )
    })
}

pub fn load_job(job_dir: &Path) -> Result<LoadedJob, String> {
    let name = job_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid job directory name: {}", job_dir.display()))?
        .to_string();

    if !is_valid_identifier(&name) {
        return Err(format!(
            "Invalid job folder name '{name}'. Use letters, numbers, dots, underscores, or hyphens."
        ));
    }

    let manifest_path = job_dir.join("job.json");
    if !manifest_path.is_file() {
        return Err(format!("Missing job.json in {}", job_dir.display()));
    }
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("Failed to read {}: {e}", manifest_path.display()))?;
    let manifest: JobManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid JSON in {}: {e}", manifest_path.display()))?;

    let project_raw = manifest.project_dir.trim();
    if project_raw.is_empty() {
        return Err("job.json field 'project_dir' cannot be empty.".to_string());
    }
    let project_path = PathBuf::from(project_raw);
    if !project_path.is_dir() {
        return Err(format!(
            "Project directory does not exist: {}",
            project_path.display()
        ));
    }
    let project_dir = project_path.canonicalize().map_err(|e| {
        format!(
            "Failed to resolve project_dir {}: {e}",
            project_path.display()
        )
    })?;

    if manifest.execution_order.is_empty() {
        return Err("job.json field 'execution_order' must contain at least one task.".to_string());
    }

    let job_test_cmd = manifest.test_cmd.filter(|s| !s.trim().is_empty());
    let job_stop_on = match manifest.stop_on {
        Some(list) => Some(validate_stop_on_list(&list, "job.json stop_on")?),
        None => None,
    };

    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    for spec in manifest.execution_order {
        let task_name = spec.name.trim().to_string();
        if !is_valid_identifier(&task_name) {
            return Err(format!(
                "Invalid task name '{task_name}'. Use letters, numbers, dots, underscores, or hyphens."
            ));
        }
        if is_pure_number(&task_name) {
            return Err(format!(
                "Task name '{task_name}' cannot be purely numeric. Use a descriptive task name."
            ));
        }
        if !seen.insert(task_name.clone()) {
            return Err(format!("Duplicate task in execution_order: {task_name}"));
        }

        if let Some(ref dep) = spec.depends_on {
            let dep_trimmed = dep.trim();
            if !dep_trimmed.is_empty()
                && !tasks.iter().any(|t: &ValidatedTask| t.name == dep_trimmed)
            {
                return Err(format!(
                    "Task '{task_name}' depends_on '{dep_trimmed}', which does not appear earlier in execution_order."
                ));
            }
        }

        let task_dir = job_dir.join(&task_name);
        if !task_dir.is_dir() {
            return Err(format!("Task directory missing: {}", task_dir.display()));
        }
        let instructions_path = task_dir.join("instructions.txt");
        if !instructions_path.is_file() {
            return Err(format!(
                "Missing instructions.txt in {}",
                task_dir.display()
            ));
        }
        let prompt = fs::read_to_string(&instructions_path)
            .map_err(|e| format!("Failed to read {}: {e}", instructions_path.display()))?;
        if prompt.trim().is_empty() {
            return Err(format!(
                "instructions.txt is empty in {}",
                task_dir.display()
            ));
        }

        let mut bounds = Vec::new();
        for b in &spec.write_bounds {
            bounds.push(normalize_bound(b)?);
        }
        if bounds.is_empty() {
            bounds.push(".".to_string());
        }

        let task_test_cmd = match spec.test_cmd {
            Some(ref s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            None => job_test_cmd.clone(),
        };
        let task_stop_on = match spec.stop_on {
            Some(ref list) => Some(validate_stop_on_list(
                list,
                &format!("task '{task_name}' stop_on"),
            )?),
            None => None,
        };
        let task_card_path = task_dir.join("task_card.json");
        let loaded_card = match spec.task_card {
            Some(mut card) => {
                task_card::normalize_task_card(&mut card)
                    .map_err(|e| format!("Invalid task_card for task '{task_name}': {e}"))?;
                Some(card)
            }
            None if task_card_path.is_file() => Some(task_card::load_task_card(&task_card_path)?),
            None => None,
        };

        tasks.push(ValidatedTask {
            name: task_name,
            instructions_path,
            write_bounds: bounds,
            depends_on: spec
                .depends_on
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            agent: spec
                .agent
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            provider: spec
                .provider
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            model: spec
                .model
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            test_cmd: task_test_cmd,
            task_timeout_secs: spec.task_timeout_secs.filter(|t| *t > 0),
            max_retries: spec.max_retries,
            stop_on: task_stop_on,
            task_card: loaded_card,
        });
    }

    if let Ok(entries) = fs::read_dir(job_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if p.join("instructions.txt").is_file() {
                if let Some(folder) = p.file_name().and_then(|n| n.to_str()) {
                    if !seen.contains(folder) {
                        return Err(format!(
                            "Task folder '{folder}' contains instructions.txt but is missing from execution_order."
                        ));
                    }
                }
            }
        }
    }

    Ok(LoadedJob {
        name,
        job_dir: job_dir.to_path_buf(),
        project_dir,
        agent: manifest
            .agent
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        base_branch: manifest.base_branch.filter(|s| !s.trim().is_empty()),
        handoff_dir: manifest.handoff_dir.filter(|s| !s.trim().is_empty()),
        setup_cmd: manifest.setup_cmd.filter(|s| !s.trim().is_empty()),
        task_timeout_secs: manifest.task_timeout_secs.filter(|t| *t > 0),
        max_retries: manifest.max_retries,
        stop_on: job_stop_on,
        continue_session: manifest.continue_session,
        dependency_mode: manifest.dependency_mode,
        tasks,
    })
}

fn validate_stop_on_list(items: &[String], context: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") || trimmed == "-" {
            continue;
        }
        let norm =
            normalize_stop_condition(trimmed).map_err(|e| format!("Invalid {context}: {e}"))?;
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_job(manifest_json: &str, task_names: &[&str]) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("autobots-job-{nanos}"));
        let project = base.join("project");
        let job_dir = base.join("demo-job");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&job_dir).unwrap();
        let json = manifest_json.replace(
            "__PROJECT__",
            &project.to_string_lossy().replace('\\', "\\\\"),
        );
        fs::write(job_dir.join("job.json"), json).unwrap();
        for name in task_names {
            let td = job_dir.join(name);
            fs::create_dir_all(&td).unwrap();
            fs::write(td.join("instructions.txt"), format!("Do {name}\n")).unwrap();
        }
        job_dir
    }

    #[test]
    fn load_job_supports_per_task_overrides_and_empty_test_skip() {
        let job_dir = make_temp_job(
            r#"{
                "project_dir": "__PROJECT__",
                "agent": "cinis",
                "test_cmd": "cargo test",
                "max_retries": 2,
                "stop_on": ["security"],
                "continue_session": true,
                "execution_order": [
                    {
                        "name": "impl",
                        "agent": "sisyphus",
                        "provider": "openai",
                        "model": "gpt-5",
                        "timeout": 900,
                        "max_retries": 3,
                        "stop_on": ["timeout", "blocked"]
                    },
                    {
                        "name": "review",
                        "agent": "argus",
                        "depends_on": "impl",
                        "test_cmd": ""
                    }
                ]
            }"#,
            &["impl", "review"],
        );

        let loaded = load_job(&job_dir).unwrap();
        assert_eq!(loaded.agent.as_deref(), Some("cinis"));
        assert_eq!(loaded.max_retries, Some(2));
        assert_eq!(
            loaded.stop_on.as_deref(),
            Some(&["unsecure".to_string()][..])
        );
        assert_eq!(loaded.continue_session, Some(true));

        let t0 = &loaded.tasks[0];
        assert_eq!(t0.agent.as_deref(), Some("sisyphus"));
        assert_eq!(t0.provider.as_deref(), Some("openai"));
        assert_eq!(t0.model.as_deref(), Some("gpt-5"));
        assert_eq!(t0.test_cmd.as_deref(), Some("cargo test"));
        assert_eq!(t0.task_timeout_secs, Some(900));
        assert_eq!(t0.max_retries, Some(3));
        assert_eq!(
            t0.stop_on.as_deref(),
            Some(&["timeout".to_string(), "blocked".to_string()][..])
        );

        let t1 = &loaded.tasks[1];
        assert_eq!(t1.agent.as_deref(), Some("argus"));
        assert_eq!(t1.provider, None);
        assert_eq!(t1.model, None);
        assert_eq!(
            t1.test_cmd, None,
            "empty string should disable inherited test_cmd"
        );
        assert_eq!(t1.task_timeout_secs, None);
        assert_eq!(t1.max_retries, None);
        assert_eq!(t1.stop_on, None);
        assert_eq!(t1.task_card, None);

        let _ = fs::remove_dir_all(job_dir.parent().unwrap());
    }

    #[test]
    fn load_job_accepts_unknown_manifest_fields_and_loads_task_card() {
        let job_dir = make_temp_job(
            r#"{
                "project_dir": "__PROJECT__",
                "legacy_extra": "ignored",
                "execution_order": [
                    {
                        "name": "impl",
                        "unknown_task_field": 42,
                        "task_card": {
                            "task_type": "lint_fix",
                            "goal": "Clear warnings",
                            "write_bounds": ["src/parser.rs"],
                            "accept": { "cmd": "cargo check", "test_files": [] },
                            "allow": { "new_files": false, "new_dependency": false, "public_api_change": false }
                        }
                    }
                ]
            }"#,
            &["impl"],
        );
        let loaded = load_job(&job_dir).unwrap();
        let card = loaded.tasks[0].task_card.as_ref().unwrap();
        assert_eq!(card.task_type, "lint_fix");
        assert_eq!(card.write_bounds, vec!["src/parser.rs"]);
        let _ = fs::remove_dir_all(job_dir.parent().unwrap());
    }

    #[test]
    fn load_job_rejects_unknown_field_inside_task_card() {
        let job_dir = make_temp_job(
            r#"{
                "project_dir": "__PROJECT__",
                "execution_order": [
                    {
                        "name": "impl",
                        "task_card": {
                            "task_type": "lint_fix",
                            "goal": "Clear warnings",
                            "accept": { "cmd": "cargo check" },
                            "unexpected": true
                        }
                    }
                ]
            }"#,
            &["impl"],
        );
        assert!(load_job(&job_dir).is_err());
        let _ = fs::remove_dir_all(job_dir.parent().unwrap());
    }

    #[test]
    fn load_job_loads_sibling_task_card_json_file() {
        let job_dir = make_temp_job(
            r#"{
                "project_dir": "__PROJECT__",
                "execution_order": [
                    { "name": "impl" }
                ]
            }"#,
            &["impl"],
        );
        fs::write(
            job_dir.join("impl").join("task_card.json"),
            r#"{
                "task_type": "pattern_edit",
                "goal": "Rename helper",
                "write_bounds": ["src/a.rs"],
                "accept": { "cmd": "cargo test" }
            }"#,
        )
        .unwrap();
        let loaded = load_job(&job_dir).unwrap();
        let card = loaded.tasks[0].task_card.as_ref().unwrap();
        assert_eq!(card.task_type, "pattern_edit");
        let _ = fs::remove_dir_all(job_dir.parent().unwrap());
    }
}
