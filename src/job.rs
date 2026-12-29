use crate::config::DependencyMode;
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

// --- manifest schema ---

#[derive(Debug, Clone, Deserialize)]
pub struct JobManifest {
    pub project_dir: String,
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
}

#[derive(Debug, Clone)]
pub struct LoadedJob {
    pub name: String,
    pub job_dir: PathBuf,
    pub project_dir: PathBuf,
    pub base_branch: Option<String>,
    pub handoff_dir: Option<String>,
    pub setup_cmd: Option<String>,
    pub test_cmd: Option<String>,
    pub task_timeout_secs: Option<u64>,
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
        return Err(format!("write_bounds entry must be relative to the repository root: {raw}"));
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
        return Err(format!("Job directory does not exist: {}", candidate.display()));
    }
    candidate
        .canonicalize()
        .map_err(|e| format!("Failed to resolve job directory {}: {e}", candidate.display()))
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
        return Err(format!("Project directory does not exist: {}", project_path.display()));
    }
    let project_dir = project_path
        .canonicalize()
        .map_err(|e| format!("Failed to resolve project_dir {}: {e}", project_path.display()))?;

    if manifest.execution_order.is_empty() {
        return Err("job.json field 'execution_order' must contain at least one task.".to_string());
    }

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
            if !dep_trimmed.is_empty() && !tasks.iter().any(|t: &ValidatedTask| t.name == dep_trimmed) {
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
            return Err(format!("Missing instructions.txt in {}", task_dir.display()));
        }
        let prompt = fs::read_to_string(&instructions_path)
            .map_err(|e| format!("Failed to read {}: {e}", instructions_path.display()))?;
        if prompt.trim().is_empty() {
            return Err(format!("instructions.txt is empty in {}", task_dir.display()));
        }

        let mut bounds = Vec::new();
        for b in &spec.write_bounds {
            bounds.push(normalize_bound(b)?);
        }
        if bounds.is_empty() {
            bounds.push(".".to_string());
        }

        tasks.push(ValidatedTask {
            name: task_name,
            instructions_path,
            write_bounds: bounds,
            depends_on: spec.depends_on.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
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
        base_branch: manifest.base_branch.filter(|s| !s.trim().is_empty()),
        handoff_dir: manifest.handoff_dir.filter(|s| !s.trim().is_empty()),
        setup_cmd: manifest.setup_cmd.filter(|s| !s.trim().is_empty()),
        test_cmd: manifest.test_cmd.filter(|s| !s.trim().is_empty()),
        task_timeout_secs: manifest.task_timeout_secs.filter(|t| *t > 0),
        dependency_mode: manifest.dependency_mode,
        tasks,
    })
}
