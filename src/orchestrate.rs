use crate::agents;
use crate::config::{effective_base_branch, normalize_stop_condition, Config, DependencyMode};
use crate::deps;
use crate::git::{self, strip_win_prefix};
use crate::handoff::CompactHandoff;
use crate::history::{self, make_job_id};
use crate::job;
use crate::telemetry::{self, Telemetry};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetHandleInformation, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
};
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const STILL_ACTIVE: u32 = 259;

// --- atomic persistence ---

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Atomically replace `path` with `content` in a single OS operation (no remove-then-rename).
pub fn write_bytes_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("status.json");
    let tmp = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    {
        let mut file = File::create(&tmp)
            .map_err(|e| format!("Failed to create temp file {}: {e}", tmp.display()))?;
        if let Err(e) = file.write_all(content).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(format!("Failed to write temp file {}: {e}", tmp.display()));
        }
    }

    let tmp_w = to_wide_null(&tmp);
    let dst_w = to_wide_null(path);
    let ok = unsafe {
        MoveFileExW(
            tmp_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Failed to atomically replace {} with {}: {err}",
            path.display(),
            tmp.display()
        ));
    }
    Ok(())
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let content = serde_json::to_string_pretty(value)
        .map_err(|e| format!("Failed to serialize JSON for {}: {e}", path.display()))?;
    write_bytes_atomic(path, format!("{content}\n").as_bytes())
}

// --- inline spec & scaffolding ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineJobSpec {
    #[serde(default)]
    pub name: Option<String>,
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
    #[serde(alias = "execution_order")]
    pub tasks: Vec<InlineTaskSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineTaskSpec {
    pub name: String,
    #[serde(default, alias = "prompt")]
    pub instructions: Option<String>,
    #[serde(default)]
    pub instructions_file: Option<String>,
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
    pub task_card: Option<crate::task_card::TaskCard>,
}

fn default_bounds() -> Vec<String> {
    vec![".".to_string()]
}

pub fn read_spec_input(spec_arg: &str) -> Result<InlineJobSpec, String> {
    let raw = if spec_arg.trim() == "-" {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("Failed to read job spec from stdin: {e}"))?;
        buf
    } else {
        let path = Path::new(spec_arg.trim().trim_matches('"'));
        fs::read_to_string(path)
            .map_err(|e| format!("Failed to read job spec {}: {e}", path.display()))?
    };
    if raw.trim().is_empty() {
        return Err("Job spec input is empty.".to_string());
    }
    serde_json::from_str::<InlineJobSpec>(&raw)
        .map_err(|e| format!("Invalid inline job spec JSON: {e}"))
}

pub fn generate_spec_job_name(jobs_dir: &Path, requested: Option<&str>) -> String {
    if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if job::is_valid_identifier(name) {
            return name.to_string();
        }
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let pid = std::process::id();
    let base = format!("spec-{stamp}-{pid}");
    if !jobs_dir.join(&base).exists() {
        return base;
    }
    let mut i = 1u32;
    loop {
        let candidate = format!("{base}-{i}");
        if !jobs_dir.join(&candidate).exists() {
            return candidate;
        }
        i += 1;
    }
}

pub fn parse_task_arg(raw: &str) -> Result<InlineTaskSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Task specification cannot be empty.".to_string());
    }
    let (name_raw, prompt_raw) = match trimmed.split_once(':') {
        Some((n, p)) => (n.trim(), p.trim()),
        None => (trimmed, ""),
    };
    if !job::is_valid_identifier(name_raw) {
        return Err(format!(
            "Invalid task name '{name_raw}'. Use letters, numbers, dots, underscores, or hyphens."
        ));
    }
    let instructions = if prompt_raw.is_empty() {
        format!(
            "# Task: {name_raw}\n\nDescribe the goal, constraints, and acceptance criteria for this task.\nEnd your final message with exactly one of: STATUS: PASS, STATUS: FAIL, or STATUS: BLOCKED.\n"
        )
    } else {
        prompt_raw.to_string()
    };
    Ok(InlineTaskSpec {
        name: name_raw.to_string(),
        instructions: Some(instructions),
        instructions_file: None,
        write_bounds: default_bounds(),
        depends_on: None,
        agent: None,
        provider: None,
        model: None,
        test_cmd: None,
        task_timeout_secs: None,
        max_retries: None,
        stop_on: None,
        task_card: None,
    })
}

fn resolve_task_instructions(task: &InlineTaskSpec) -> Result<String, String> {
    if let Some(ref inline) = task.instructions {
        if !inline.trim().is_empty() {
            return Ok(inline.clone());
        }
    }
    if let Some(ref file_path) = task.instructions_file {
        let p = Path::new(file_path.trim());
        let content = fs::read_to_string(p).map_err(|e| {
            format!(
                "Failed to read instructions_file '{}' for task '{}': {e}",
                p.display(),
                task.name
            )
        })?;
        if content.trim().is_empty() {
            return Err(format!(
                "instructions_file '{}' for task '{}' is empty.",
                p.display(),
                task.name
            ));
        }
        return Ok(content);
    }
    Err(format!(
        "Task '{}' must provide non-empty 'instructions' (or 'prompt') or 'instructions_file'.",
        task.name
    ))
}

#[derive(Debug, Clone, Serialize)]
pub struct InitResult {
    pub job_name: String,
    pub job_dir: String,
    pub manifest_path: String,
    pub tasks: Vec<String>,
}

pub fn materialize_spec(
    cfg: &Config,
    spec: &InlineJobSpec,
    name_override: Option<&str>,
    out_dir_override: Option<&Path>,
    force: bool,
    auto_unique_name: bool,
) -> Result<InitResult, String> {
    if spec.tasks.is_empty() {
        return Err("Job spec must contain at least one task.".to_string());
    }
    let project_trimmed = spec.project_dir.trim();
    if project_trimmed.is_empty() {
        return Err("Job spec field 'project_dir' cannot be empty.".to_string());
    }

    let jobs_dir = Path::new(&cfg.jobs_dir);
    let requested_name = name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            spec.name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    let (job_name, job_dir) = if let Some(out_dir) = out_dir_override {
        let n = out_dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("Invalid output directory: {}", out_dir.display()))?
            .to_string();
        if !job::is_valid_identifier(&n) {
            return Err(format!(
                "Invalid job folder name '{n}'. Use letters, numbers, dots, underscores, or hyphens."
            ));
        }
        (n, out_dir.to_path_buf())
    } else {
        let mut n = match requested_name {
            Some(explicit) => {
                if !job::is_valid_identifier(explicit) {
                    return Err(format!(
                        "Invalid job name '{explicit}'. Use letters, numbers, dots, underscores, or hyphens."
                    ));
                }
                explicit.to_string()
            }
            None if auto_unique_name => generate_spec_job_name(jobs_dir, None),
            None => {
                return Err(
                    "Job name is required (pass <name> or include 'name' in the spec).".to_string(),
                );
            }
        };
        let mut candidate = jobs_dir.join(&n);
        if candidate.exists() && !force {
            if auto_unique_name {
                n = generate_spec_job_name(jobs_dir, None);
                candidate = jobs_dir.join(&n);
            } else {
                return Err(format!(
                    "Job directory already exists: {}. Use --force to overwrite.",
                    candidate.display()
                ));
            }
        }
        (n, candidate)
    };

    if job_dir.exists() && !force {
        return Err(format!(
            "Job directory already exists: {}. Use --force to overwrite.",
            job_dir.display()
        ));
    }

    // Validate tasks and read instructions before creating files.
    let mut seen = HashSet::new();
    let mut task_payloads = Vec::new();
    let mut manifest_tasks = Vec::new();
    for task in &spec.tasks {
        let tname = task.name.trim().to_string();
        if !job::is_valid_identifier(&tname) {
            return Err(format!(
                "Invalid task name '{tname}'. Use letters, numbers, dots, underscores, or hyphens."
            ));
        }
        if !tname.is_empty() && tname.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "Task name '{tname}' cannot be purely numeric. Use a descriptive task name."
            ));
        }
        if !seen.insert(tname.clone()) {
            return Err(format!("Duplicate task name: {tname}"));
        }
        if let Some(ref dep) = task.depends_on {
            let d = dep.trim();
            if !d.is_empty() && !manifest_tasks.iter().any(|v: &Value| v["name"] == d) {
                return Err(format!(
                    "Task '{tname}' depends_on '{d}', which does not appear earlier in tasks."
                ));
            }
        }
        let mut bounds = Vec::new();
        for b in &task.write_bounds {
            bounds.push(job::normalize_bound(b)?);
        }
        if bounds.is_empty() {
            bounds.push(".".to_string());
        }
        if let Some(ref stop_list) = task.stop_on {
            for s in stop_list {
                let st = s.trim();
                if !st.is_empty() && !st.eq_ignore_ascii_case("none") && st != "-" {
                    let _ = normalize_stop_condition(st)?;
                }
            }
        }
        let instructions = resolve_task_instructions(task)?;
        let mut obj = serde_json::Map::new();
        obj.insert("name".to_string(), json!(tname));
        obj.insert("write_bounds".to_string(), json!(bounds));
        if let Some(ref dep) = task
            .depends_on
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("depends_on".to_string(), json!(dep));
        }
        if let Some(ref a) = task
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("agent".to_string(), json!(a));
        }
        if let Some(ref p) = task
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("provider".to_string(), json!(p));
        }
        if let Some(ref m) = task
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("model".to_string(), json!(m));
        }
        if let Some(ref tc) = task.test_cmd {
            obj.insert("test_cmd".to_string(), json!(tc));
        }
        if let Some(to) = task.task_timeout_secs.filter(|v| *v > 0) {
            obj.insert("task_timeout_secs".to_string(), json!(to));
        }
        if let Some(mr) = task.max_retries {
            obj.insert("max_retries".to_string(), json!(mr));
        }
        if let Some(ref so) = task.stop_on {
            obj.insert("stop_on".to_string(), json!(so));
        }
        if let Some(ref card) = task.task_card {
            obj.insert(
                "task_card".to_string(),
                serde_json::to_value(card)
                    .map_err(|e| format!("Failed to serialize task_card for '{tname}': {e}"))?,
            );
        }
        manifest_tasks.push(Value::Object(obj));
        task_payloads.push((tname, instructions));
    }

    if let Some(ref stop_list) = spec.stop_on {
        for s in stop_list {
            let st = s.trim();
            if !st.is_empty() && !st.eq_ignore_ascii_case("none") && st != "-" {
                let _ = normalize_stop_condition(st)?;
            }
        }
    }

    let mut manifest = serde_json::Map::new();
    manifest.insert("project_dir".to_string(), json!(project_trimmed));
    if let Some(ref a) = spec
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.insert("agent".to_string(), json!(a));
    }
    if let Some(ref b) = spec
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.insert("base_branch".to_string(), json!(b));
    }
    if let Some(ref h) = spec
        .handoff_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.insert("handoff_dir".to_string(), json!(h));
    }
    if let Some(ref sc) = spec
        .setup_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.insert("setup_cmd".to_string(), json!(sc));
    }
    if let Some(ref tc) = spec
        .test_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.insert("test_cmd".to_string(), json!(tc));
    }
    if let Some(to) = spec.task_timeout_secs.filter(|v| *v > 0) {
        manifest.insert("task_timeout_secs".to_string(), json!(to));
    }
    if let Some(mr) = spec.max_retries {
        manifest.insert("max_retries".to_string(), json!(mr));
    }
    if let Some(ref so) = spec.stop_on {
        manifest.insert("stop_on".to_string(), json!(so));
    }
    if let Some(cs) = spec.continue_session {
        manifest.insert("continue_session".to_string(), json!(cs));
    }
    if let Some(dm) = spec.dependency_mode {
        let mode_str = match dm {
            DependencyMode::Separate => "separate",
            DependencyMode::DependentAutoMerge => "dependent_auto_merge",
        };
        manifest.insert("dependency_mode".to_string(), json!(mode_str));
    }
    manifest.insert("execution_order".to_string(), Value::Array(manifest_tasks));

    fs::create_dir_all(&job_dir)
        .map_err(|e| format!("Failed to create job dir {}: {e}", job_dir.display()))?;
    let manifest_path = job_dir.join("job.json");
    let manifest_json = serde_json::to_string_pretty(&Value::Object(manifest))
        .map_err(|e| format!("Failed to serialize job.json: {e}"))?;
    fs::write(&manifest_path, format!("{manifest_json}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", manifest_path.display()))?;

    let mut task_names = Vec::new();
    for (tname, instructions) in task_payloads {
        let tdir = job_dir.join(&tname);
        fs::create_dir_all(&tdir)
            .map_err(|e| format!("Failed to create task dir {}: {e}", tdir.display()))?;
        let ipath = tdir.join("instructions.txt");
        let content = if instructions.ends_with('\n') {
            instructions
        } else {
            format!("{instructions}\n")
        };
        fs::write(&ipath, content)
            .map_err(|e| format!("Failed to write {}: {e}", ipath.display()))?;
        task_names.push(tname);
    }

    Ok(InitResult {
        job_name,
        job_dir: strip_win_prefix(&job_dir).to_string_lossy().to_string(),
        manifest_path: strip_win_prefix(&manifest_path)
            .to_string_lossy()
            .to_string(),
        tasks: task_names,
    })
}

// --- pre-flight validation ---

#[derive(Debug, Clone, Serialize)]
pub struct ValidationCheck {
    pub name: String,
    pub ok: bool,
    pub severity: String, // "ok" | "warning" | "error"
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidationTaskInfo {
    pub name: String,
    pub agent: Option<String>,
    pub model: String,
    pub write_bounds: Vec<String>,
    pub depends_on: Option<String>,
    pub test_cmd: Option<String>,
    pub max_retries: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub job_name: String,
    pub project_dir: String,
    pub base_branch: String,
    pub handoff_dir: String,
    pub dependency_mode: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub checks: Vec<ValidationCheck>,
    pub tasks: Vec<ValidationTaskInfo>,
}

fn push_check(
    checks: &mut Vec<ValidationCheck>,
    errors: &mut Vec<String>,
    warnings: &mut Vec<String>,
    name: &str,
    severity: &str,
    detail: String,
) {
    let ok = severity != "error";
    if severity == "error" {
        errors.push(format!("{name}: {detail}"));
    } else if severity == "warning" {
        warnings.push(format!("{name}: {detail}"));
    }
    checks.push(ValidationCheck {
        name: name.to_string(),
        ok,
        severity: severity.to_string(),
        detail,
    });
}

pub fn validate_job(
    cfg: &Config,
    job_input: Option<&str>,
    spec: Option<&InlineJobSpec>,
    agent_override: Option<&str>,
    branch_override: Option<&str>,
    handoff_override: Option<&str>,
) -> ValidationReport {
    let mut checks = Vec::new();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut tasks_info = Vec::new();

    let mut job_name = String::new();
    let mut project_dir = PathBuf::new();
    let mut base_branch = String::new();
    let mut handoff_dir = String::new();
    let mut dep_mode = cfg.dependency_mode;

    // 1. Validate toolchain dependencies without installing.
    let git_exe = match deps::ensure_dependencies_ex(false, true) {
        Ok(tc) => {
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "dependencies",
                "ok",
                format!(
                    "git={}, node={}, pi={}",
                    tc.git.display(),
                    tc.node.display(),
                    tc.pi.display()
                ),
            );
            Some(tc.git)
        }
        Err(e) => {
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "dependencies",
                "warning",
                e,
            );
            None
        }
    };

    // 2. Load/validate manifest or inline spec.
    let loaded_agent: Option<String>;
    let loaded_max_retries: Option<u32>;
    let loaded_test_cmd: Option<String>;
    let mut raw_tasks: Vec<(
        String,
        Vec<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<u32>,
    )> = Vec::new();

    if let Some(s) = spec {
        job_name = s
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("(inline-spec)")
            .to_string();
        if let Some(explicit) = s.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            if !job::is_valid_identifier(explicit) {
                push_check(
                    &mut checks,
                    &mut errors,
                    &mut warnings,
                    "job_name",
                    "error",
                    format!("Invalid job name '{explicit}'."),
                );
            }
        }
        let p = PathBuf::from(s.project_dir.trim());
        if s.project_dir.trim().is_empty() || !p.is_dir() {
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "project_dir",
                "error",
                format!("Project directory does not exist: {}", s.project_dir),
            );
        } else {
            project_dir = p.canonicalize().unwrap_or(p);
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "project_dir",
                "ok",
                strip_win_prefix(&project_dir).to_string_lossy().to_string(),
            );
        }
        if s.tasks.is_empty() {
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "tasks",
                "error",
                "Inline spec must contain at least one task.".to_string(),
            );
        } else {
            let mut seen = HashSet::new();
            for t in &s.tasks {
                let tn = t.name.trim().to_string();
                if !job::is_valid_identifier(&tn) {
                    push_check(
                        &mut checks,
                        &mut errors,
                        &mut warnings,
                        "task_name",
                        "error",
                        format!("Invalid task name '{tn}'."),
                    );
                } else if tn.chars().all(|c| c.is_ascii_digit()) {
                    push_check(
                        &mut checks,
                        &mut errors,
                        &mut warnings,
                        "task_name",
                        "error",
                        format!("Task name '{tn}' cannot be purely numeric."),
                    );
                }
                if !seen.insert(tn.clone()) {
                    push_check(
                        &mut checks,
                        &mut errors,
                        &mut warnings,
                        "task_name",
                        "error",
                        format!("Duplicate task '{tn}'."),
                    );
                }
                if let Some(ref dep) = t
                    .depends_on
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                {
                    if !raw_tasks.iter().any(|r| r.0 == *dep) {
                        push_check(
                            &mut checks,
                            &mut errors,
                            &mut warnings,
                            "depends_on",
                            "error",
                            format!(
                                "Task '{tn}' depends_on '{dep}', which does not appear earlier."
                            ),
                        );
                    }
                }
                if let Err(e) = resolve_task_instructions(t) {
                    push_check(
                        &mut checks,
                        &mut errors,
                        &mut warnings,
                        &format!("task.{tn}.instructions"),
                        "error",
                        e,
                    );
                }
                let mut bounds = Vec::new();
                for b in &t.write_bounds {
                    match job::normalize_bound(b) {
                        Ok(nb) => bounds.push(nb),
                        Err(e) => push_check(
                            &mut checks,
                            &mut errors,
                            &mut warnings,
                            &format!("task.{tn}.write_bounds"),
                            "error",
                            e,
                        ),
                    }
                }
                if bounds.is_empty() {
                    bounds.push(".".to_string());
                }
                if let Some(ref so) = t.stop_on {
                    for cond in so {
                        let c = cond.trim();
                        if !c.is_empty() && !c.eq_ignore_ascii_case("none") && c != "-" {
                            if let Err(e) = normalize_stop_condition(c) {
                                push_check(
                                    &mut checks,
                                    &mut errors,
                                    &mut warnings,
                                    &format!("task.{tn}.stop_on"),
                                    "error",
                                    e,
                                );
                            }
                        }
                    }
                }
                raw_tasks.push((
                    tn,
                    bounds,
                    t.depends_on.clone(),
                    t.agent.clone(),
                    t.model.clone(),
                    t.test_cmd.clone(),
                    t.max_retries,
                ));
            }
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "manifest",
                "ok",
                format!("Validated inline spec with {} task(s).", s.tasks.len()),
            );
        }
        dep_mode = s.dependency_mode.unwrap_or(cfg.dependency_mode);
        let cfg_b = (!cfg.base_branch.trim().is_empty()).then_some(cfg.base_branch.as_str());
        base_branch = effective_base_branch(cfg_b, s.base_branch.as_deref(), branch_override);
        handoff_dir = s
            .handoff_dir
            .clone()
            .or_else(|| handoff_override.map(str::to_string))
            .unwrap_or_else(|| cfg.handoff_dir.clone());
        loaded_agent = s.agent.clone();
        loaded_max_retries = s.max_retries;
        loaded_test_cmd = s.test_cmd.clone();
    } else if let Some(input) = job_input.map(str::trim).filter(|s| !s.is_empty()) {
        match job::resolve_job_dir(input, Path::new(&cfg.jobs_dir)).and_then(|d| job::load_job(&d))
        {
            Ok(loaded) => {
                job_name = loaded.name.clone();
                project_dir = loaded.project_dir.clone();
                dep_mode = loaded.dependency_mode.unwrap_or(cfg.dependency_mode);
                let cfg_b =
                    (!cfg.base_branch.trim().is_empty()).then_some(cfg.base_branch.as_str());
                base_branch =
                    effective_base_branch(cfg_b, loaded.base_branch.as_deref(), branch_override);
                let cfg_h =
                    (!cfg.handoff_dir.trim().is_empty()).then_some(cfg.handoff_dir.as_str());
                handoff_dir = strip_win_prefix(&crate::config::effective_handoff_dir(
                    &loaded.job_dir,
                    cfg_h,
                    loaded.handoff_dir.as_deref(),
                    handoff_override,
                ))
                .to_string_lossy()
                .to_string();
                loaded_agent = loaded.agent.clone();
                loaded_max_retries = loaded.max_retries;
                loaded_test_cmd = None;
                for t in &loaded.tasks {
                    raw_tasks.push((
                        t.name.clone(),
                        t.write_bounds.clone(),
                        t.depends_on.clone(),
                        t.agent.clone(),
                        t.model.clone(),
                        t.test_cmd.clone(),
                        t.max_retries,
                    ));
                }
                push_check(
                    &mut checks,
                    &mut errors,
                    &mut warnings,
                    "manifest",
                    "ok",
                    format!(
                        "Loaded {} with {} task(s).",
                        loaded.job_dir.join("job.json").display(),
                        loaded.tasks.len()
                    ),
                );
            }
            Err(e) => {
                push_check(
                    &mut checks,
                    &mut errors,
                    &mut warnings,
                    "manifest",
                    "error",
                    e,
                );
                loaded_agent = None;
                loaded_max_retries = None;
                loaded_test_cmd = None;
            }
        }
    } else {
        push_check(
            &mut checks,
            &mut errors,
            &mut warnings,
            "manifest",
            "error",
            "Provide a job name/path or --spec <file|->.".to_string(),
        );
        loaded_agent = None;
        loaded_max_retries = None;
        loaded_test_cmd = None;
    }

    // 3. Validate git state and base branch.
    if project_dir.is_dir() {
        let git_path = git_exe.unwrap_or_else(|| PathBuf::from("git"));
        match git::verify_clean_repo(&git_path, &project_dir) {
            Ok(branch) => push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "git_repo",
                "ok",
                format!("Clean repository on branch '{branch}'."),
            ),
            Err(e) => push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "git_repo",
                "error",
                e,
            ),
        }
        if !base_branch.is_empty() {
            if git::branch_exists(&git_path, &project_dir, &base_branch) {
                push_check(
                    &mut checks,
                    &mut errors,
                    &mut warnings,
                    "base_branch",
                    "ok",
                    format!("Branch '{base_branch}' exists."),
                );
            } else {
                push_check(
                    &mut checks,
                    &mut errors,
                    &mut warnings,
                    "base_branch",
                    "error",
                    format!(
                        "Base branch '{base_branch}' does not exist in {}.",
                        project_dir.display()
                    ),
                );
            }
        }
    }

    // 4. Validate agent resolution.
    let available = agents::list_agents_multi(Path::new(&cfg.agents_dir), &cfg.extra_agents_dirs);
    let default_agent_name = agent_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            loaded_agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if let Some(da) = default_agent_name {
        if available.iter().any(|a| a.name.eq_ignore_ascii_case(da)) {
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "default_agent",
                "ok",
                format!("Resolved agent '{da}'."),
            );
        } else {
            push_check(
                &mut checks,
                &mut errors,
                &mut warnings,
                "default_agent",
                "error",
                format!("Agent '{da}' not found in configured agent directories."),
            );
        }
    } else if !raw_tasks.is_empty() && raw_tasks.iter().all(|t| t.3.is_some()) {
        push_check(
            &mut checks,
            &mut errors,
            &mut warnings,
            "default_agent",
            "ok",
            "All tasks specify explicit agents.".to_string(),
        );
    } else {
        push_check(
            &mut checks,
            &mut errors,
            &mut warnings,
            "default_agent",
            "warning",
            "No default agent set; non-interactive runs require --agent or per-task agents."
                .to_string(),
        );
    }

    for (tname, bounds, depends_on, t_agent, t_model, t_test, t_retries) in raw_tasks {
        let effective_agent = t_agent
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(default_agent_name)
            .map(str::to_string);
        if let Some(ref an) = effective_agent {
            if !available.iter().any(|a| a.name.eq_ignore_ascii_case(an)) {
                push_check(
                    &mut checks,
                    &mut errors,
                    &mut warnings,
                    &format!("task.{tname}.agent"),
                    "error",
                    format!("Agent '{an}' not found."),
                );
            }
        }
        let eff_test = match t_test {
            Some(ref s) if s.trim().is_empty() => None,
            Some(s) => Some(s),
            None => loaded_test_cmd.clone(),
        };
        tasks_info.push(ValidationTaskInfo {
            name: tname,
            agent: effective_agent,
            model: t_model.unwrap_or_else(|| cfg.model_name.clone()),
            write_bounds: bounds,
            depends_on,
            test_cmd: eff_test,
            max_retries: t_retries.or(loaded_max_retries).unwrap_or(cfg.max_retries),
        });
    }

    ValidationReport {
        valid: errors.is_empty(),
        job_name,
        project_dir: strip_win_prefix(&project_dir).to_string_lossy().to_string(),
        base_branch,
        handoff_dir,
        dependency_mode: format!("{dep_mode:?}"),
        errors,
        warnings,
        checks,
        tasks: tasks_info,
    }
}

pub fn print_validation_report(report: &ValidationReport) {
    println!(
        "Validation: {} ({})",
        if report.valid { "OK" } else { "FAILED" },
        report.job_name
    );
    if !report.project_dir.is_empty() {
        println!("Project:    {}", report.project_dir);
    }
    if !report.base_branch.is_empty() {
        println!("Branch:     {}", report.base_branch);
    }
    for c in &report.checks {
        let tag = match c.severity.as_str() {
            "ok" => "OK",
            "warning" => "WARN",
            _ => "FAIL",
        };
        println!("  [{tag:<4}] {:<20} {}", c.name, c.detail);
    }
}

// --- live job state & status ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallbackResult {
    pub kind: String,
    pub target: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobState {
    pub job_id: String,
    pub job_name: String,
    #[serde(default)]
    pub job_dir: String,
    pub run_number: u32,
    pub state: String, // "queued" | "running" | "finished" | "error"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub stale: bool,
    pub started_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_attempt: Option<u32>,
    #[serde(default)]
    pub tasks_total: usize,
    #[serde(default)]
    pub tasks_completed: usize,
    #[serde(default)]
    pub telemetry: Telemetry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u8>,
    pub log_dir: String,
    pub status_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_handoff_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callback_results: Vec<CallbackResult>,
}

impl JobState {
    pub fn new(
        job_name: &str,
        job_dir: &Path,
        run_number: u32,
        run_log_dir: &Path,
        tasks_total: usize,
    ) -> Self {
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let status_path = run_log_dir.join("status.json");
        Self {
            job_id: make_job_id(job_name, run_number),
            job_name: job_name.to_string(),
            job_dir: strip_win_prefix(job_dir).to_string_lossy().to_string(),
            run_number,
            state: "queued".to_string(),
            pid: Some(std::process::id()),
            stale: false,
            started_at: now.clone(),
            updated_at: now,
            finished_at: None,
            current_task: None,
            current_attempt: None,
            tasks_total,
            tasks_completed: 0,
            telemetry: Telemetry::default(),
            overall_status: None,
            exit_code: None,
            log_dir: strip_win_prefix(run_log_dir).to_string_lossy().to_string(),
            status_path: strip_win_prefix(&status_path).to_string_lossy().to_string(),
            handoff_path: None,
            compact_handoff_path: None,
            error: None,
            callback_results: Vec::new(),
        }
    }

    pub fn touch(&mut self) {
        self.updated_at = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    }
}

pub fn write_job_state(run_log_dir: &Path, state: &JobState) -> Result<(), String> {
    write_json_atomic(&run_log_dir.join("status.json"), state)
}

pub fn read_job_state(run_log_dir: &Path) -> Option<JobState> {
    let raw = fs::read_to_string(run_log_dir.join("status.json")).ok()?;
    let mut state: JobState = serde_json::from_str(&raw).ok()?;
    if matches!(state.state.as_str(), "queued" | "running") {
        if let Some(pid) = state.pid {
            state.stale = !is_process_alive(pid);
        }
    }
    Some(state)
}

pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

fn state_from_summary(s: &history::RunSummary) -> JobState {
    let log_dir = PathBuf::from(&s.log_dir);
    let status_path = log_dir.join("status.json");
    let job_id = if s.job_id.trim().is_empty() {
        make_job_id(&s.job_name, s.run_number)
    } else {
        s.job_id.clone()
    };
    let compact =
        (!s.compact_handoff_path.trim().is_empty()).then(|| s.compact_handoff_path.clone());
    JobState {
        job_id,
        job_name: s.job_name.clone(),
        job_dir: s.job_dir.clone(),
        run_number: s.run_number,
        state: "finished".to_string(),
        pid: None,
        stale: false,
        started_at: s.timestamp.clone(),
        updated_at: s.timestamp.clone(),
        finished_at: Some(s.timestamp.clone()),
        current_task: None,
        current_attempt: None,
        tasks_total: s.tasks.len(),
        tasks_completed: s.tasks.len(),
        telemetry: s.telemetry.clone(),
        overall_status: Some(s.overall_status.clone()),
        exit_code: Some(s.exit_code),
        log_dir: s.log_dir.clone(),
        status_path: strip_win_prefix(&status_path).to_string_lossy().to_string(),
        handoff_path: (!s.handoff_path.trim().is_empty()).then(|| s.handoff_path.clone()),
        compact_handoff_path: compact,
        error: None,
        callback_results: Vec::new(),
    }
}

fn walk_for_status(dir: &Path, depth: usize, out: &mut Vec<JobState>) {
    if depth > 6 {
        return;
    }
    if dir.join("status.json").is_file() {
        if let Some(st) = read_job_state(dir) {
            out.push(st);
            return;
        }
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "worktrees" | "tasks" | "stages" | "hand off") {
                continue;
            }
            walk_for_status(&p, depth + 1, out);
        }
    }
}

pub fn collect_job_states(logs_root: &Path) -> Vec<JobState> {
    let mut states = Vec::new();
    let mut seen_dirs = HashSet::new();
    if logs_root.is_dir() {
        walk_for_status(logs_root, 0, &mut states);
    }
    for s in &states {
        seen_dirs.insert(s.log_dir.to_ascii_lowercase());
    }
    for run in history::collect_runs(logs_root) {
        if !seen_dirs.contains(&run.log_dir.to_ascii_lowercase()) {
            states.push(state_from_summary(&run));
        }
    }
    states.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.run_number.cmp(&a.run_number))
    });
    states
}

pub fn resolve_job_state(
    logs_root: &Path,
    target: &str,
    run_number: Option<u32>,
) -> Result<JobState, String> {
    let trimmed = target.trim().trim_matches('"');
    let as_path = Path::new(trimmed);
    if as_path.is_dir() {
        if let Some(st) = read_job_state(as_path) {
            return Ok(st);
        }
        let summary_path = as_path.join("summary.json");
        if summary_path.is_file() {
            let raw = fs::read_to_string(&summary_path)
                .map_err(|e| format!("Failed to read {}: {e}", summary_path.display()))?;
            let summary: history::RunSummary = serde_json::from_str(&raw)
                .map_err(|e| format!("Invalid JSON in {}: {e}", summary_path.display()))?;
            return Ok(state_from_summary(&summary));
        }
    }

    let all = collect_job_states(logs_root);
    if let Some(found) = all.iter().find(|s| s.job_id.eq_ignore_ascii_case(trimmed)) {
        return Ok(found.clone());
    }

    let matching: Vec<&JobState> = all
        .iter()
        .filter(|s| s.job_name.eq_ignore_ascii_case(trimmed))
        .collect();
    if !matching.is_empty() {
        if let Some(rn) = run_number {
            if let Some(found) = matching.into_iter().find(|s| s.run_number == rn) {
                return Ok(found.clone());
            }
            return Err(format!("Run #{rn} not found for job '{trimmed}'."));
        }
        return Ok(matching[0].clone());
    }

    Err(format!("No job status found matching '{trimmed}'."))
}

pub fn read_compact_handoff(state: &JobState) -> Result<CompactHandoff, String> {
    let candidate = state
        .compact_handoff_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(&state.log_dir).join("handoff.compact.json"));
    let raw = fs::read_to_string(&candidate).map_err(|e| {
        format!(
            "Compact handoff not available at {}: {e}",
            candidate.display()
        )
    })?;
    serde_json::from_str::<CompactHandoff>(&raw)
        .map_err(|e| format!("Invalid JSON in {}: {e}", candidate.display()))
}

pub fn print_status_list(states: &[JobState]) {
    if states.is_empty() {
        println!("No jobs found.");
        return;
    }
    println!(
        "{:<24} {:<10} {:<12} {:<8} {:<19} {}",
        "Job ID", "State", "Result", "Tasks", "Updated", "Current"
    );
    println!("{}", "-".repeat(92));
    for s in states {
        let state_col = if s.stale { "stale" } else { s.state.as_str() };
        let res_col = s.overall_status.as_deref().unwrap_or("-");
        let tasks_col = format!("{}/{}", s.tasks_completed, s.tasks_total);
        let cur_col = s.current_task.as_deref().unwrap_or("-");
        println!(
            "{:<24} {:<10} {:<12} {:<8} {:<19} {}",
            s.job_id, state_col, res_col, tasks_col, s.updated_at, cur_col
        );
    }
}

pub fn print_status_detail(s: &JobState) {
    println!("Job ID:    {}", s.job_id);
    println!("Job:       {} (run-{})", s.job_name, s.run_number);
    println!(
        "State:     {}{}",
        s.state,
        if s.stale {
            " (STALE: process no longer alive)"
        } else {
            ""
        }
    );
    if let Some(pid) = s.pid {
        println!("PID:       {pid}");
    }
    if let Some(ref st) = s.overall_status {
        println!(
            "Result:    {} (exit {})",
            st,
            s.exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "-".to_string())
        );
    }
    println!("Progress:  {}/{} task(s)", s.tasks_completed, s.tasks_total);
    if !s.telemetry.is_empty() {
        println!(
            "Telemetry: {} tok | {} tool(s) | {} turn(s) | {}",
            telemetry::format_tokens_compact(s.telemetry.total_tokens),
            s.telemetry.tool_calls,
            s.telemetry.turns,
            telemetry::format_duration_ms(s.telemetry.duration_ms)
        );
    }
    if let Some(ref t) = s.current_task {
        println!(
            "Current:   {} (attempt {})",
            t,
            s.current_attempt.unwrap_or(1)
        );
    }
    println!("Started:   {}", s.started_at);
    println!("Updated:   {}", s.updated_at);
    if let Some(ref f) = s.finished_at {
        println!("Finished:  {f}");
    }
    println!("Logs:      {}", s.log_dir);
    if let Some(ref hp) = s.handoff_path {
        println!("Handoff:   {hp}");
    }
    if let Some(ref cp) = s.compact_handoff_path {
        println!("Compact:   {cp}");
    }
    if let Some(ref err) = s.error {
        println!("Error:     {err}");
    }
    if !s.callback_results.is_empty() {
        println!("Callbacks:");
        for cb in &s.callback_results {
            println!(
                "  - [{}] {} -> {} ({})",
                if cb.ok { "OK" } else { "FAIL" },
                cb.kind,
                cb.target,
                cb.detail
            );
        }
    }
}

// --- completion callbacks ---

#[derive(Debug, Clone, Default)]
pub struct CallbackConfig {
    pub on_complete_cmd: Option<String>,
    pub sentinel_path: Option<String>,
    pub webhook_url: Option<String>,
    pub notify: bool,
}

impl CallbackConfig {
    pub fn from_sources(
        cfg: &Config,
        cli_on_complete: Option<&str>,
        cli_sentinel: Option<&str>,
        cli_webhook: Option<&str>,
        cli_notify_override: Option<bool>,
    ) -> Self {
        let on_complete_cmd = cli_on_complete
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!cfg.on_complete_cmd.trim().is_empty()).then_some(cfg.on_complete_cmd.trim())
            })
            .map(str::to_string);
        let sentinel_path = cli_sentinel
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let webhook_url = cli_webhook
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| (!cfg.webhook_url.trim().is_empty()).then_some(cfg.webhook_url.trim()))
            .map(str::to_string);
        let notify = cli_notify_override.unwrap_or(cfg.notify_on_complete);
        Self {
            on_complete_cmd,
            sentinel_path,
            webhook_url,
            notify,
        }
    }

    pub fn has_any(&self) -> bool {
        self.on_complete_cmd.is_some()
            || self.sentinel_path.is_some()
            || self.webhook_url.is_some()
            || self.notify
    }
}

pub fn execute_callbacks(
    cb: &CallbackConfig,
    payload: &Value,
    job_id: &str,
    job_name: &str,
    run_number: u32,
    overall_status: &str,
    exit_code: u8,
    handoff_path: &str,
    compact_handoff_path: &str,
    summary_path: &str,
    log_dir: &str,
) -> Vec<CallbackResult> {
    let mut results = Vec::new();

    if let Some(ref sentinel) = cb.sentinel_path {
        let path = PathBuf::from(sentinel);
        let res = write_json_atomic(&path, payload);
        results.push(match res {
            Ok(()) => CallbackResult {
                kind: "sentinel".to_string(),
                target: sentinel.clone(),
                ok: true,
                detail: "wrote sentinel JSON".to_string(),
            },
            Err(e) => CallbackResult {
                kind: "sentinel".to_string(),
                target: sentinel.clone(),
                ok: false,
                detail: e,
            },
        });
    }

    if let Some(ref url) = cb.webhook_url {
        let payload_path = PathBuf::from(log_dir).join("callback_payload.json");
        let write_ok = write_json_atomic(&payload_path, payload);
        let cb_res = match write_ok {
            Err(e) => CallbackResult {
                kind: "webhook".to_string(),
                target: url.clone(),
                ok: false,
                detail: e,
            },
            Ok(()) => {
                let data_arg = format!("@{}", strip_win_prefix(&payload_path).display());
                match Command::new("curl.exe")
                    .args([
                        "-sS",
                        "-o",
                        "NUL",
                        "-w",
                        "%{http_code}",
                        "--max-time",
                        "15",
                        "-X",
                        "POST",
                        "-H",
                        "Content-Type: application/json",
                        "--data-binary",
                        &data_arg,
                        url,
                    ])
                    .output()
                {
                    Ok(o) => {
                        let code = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        let ok = o.status.success() && code.starts_with('2');
                        let detail = if ok {
                            format!("HTTP {code}")
                        } else {
                            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                            format!("HTTP {code} {err}").trim().to_string()
                        };
                        CallbackResult {
                            kind: "webhook".to_string(),
                            target: url.clone(),
                            ok,
                            detail,
                        }
                    }
                    Err(e) => CallbackResult {
                        kind: "webhook".to_string(),
                        target: url.clone(),
                        ok: false,
                        detail: format!("Failed to invoke curl.exe: {e}"),
                    },
                }
            }
        };
        results.push(cb_res);
    }

    if let Some(ref cmd_str) = cb.on_complete_cmd {
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                cmd_str,
            ])
            .env("AUTOBOTS_JOB_ID", job_id)
            .env("AUTOBOTS_JOB_NAME", job_name)
            .env("AUTOBOTS_RUN_NUMBER", run_number.to_string())
            .env("AUTOBOTS_STATUS", overall_status)
            .env("AUTOBOTS_EXIT_CODE", exit_code.to_string())
            .env("AUTOBOTS_HANDOFF_PATH", handoff_path)
            .env("AUTOBOTS_COMPACT_HANDOFF_PATH", compact_handoff_path)
            .env("AUTOBOTS_SUMMARY_PATH", summary_path)
            .env("AUTOBOTS_LOG_DIR", log_dir)
            .stdin(Stdio::null())
            .output();
        results.push(match status {
            Ok(o) if o.status.success() => CallbackResult {
                kind: "on_complete".to_string(),
                target: cmd_str.clone(),
                ok: true,
                detail: "exit 0".to_string(),
            },
            Ok(o) => CallbackResult {
                kind: "on_complete".to_string(),
                target: cmd_str.clone(),
                ok: false,
                detail: format!(
                    "exit {}",
                    o.status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "terminated".to_string())
                ),
            },
            Err(e) => CallbackResult {
                kind: "on_complete".to_string(),
                target: cmd_str.clone(),
                ok: false,
                detail: format!("Failed to invoke on_complete command: {e}"),
            },
        });
    }

    if cb.notify {
        let title = format!("autobots: {job_name} (run-{run_number})");
        let body = format!("Status: {overall_status} (exit {exit_code})");
        let ps = r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$n = New-Object System.Windows.Forms.NotifyIcon
$n.Icon = [System.Drawing.SystemIcons]::Information
$n.BalloonTipTitle = $env:AUTOBOTS_NOTIFY_TITLE
$n.BalloonTipText = $env:AUTOBOTS_NOTIFY_BODY
$n.Visible = $true
$n.ShowBalloonTip(5000)
Start-Sleep -Milliseconds 1500
$n.Dispose()
"#;
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", ps])
            .env("AUTOBOTS_NOTIFY_TITLE", &title)
            .env("AUTOBOTS_NOTIFY_BODY", &body)
            .stdin(Stdio::null())
            .output();
        results.push(match out {
            Ok(o) if o.status.success() => CallbackResult {
                kind: "notify".to_string(),
                target: "desktop".to_string(),
                ok: true,
                detail: "notification sent".to_string(),
            },
            Ok(o) => CallbackResult {
                kind: "notify".to_string(),
                target: "desktop".to_string(),
                ok: false,
                detail: format!(
                    "exit {}",
                    o.status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "terminated".to_string())
                ),
            },
            Err(e) => CallbackResult {
                kind: "notify".to_string(),
                target: "desktop".to_string(),
                ok: false,
                detail: format!("notification failed: {e}"),
            },
        });
    }

    results
}

// --- cancel, logs, and diff ---

#[derive(Debug, Clone, Serialize)]
pub struct LogFileContent {
    pub label: String,
    pub path: String,
    pub total_lines: usize,
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogsReport {
    pub job_id: String,
    pub job_name: String,
    pub run_number: u32,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub stream: String,
    pub tail_lines: usize,
    pub files: Vec<LogFileContent>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskDiffEntry {
    pub task: String,
    pub branch: String,
    pub base_ref: String,
    pub source: String, // "branch" | "worktree" | "none"
    pub stat: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffReport {
    pub job_id: String,
    pub job_name: String,
    pub run_number: u32,
    pub project_dir: String,
    pub base_branch: String,
    pub job_branch: String,
    pub stat_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_stat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_patch: Option<String>,
    pub tasks: Vec<TaskDiffEntry>,
}

fn read_tail_file(label: &str, path: &Path, tail_lines: usize) -> Option<LogFileContent> {
    if !path.is_file() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();
    let (content, truncated) = if tail_lines > 0 && total_lines > tail_lines {
        (lines[total_lines - tail_lines..].join("\n"), true)
    } else {
        (raw.trim_end().to_string(), false)
    };
    Some(LogFileContent {
        label: label.to_string(),
        path: strip_win_prefix(path).to_string_lossy().to_string(),
        total_lines,
        truncated,
        content,
    })
}

fn cap_lines(raw: &str, max_lines: usize) -> (String, bool) {
    let lines: Vec<&str> = raw.lines().collect();
    if max_lines > 0 && lines.len() > max_lines {
        (lines[..max_lines].join("\n"), true)
    } else {
        (raw.trim_end().to_string(), false)
    }
}

pub fn cancel_job(
    logs_root: &Path,
    target: &str,
    run_number: Option<u32>,
) -> Result<JobState, String> {
    let mut state = resolve_job_state(logs_root, target, run_number)?;
    if state.state == "finished" {
        return Err(format!("Job '{}' is already finished.", state.job_id));
    }
    if state.state == "cancelled" {
        return Err(format!("Job '{}' is already cancelled.", state.job_id));
    }

    if let Some(pid) = state.pid {
        if is_process_alive(pid) {
            let out = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .output()
                .map_err(|e| format!("Failed to invoke taskkill for PID {pid}: {e}"))?;
            if !out.status.success() && is_process_alive(pid) {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(format!(
                    "Failed to terminate job '{}' (PID {pid}): {err}",
                    state.job_id
                ));
            }
        }
    }

    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    state.state = "cancelled".to_string();
    state.overall_status = Some("CANCELLED".to_string());
    state.exit_code = Some(history::EXIT_ERROR);
    state.finished_at = Some(now);
    state.stale = false;
    state.touch();
    write_job_state(Path::new(&state.log_dir), &state)?;
    Ok(state)
}

pub fn read_job_logs(
    logs_root: &Path,
    target: &str,
    run_number: Option<u32>,
    task: Option<&str>,
    stream: &str,
    tail_lines: usize,
) -> Result<LogsReport, String> {
    let state = resolve_job_state(logs_root, target, run_number)?;
    let log_dir = PathBuf::from(&state.log_dir);
    let stream_norm = stream.trim().to_ascii_lowercase();
    let task_clean = task
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut files = Vec::new();

    if let Some(ref tname) = task_clean {
        let tdir = log_dir.join("tasks").join(tname);
        if !tdir.is_dir() {
            return Err(format!(
                "No task log directory found for task '{}' in '{}'.",
                tname, state.job_id
            ));
        }
        let candidates: Vec<(&str, &str)> = match stream_norm.as_str() {
            "events" | "" | "default" => vec![("events", "events.jsonl")],
            "stderr" => vec![("stderr", "stderr.log")],
            "test" => vec![("test_stdout", "test_stdout.log"), ("test_stderr", "test_stderr.log")],
            "test-stdout" => vec![("test_stdout", "test_stdout.log")],
            "test-stderr" => vec![("test_stderr", "test_stderr.log")],
            "all" => vec![
                ("events", "events.jsonl"),
                ("stderr", "stderr.log"),
                ("test_stdout", "test_stdout.log"),
                ("test_stderr", "test_stderr.log"),
            ],
            other => {
                return Err(format!(
                    "Unknown task log stream '{other}'. Valid values: events, stderr, test, test-stdout, test-stderr, all."
                ))
            }
        };
        for (label, fname) in candidates {
            if let Some(entry) = read_tail_file(label, &tdir.join(fname), tail_lines) {
                files.push(entry);
            }
        }
    } else {
        match stream_norm.as_str() {
            "worker" | "" | "default" => {
                for (label, fname) in [
                    ("worker_stdout", "worker_stdout.log"),
                    ("worker_stderr", "worker_stderr.log"),
                ] {
                    if let Some(entry) = read_tail_file(label, &log_dir.join(fname), tail_lines) {
                        files.push(entry);
                    }
                }
            }
            "stdout" => {
                if let Some(entry) = read_tail_file("worker_stdout", &log_dir.join("worker_stdout.log"), tail_lines) {
                    files.push(entry);
                }
            }
            "stderr" => {
                if let Some(entry) = read_tail_file("worker_stderr", &log_dir.join("worker_stderr.log"), tail_lines) {
                    files.push(entry);
                }
            }
            "setup" => {
                let sdir = log_dir.join("stages").join("setup");
                for (label, fname) in [("setup_stdout", "stdout.log"), ("setup_stderr", "stderr.log")] {
                    if let Some(entry) = read_tail_file(label, &sdir.join(fname), tail_lines) {
                        files.push(entry);
                    }
                }
            }
            other => {
                return Err(format!(
                    "Unknown job log stream '{other}'. Valid values: worker, stdout, stderr, setup (or pass --task <name>)."
                ))
            }
        }
    }

    Ok(LogsReport {
        job_id: state.job_id,
        job_name: state.job_name,
        run_number: state.run_number,
        state: state.state,
        task: task_clean,
        stream: if stream_norm.is_empty() || stream_norm == "default" {
            if task.is_some() { "events" } else { "worker" }.to_string()
        } else {
            stream_norm
        },
        tail_lines,
        files,
    })
}

pub fn print_logs_report(report: &LogsReport) {
    println!(
        "=== LOGS: {} (state={}, stream={}) ===",
        report.job_id, report.state, report.stream
    );
    if report.files.is_empty() {
        println!("(no matching log files found)");
        return;
    }
    for f in &report.files {
        let trunc = if f.truncated {
            format!(" [last {} of {} lines]", report.tail_lines, f.total_lines)
        } else {
            format!(" [{} lines]", f.total_lines)
        };
        println!("\n--- {} ({}){} ---", f.label, f.path, trunc);
        if f.content.is_empty() {
            println!("(empty)");
        } else {
            println!("{}", f.content);
        }
    }
}

pub fn read_job_diff(
    cfg: &Config,
    logs_root: &Path,
    target: &str,
    run_number: Option<u32>,
    task: Option<&str>,
    stat_only: bool,
    max_lines: usize,
) -> Result<DiffReport, String> {
    let state = resolve_job_state(logs_root, target, run_number)?;
    let log_dir = PathBuf::from(&state.log_dir);
    let summary_path = log_dir.join("summary.json");
    let summary: Option<history::RunSummary> = if summary_path.is_file() {
        fs::read_to_string(&summary_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
    } else {
        None
    };

    let (project_dir_str, base_branch, job_branch) = if let Some(ref s) = summary {
        (
            s.project_dir.clone(),
            s.base_branch.clone(),
            s.job_branch.clone(),
        )
    } else {
        let loaded = (!state.job_dir.trim().is_empty())
            .then(|| job::load_job(Path::new(&state.job_dir)).ok())
            .flatten();
        let proj = loaded
            .as_ref()
            .map(|l| {
                strip_win_prefix(&l.project_dir)
                    .to_string_lossy()
                    .to_string()
            })
            .unwrap_or_default();
        let bb = loaded
            .as_ref()
            .and_then(|l| l.base_branch.clone())
            .unwrap_or_else(|| cfg.base_branch.clone());
        (proj, bb, String::new())
    };

    let git_exe =
        deps::find_executable(&["git.exe", "git"], &[]).unwrap_or_else(|| PathBuf::from("git"));
    let project_dir = Path::new(&project_dir_str);
    let task_filter = task.map(str::trim).filter(|s| !s.is_empty());

    let mut job_stat = None;
    let mut job_patch = None;
    if task_filter.is_none()
        && project_dir.is_dir()
        && !base_branch.is_empty()
        && !job_branch.is_empty()
        && git::branch_exists(&git_exe, project_dir, &base_branch)
        && git::branch_exists(&git_exe, project_dir, &job_branch)
    {
        let range = format!("{base_branch}...{job_branch}");
        if let Ok(o) = git::git_cmd(&git_exe, project_dir, &["diff", "--stat", &range]) {
            if o.success && !o.stdout.trim().is_empty() {
                job_stat = Some(o.stdout);
            }
        }
        if !stat_only {
            if let Ok(o) = git::git_cmd(&git_exe, project_dir, &["diff", &range]) {
                if o.success && !o.stdout.trim().is_empty() {
                    let (capped, _) = cap_lines(&o.stdout, max_lines);
                    job_patch = Some(capped);
                }
            }
        }
    }

    let mut entries = Vec::new();
    let task_refs: Vec<(String, String, String)> = if let Some(ref s) = summary {
        s.tasks
            .iter()
            .map(|t| {
                let bref = if !t.base_ref.trim().is_empty() {
                    t.base_ref.clone()
                } else {
                    s.job_branch.clone()
                };
                (t.name.clone(), t.branch.clone(), bref)
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut wt_cfg = cfg.clone();
    if let Some(ref s) = summary {
        let rsd = s.root_sandbox_dir.trim();
        if !rsd.is_empty() {
            wt_cfg.root_sandbox_dir = rsd.to_string();
        }
    }
    let (wt_root, _) = crate::config::effective_worktrees_root(
        &wt_cfg,
        &state.job_name,
        state.run_number,
        &log_dir,
    );

    for (tname, tbranch, bref) in task_refs {
        if let Some(tf) = task_filter {
            if !tname.eq_ignore_ascii_case(tf) {
                continue;
            }
        }
        let wt_dir = wt_root.join(&tname);
        let mut source = "none".to_string();
        let mut stat = String::new();
        let mut patch = None;
        let mut truncated = false;

        if project_dir.is_dir()
            && !tbranch.is_empty()
            && !bref.is_empty()
            && git::branch_exists(&git_exe, project_dir, &tbranch)
            && git::branch_exists(&git_exe, project_dir, &bref)
        {
            let range = format!("{bref}...{tbranch}");
            if let Ok(o) = git::git_cmd(&git_exe, project_dir, &["diff", "--stat", &range]) {
                if o.success && !o.stdout.trim().is_empty() {
                    source = "branch".to_string();
                    stat = o.stdout;
                }
            }
            if source == "branch" && !stat_only {
                if let Ok(o) = git::git_cmd(&git_exe, project_dir, &["diff", &range]) {
                    if o.success {
                        let (capped, was_trunc) = cap_lines(&o.stdout, max_lines);
                        patch = Some(capped);
                        truncated = was_trunc;
                    }
                }
            }
        }

        if source == "none" && wt_dir.is_dir() {
            let wt_stat = git::diff_stat(&git_exe, &wt_dir);
            if !wt_stat.trim().is_empty() {
                source = "worktree".to_string();
                stat = wt_stat;
                if !stat_only {
                    let wt_patch = git::diff_full(&git_exe, &wt_dir);
                    let (capped, was_trunc) = cap_lines(&wt_patch, max_lines);
                    patch = Some(capped);
                    truncated = was_trunc;
                }
            }
        }

        entries.push(TaskDiffEntry {
            task: tname,
            branch: tbranch,
            base_ref: bref,
            source,
            stat,
            patch,
            truncated,
        });
    }

    Ok(DiffReport {
        job_id: state.job_id,
        job_name: state.job_name,
        run_number: state.run_number,
        project_dir: project_dir_str,
        base_branch,
        job_branch,
        stat_only,
        job_stat,
        job_patch,
        tasks: entries,
    })
}

pub fn print_diff_report(report: &DiffReport) {
    println!("=== DIFF: {} ===", report.job_id);
    if !report.job_branch.is_empty() {
        println!(
            "Branch: {} (base: {})",
            report.job_branch, report.base_branch
        );
    }
    if let Some(ref js) = report.job_stat {
        println!("\n--- Job diff --stat ---\n{js}");
    }
    if let Some(ref jp) = report.job_patch {
        println!("\n--- Job diff ---\n{jp}");
    }
    if report.tasks.is_empty() {
        println!("(no task diff records available)");
        return;
    }
    for t in &report.tasks {
        println!(
            "\n--- Task: {} (source={}, {} -> {}) ---",
            t.task, t.source, t.base_ref, t.branch
        );
        if !t.stat.trim().is_empty() {
            println!("{}", t.stat);
        } else {
            println!("(no changes)");
        }
        if let Some(ref p) = t.patch {
            if !p.trim().is_empty() {
                println!("{p}");
                if t.truncated {
                    println!("... (diff truncated)");
                }
            }
        }
    }
}

// --- detached worker spawn ---

struct InheritGuard(Vec<(HANDLE, u32)>);

impl InheritGuard {
    fn suppress_stdio() -> Self {
        let handles = [
            io::stdin().as_raw_handle() as HANDLE,
            io::stdout().as_raw_handle() as HANDLE,
            io::stderr().as_raw_handle() as HANDLE,
        ];
        let mut saved = Vec::new();
        for h in handles {
            if h.is_null() {
                continue;
            }
            let mut flags = 0u32;
            unsafe {
                if GetHandleInformation(h, &mut flags) != 0 && (flags & HANDLE_FLAG_INHERIT) != 0 {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
                    saved.push((h, flags));
                }
            }
        }
        Self(saved)
    }
}

impl Drop for InheritGuard {
    fn drop(&mut self) {
        for &(h, flags) in &self.0 {
            unsafe {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, flags & HANDLE_FLAG_INHERIT);
            }
        }
    }
}

pub fn spawn_detached_worker(args: &[String], run_log_dir: &Path) -> Result<u32, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("Failed to locate current executable: {e}"))?;
    fs::create_dir_all(run_log_dir)
        .map_err(|e| format!("Failed to create log dir {}: {e}", run_log_dir.display()))?;
    let stdout_file = File::create(run_log_dir.join("worker_stdout.log"))
        .map_err(|e| format!("Failed to create worker_stdout.log: {e}"))?;
    let stderr_file = File::create(run_log_dir.join("worker_stderr.log"))
        .map_err(|e| format!("Failed to create worker_stderr.log: {e}"))?;

    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);

    let _guard = InheritGuard::suppress_stdio();
    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn detached worker: {e}"))?;
    Ok(child.id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-orch-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn materialize_spec_creates_valid_loadable_job() {
        let base = temp_dir("materialize");
        let project = base.join("proj");
        let jobs_dir = base.join("jobs");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&jobs_dir).unwrap();

        let mut cfg = crate::config::Config {
            model_provider: "local".into(),
            model_name: "m".into(),
            model_api: "openai-completions".into(),
            model_base_url: "http://127.0.0.1:8080/v1".into(),
            model_health_url: "http://127.0.0.1:8080/health".into(),
            model_api_key: "local".into(),
            model_load_bat: String::new(),
            model_unload_cmd: String::new(),
            model_start_timeout: 180,
            task_timeout_secs: 600,
            max_retries: 0,
            retry_stop_on: Vec::new(),
            root_sandbox_dir: String::new(),
            handoff_dir: String::new(),
            handoff_include_patch: false,
            base_branch: "main".into(),
            dependency_mode: DependencyMode::Separate,
            agents_dir: base.join("agents").to_string_lossy().to_string(),
            extra_agents_dirs: Vec::new(),
            skills_dir: base.join("skills").to_string_lossy().to_string(),
            base_dir: base.to_string_lossy().to_string(),
            jobs_dir: jobs_dir.to_string_lossy().to_string(),
            logs_dir: base.join("logs").to_string_lossy().to_string(),
            on_complete_cmd: String::new(),
            webhook_url: String::new(),
            notify_on_complete: false,
            agent_profiles: crate::config::default_agent_profiles(),
            trust: crate::config::TrustConfig::default(),
            improve: crate::config::ImproveConfig::default(),
            model_prices: std::collections::BTreeMap::new(),
            max_receipt_chars: 2000,
            delegate_max_wait_secs: 50,
        };
        cfg.base_branch = "main".to_string();

        let spec = InlineJobSpec {
            name: Some("cold-demo".into()),
            project_dir: project.to_string_lossy().to_string(),
            agent: Some("cinis".into()),
            base_branch: Some("main".into()),
            handoff_dir: None,
            setup_cmd: None,
            test_cmd: Some("cargo test".into()),
            task_timeout_secs: None,
            max_retries: Some(1),
            stop_on: Some(vec!["security".into()]),
            continue_session: Some(true),
            dependency_mode: Some(DependencyMode::DependentAutoMerge),
            tasks: vec![
                InlineTaskSpec {
                    name: "impl".into(),
                    instructions: Some("Implement feature X.".into()),
                    instructions_file: None,
                    write_bounds: vec!["src".into()],
                    depends_on: None,
                    agent: None,
                    provider: None,
                    model: None,
                    test_cmd: None,
                    task_timeout_secs: None,
                    max_retries: None,
                    stop_on: None,
                    task_card: None,
                },
                InlineTaskSpec {
                    name: "review".into(),
                    instructions: Some("Review feature X.".into()),
                    instructions_file: None,
                    write_bounds: vec![".".into()],
                    depends_on: Some("impl".into()),
                    agent: Some("argus".into()),
                    provider: None,
                    model: None,
                    test_cmd: Some(String::new()),
                    task_timeout_secs: None,
                    max_retries: None,
                    stop_on: None,
                    task_card: None,
                },
            ],
        };

        let init = materialize_spec(&cfg, &spec, None, None, false, false).unwrap();
        assert_eq!(init.job_name, "cold-demo");
        assert_eq!(init.tasks, vec!["impl", "review"]);

        let loaded = job::load_job(Path::new(&init.job_dir)).unwrap();
        assert_eq!(loaded.name, "cold-demo");
        assert_eq!(loaded.tasks.len(), 2);
        assert_eq!(loaded.tasks[0].write_bounds, vec!["src"]);
        assert_eq!(loaded.tasks[1].agent.as_deref(), Some("argus"));
        assert_eq!(loaded.tasks[1].test_cmd, None);

        // Collision without force fails unless auto_unique_name is true.
        assert!(materialize_spec(&cfg, &spec, None, None, false, false).is_err());
        let init2 = materialize_spec(&cfg, &spec, None, None, false, true).unwrap();
        assert_ne!(init2.job_name, "cold-demo");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn job_state_roundtrip_and_sentinel_callback() {
        let base = temp_dir("state");
        let run_dir = base.join("logs").join("demo").join("1");
        let sentinel = base.join("done").join("sentinel.json");
        fs::create_dir_all(&run_dir).unwrap();

        let mut st = JobState::new("demo", &base.join("job"), 1, &run_dir, 2);
        st.state = "running".to_string();
        st.current_task = Some("impl".to_string());
        st.current_attempt = Some(1);
        write_job_state(&run_dir, &st).unwrap();

        let loaded = read_job_state(&run_dir).unwrap();
        assert_eq!(loaded.job_id, "demo__run-1");
        assert_eq!(loaded.state, "running");
        assert_eq!(loaded.current_task.as_deref(), Some("impl"));
        assert!(!loaded.stale, "current process should be alive");

        let cb = CallbackConfig {
            on_complete_cmd: None,
            sentinel_path: Some(sentinel.to_string_lossy().to_string()),
            webhook_url: None,
            notify: false,
        };
        let payload = json!({ "job_id": "demo__run-1", "overall_status": "PASS" });
        let results = execute_callbacks(
            &cb,
            &payload,
            "demo__run-1",
            "demo",
            1,
            "PASS",
            0,
            "handoff.md",
            "handoff.compact.json",
            "summary.json",
            &run_dir.to_string_lossy(),
        );
        assert_eq!(results.len(), 1);
        assert!(results[0].ok);
        assert!(sentinel.is_file());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_task_arg_supports_name_and_inline_prompt() {
        let t1 = parse_task_arg("impl: Add login route").unwrap();
        assert_eq!(t1.name, "impl");
        assert_eq!(t1.instructions.as_deref(), Some("Add login route"));

        let t2 = parse_task_arg("review").unwrap();
        assert_eq!(t2.name, "review");
        assert!(t2.instructions.unwrap().contains("STATUS: PASS"));

        assert!(parse_task_arg("bad/name: x").is_err());
    }

    #[test]
    fn read_job_logs_tails_worker_and_task_files() {
        let base = temp_dir("logs");
        let logs_root = base.join("logs");
        let run_dir = logs_root.join("demo").join("1");
        let task_dir = run_dir.join("tasks").join("impl");
        fs::create_dir_all(&task_dir).unwrap();

        let mut st = JobState::new("demo", &base.join("job"), 1, &run_dir, 1);
        st.state = "finished".to_string();
        write_job_state(&run_dir, &st).unwrap();
        fs::write(run_dir.join("worker_stdout.log"), "l1\nl2\nl3\nl4\n").unwrap();
        fs::write(task_dir.join("events.jsonl"), "e1\ne2\ne3\n").unwrap();

        let w = read_job_logs(&logs_root, "demo__run-1", None, None, "", 2).unwrap();
        assert_eq!(w.files.len(), 1);
        assert!(w.files[0].truncated);
        assert_eq!(w.files[0].total_lines, 4);
        assert_eq!(w.files[0].content, "l3\nl4");

        let t = read_job_logs(&logs_root, "demo__run-1", None, Some("impl"), "events", 10).unwrap();
        assert_eq!(t.files.len(), 1);
        assert!(!t.files[0].truncated);
        assert_eq!(t.files[0].content, "e1\ne2\ne3");

        assert!(cancel_job(&logs_root, "demo__run-1", None).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cancel_job_marks_stale_queued_job_cancelled() {
        let base = temp_dir("cancel");
        let logs_root = base.join("logs");
        let run_dir = logs_root.join("demo").join("1");
        fs::create_dir_all(&run_dir).unwrap();

        let mut st = JobState::new("demo", &base.join("job"), 1, &run_dir, 1);
        st.state = "running".to_string();
        st.pid = None;
        write_job_state(&run_dir, &st).unwrap();

        let cancelled = cancel_job(&logs_root, "demo__run-1", None).unwrap();
        assert_eq!(cancelled.state, "cancelled");
        assert_eq!(cancelled.overall_status.as_deref(), Some("CANCELLED"));
        assert!(cancelled.finished_at.is_some());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_json_atomic_replaces_without_leaving_tmp_files() {
        let base = temp_dir("atomic_replace");
        let status_path = base.join("status.json");

        for i in 0..10u32 {
            let mut st = JobState::new("demo", &base.join("job"), 1, &base, 10);
            st.tasks_completed = i as usize;
            st.state = if i == 9 { "finished" } else { "running" }.to_string();
            write_json_atomic(&status_path, &st).unwrap();
            let raw = fs::read_to_string(&status_path).unwrap();
            let parsed: JobState = serde_json::from_str(&raw).unwrap();
            assert_eq!(parsed.tasks_completed, i as usize);
        }

        let entries: Vec<String> = fs::read_dir(&base)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["status.json".to_string()]);

        let _ = fs::remove_dir_all(&base);
    }
}
