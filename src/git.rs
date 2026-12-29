use crate::config::DependencyMode;
use std::path::{Path, PathBuf};
use std::process::Command;

// --- low-level git runner ---

pub struct GitOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub fn git_cmd(git_exe: &Path, cwd: &Path, args: &[&str]) -> Result<GitOutput, String> {
    let out = Command::new(git_exe)
        .current_dir(cwd)
        .args(args)
        .output()
        .map_err(|e| format!("Failed to invoke git {:?}: {e}", args))?;
    Ok(GitOutput {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim_end().to_string(),
    })
}

pub fn strip_win_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

// --- preconditions and sandbox root ---

pub fn verify_sandbox_root(project_dir: &Path, root_sandbox_dir: &str) -> Result<(), String> {
    let raw = root_sandbox_dir.trim();
    if raw.is_empty() {
        return Ok(());
    }
    let root = Path::new(raw)
        .canonicalize()
        .map_err(|e| format!("Configured root_sandbox_dir '{}' does not exist: {e}", raw))?;
    let project = project_dir
        .canonicalize()
        .map_err(|e| format!("Failed to canonicalize project dir {}: {e}", project_dir.display()))?;
    let root_norm = strip_win_prefix(&root).to_string_lossy().to_ascii_lowercase();
    let proj_norm = strip_win_prefix(&project).to_string_lossy().to_ascii_lowercase();
    if proj_norm == root_norm || proj_norm.starts_with(&format!("{root_norm}\\")) {
        Ok(())
    } else {
        Err(format!(
            "Project directory {} is outside configured root_sandbox_dir {}.",
            strip_win_prefix(&project).display(),
            strip_win_prefix(&root).display()
        ))
    }
}

pub fn verify_clean_repo(git_exe: &Path, project_dir: &Path) -> Result<String, String> {
    let inside = git_cmd(git_exe, project_dir, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.success || inside.stdout.trim() != "true" {
        return Err(format!("Project directory is not a git repository: {}", project_dir.display()));
    }

    let cdup = git_cmd(git_exe, project_dir, &["rev-parse", "--show-cdup"])?;
    if !cdup.success || !cdup.stdout.trim().is_empty() {
        let top = git_cmd(git_exe, project_dir, &["rev-parse", "--show-toplevel"])
            .map(|o| o.stdout)
            .unwrap_or_default();
        return Err(format!(
            "Project directory must be the top-level git repository root. Expected: {top}, Got: {}",
            project_dir.display()
        ));
    }

    let branch = git_cmd(git_exe, project_dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if !branch.success || branch.stdout.trim().is_empty() {
        return Err("Repository HEAD is detached. Check out a branch before running.".to_string());
    }

    let status = git_cmd(git_exe, project_dir, &["status", "--porcelain"])?;
    if !status.success {
        return Err(format!("git status failed: {}", status.stderr));
    }
    if !status.stdout.trim().is_empty() {
        return Err("Working tree has uncommitted changes. Clean or commit them before running.".to_string());
    }

    Ok(branch.stdout.trim().to_string())
}

// --- branch and worktree lifecycle ---

pub fn branch_exists(git_exe: &Path, repo: &Path, branch: &str) -> bool {
    let ref_name = format!("refs/heads/{branch}");
    git_cmd(git_exe, repo, &["show-ref", "--verify", "--quiet", &ref_name])
        .map(|o| o.success)
        .unwrap_or(false)
}

pub fn create_job_branch(
    git_exe: &Path,
    project_dir: &Path,
    job_name: &str,
    base_branch: &str,
    run_number: u32,
) -> Result<String, String> {
    if !branch_exists(git_exe, project_dir, base_branch) {
        return Err(format!(
            "Base branch '{base_branch}' does not exist in {}.",
            project_dir.display()
        ));
    }

    let mut job_branch = format!("job/{job_name}");
    if branch_exists(git_exe, project_dir, &job_branch) {
        job_branch = format!("job/{job_name}-run-{run_number}");
    }
    let check = git_cmd(git_exe, project_dir, &["check-ref-format", "--branch", &job_branch])?;
    if !check.success {
        job_branch = format!("job/run-{run_number}");
    }

    let out = git_cmd(git_exe, project_dir, &["checkout", "-b", &job_branch, base_branch])?;
    if !out.success {
        return Err(format!(
            "Failed to create branch '{job_branch}' from '{base_branch}': {}",
            out.stderr
        ));
    }
    Ok(job_branch)
}

pub fn create_task_worktree(
    git_exe: &Path,
    project_dir: &Path,
    worktrees_root: &Path,
    job_branch: &str,
    task_name: &str,
    run_number: u32,
) -> Result<(String, PathBuf), String> {
    let job_slug = job_branch.strip_prefix("job/").unwrap_or(job_branch);
    let mut task_branch = format!("task/{job_slug}/{task_name}");
    if branch_exists(git_exe, project_dir, &task_branch) {
        task_branch = format!("task/{job_slug}/{task_name}-run-{run_number}");
    }
    let wt_dir = worktrees_root.join(task_name);
    if let Some(parent) = wt_dir.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create worktree root {}: {e}", parent.display()))?;
    }
    let wt_str = strip_win_prefix(&wt_dir).to_string_lossy().to_string();
    let out = git_cmd(
        git_exe,
        project_dir,
        &["worktree", "add", "-b", &task_branch, &wt_str, job_branch],
    )?;
    if !out.success {
        return Err(format!(
            "Failed to create worktree for task '{task_name}' on branch '{task_branch}': {}",
            out.stderr
        ));
    }
    Ok((task_branch, wt_dir))
}

pub fn handle_dependent_merge_dummy(
    _git_exe: &Path,
    _project_dir: &Path,
    _job_branch: &str,
    _task_branch: &str,
    mode: DependencyMode,
    depends_on: Option<&str>,
) -> Option<String> {
    match (mode, depends_on) {
        (DependencyMode::DependentAutoMerge, _) | (_, Some(_)) => Some(
            "dependent_auto_merge is a placeholder stub (no auto-merge executed)".to_string(),
        ),
        (DependencyMode::Separate, None) => None,
    }
}

// --- snapshots and diffs ---

#[derive(Debug, Clone)]
pub struct WorktreeSnapshot {
    pub branch: String,
    pub head_sha: String,
    pub changed_files: Vec<String>,
}

fn parse_porcelain_paths(raw: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let body = &line[3..];
        if let Some((_, new_path)) = body.split_once(" -> ") {
            files.push(unquote_git_path(new_path));
        } else {
            files.push(unquote_git_path(body));
        }
    }
    files.sort();
    files.dedup();
    files
}

fn unquote_git_path(p: &str) -> String {
    let trimmed = p.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    unquoted.replace('\\', "/")
}

pub fn snapshot_worktree(git_exe: &Path, wt_dir: &Path) -> Result<WorktreeSnapshot, String> {
    let branch = git_cmd(git_exe, wt_dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map(|o| {
            if o.success {
                o.stdout.trim().to_string()
            } else {
                "DETACHED".to_string()
            }
        })
        .unwrap_or_else(|_| "UNKNOWN".to_string());

    let head_sha = git_cmd(git_exe, wt_dir, &["rev-parse", "HEAD"])
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default();

    let status = git_cmd(git_exe, wt_dir, &["status", "--porcelain", "-uall"])?;
    let changed_files = parse_porcelain_paths(&status.stdout);

    Ok(WorktreeSnapshot {
        branch,
        head_sha,
        changed_files,
    })
}

pub fn diff_stat(git_exe: &Path, wt_dir: &Path) -> String {
    git_cmd(git_exe, wt_dir, &["diff", "--stat"])
        .map(|o| o.stdout)
        .unwrap_or_default()
}
