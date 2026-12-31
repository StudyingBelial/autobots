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

// --- preconditions ---

pub fn verify_clean_repo(git_exe: &Path, project_dir: &Path) -> Result<String, String> {
    let inside = git_cmd(
        git_exe,
        project_dir,
        &["rev-parse", "--is-inside-work-tree"],
    )?;
    if !inside.success || inside.stdout.trim() != "true" {
        return Err(format!(
            "Project directory is not a git repository: {}",
            project_dir.display()
        ));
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

    let branch = git_cmd(
        git_exe,
        project_dir,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?;
    if !branch.success || branch.stdout.trim().is_empty() {
        return Err("Repository HEAD is detached. Check out a branch before running.".to_string());
    }

    let status = git_cmd(git_exe, project_dir, &["status", "--porcelain"])?;
    if !status.success {
        return Err(format!("git status failed: {}", status.stderr));
    }
    if !status.stdout.trim().is_empty() {
        return Err(
            "Working tree has uncommitted changes. Clean or commit them before running."
                .to_string(),
        );
    }

    Ok(branch.stdout.trim().to_string())
}

// --- branch and worktree lifecycle ---

pub fn branch_exists(git_exe: &Path, repo: &Path, branch: &str) -> bool {
    let ref_name = format!("refs/heads/{branch}");
    git_cmd(
        git_exe,
        repo,
        &["show-ref", "--verify", "--quiet", &ref_name],
    )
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
    let check = git_cmd(
        git_exe,
        project_dir,
        &["check-ref-format", "--branch", &job_branch],
    )?;
    if !check.success {
        job_branch = format!("job/run-{run_number}");
    }

    let out = git_cmd(git_exe, project_dir, &["branch", &job_branch, base_branch])?;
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
    base_ref: &str,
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
        &["worktree", "add", "-b", &task_branch, &wt_str, base_ref],
    )?;
    if !out.success {
        return Err(format!(
            "Failed to create worktree for task '{task_name}' on branch '{task_branch}' from '{base_ref}': {}",
            out.stderr
        ));
    }
    Ok((task_branch, wt_dir))
}

#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub committed: bool,
    pub merged: bool,
    pub failed: bool,
    pub note: String,
}

fn has_git_identity(git_exe: &Path, cwd: &Path) -> bool {
    let name_ok = git_cmd(git_exe, cwd, &["config", "--get", "user.name"])
        .map(|o| o.success && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    let email_ok = git_cmd(git_exe, cwd, &["config", "--get", "user.email"])
        .map(|o| o.success && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    name_ok && email_ok
}

pub fn commit_worktree_changes(
    git_exe: &Path,
    wt_dir: &Path,
    message: &str,
) -> Result<bool, String> {
    let status = git_cmd(git_exe, wt_dir, &["status", "--porcelain", "-uall"])?;
    if !status.success {
        return Err(format!(
            "git status failed in {}: {}",
            wt_dir.display(),
            status.stderr
        ));
    }
    if status.stdout.trim().is_empty() {
        return Ok(false);
    }

    let add = git_cmd(git_exe, wt_dir, &["add", "-A"])?;
    if !add.success {
        return Err(format!(
            "git add -A failed in {}: {}",
            wt_dir.display(),
            add.stderr
        ));
    }

    let commit = if has_git_identity(git_exe, wt_dir) {
        git_cmd(git_exe, wt_dir, &["commit", "-m", message])?
    } else {
        git_cmd(
            git_exe,
            wt_dir,
            &[
                "-c",
                "user.name=autobots",
                "-c",
                "user.email=autobots@local",
                "commit",
                "-m",
                message,
            ],
        )?
    };
    if !commit.success {
        return Err(format!(
            "git commit failed in {}: {}",
            wt_dir.display(),
            commit.stderr
        ));
    }
    Ok(true)
}

fn is_ancestor(git_exe: &Path, repo: &Path, maybe_ancestor: &str, target: &str) -> bool {
    git_cmd(
        git_exe,
        repo,
        &["merge-base", "--is-ancestor", maybe_ancestor, target],
    )
    .map(|o| o.success)
    .unwrap_or(false)
}

pub fn merge_branch_into_job(
    git_exe: &Path,
    project_dir: &Path,
    worktrees_root: &Path,
    job_branch: &str,
    task_branch: &str,
    merge_msg: &str,
) -> MergeOutcome {
    if is_ancestor(git_exe, project_dir, task_branch, job_branch) {
        return MergeOutcome {
            committed: false,
            merged: false,
            failed: false,
            note: format!("No new commits on '{task_branch}' to merge into '{job_branch}'."),
        };
    }

    let merge_wt = worktrees_root.join("_merge");
    if let Some(parent) = merge_wt.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return MergeOutcome {
                committed: false,
                merged: false,
                failed: true,
                note: format!(
                    "Failed to create merge worktree parent {}: {e}",
                    parent.display()
                ),
            };
        }
    }
    if merge_wt.exists() {
        let merge_wt_str = strip_win_prefix(&merge_wt).to_string_lossy().to_string();
        let _ = git_cmd(
            git_exe,
            project_dir,
            &["worktree", "remove", "--force", &merge_wt_str],
        );
        let _ = std::fs::remove_dir_all(&merge_wt);
        let _ = git_cmd(git_exe, project_dir, &["worktree", "prune"]);
    }

    let merge_wt_str = strip_win_prefix(&merge_wt).to_string_lossy().to_string();
    let add_wt = match git_cmd(
        git_exe,
        project_dir,
        &["worktree", "add", &merge_wt_str, job_branch],
    ) {
        Ok(o) => o,
        Err(e) => {
            return MergeOutcome {
                committed: false,
                merged: false,
                failed: true,
                note: format!("Failed to create temporary merge worktree: {e}"),
            };
        }
    };
    if !add_wt.success {
        return MergeOutcome {
            committed: false,
            merged: false,
            failed: true,
            note: format!(
                "Failed to attach merge worktree for '{job_branch}': {}",
                add_wt.stderr
            ),
        };
    }

    let merge_res = if has_git_identity(git_exe, &merge_wt) {
        git_cmd(
            git_exe,
            &merge_wt,
            &[
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                merge_msg,
                task_branch,
            ],
        )
    } else {
        git_cmd(
            git_exe,
            &merge_wt,
            &[
                "-c",
                "user.name=autobots",
                "-c",
                "user.email=autobots@local",
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                merge_msg,
                task_branch,
            ],
        )
    };

    let outcome = match merge_res {
        Ok(o) if o.success => MergeOutcome {
            committed: false,
            merged: true,
            failed: false,
            note: format!("Merged '{task_branch}' into '{job_branch}'."),
        },
        Ok(o) => {
            let conflicts = git_cmd(
                git_exe,
                &merge_wt,
                &["diff", "--name-only", "--diff-filter=U"],
            )
            .map(|c| c.stdout.lines().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
            let _ = git_cmd(git_exe, &merge_wt, &["merge", "--abort"]);
            let detail = if !conflicts.is_empty() {
                format!("conflicts in: {conflicts}")
            } else if !o.stderr.is_empty() {
                o.stderr
            } else {
                o.stdout
            };
            MergeOutcome {
                committed: false,
                merged: false,
                failed: true,
                note: format!(
                    "Merge conflict merging '{task_branch}' into '{job_branch}': {detail}"
                ),
            }
        }
        Err(e) => {
            let _ = git_cmd(git_exe, &merge_wt, &["merge", "--abort"]);
            MergeOutcome {
                committed: false,
                merged: false,
                failed: true,
                note: format!("Failed to invoke git merge for '{task_branch}': {e}"),
            }
        }
    };

    let _ = git_cmd(
        git_exe,
        project_dir,
        &["worktree", "remove", "--force", &merge_wt_str],
    );
    let _ = git_cmd(git_exe, project_dir, &["worktree", "prune"]);
    outcome
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub applied: bool,
    pub branch: String,
    pub target_branch: String,
    pub reason: String,
}

/// Safely merge a PASSED task branch into `target_branch` without switching HEAD.
/// Refuses dirty working trees and moved bases that do not merge cleanly.
/// Always returns `task_branch` in `branch`.
pub fn apply_branch_safely(
    git_exe: &Path,
    project_dir: &Path,
    worktrees_root: &Path,
    target_branch: &str,
    task_branch: &str,
    merge_msg: &str,
) -> ApplyOutcome {
    let current_branch = match verify_clean_repo(git_exe, project_dir) {
        Ok(b) => b,
        Err(e) => {
            return ApplyOutcome {
                applied: false,
                branch: task_branch.to_string(),
                target_branch: target_branch.to_string(),
                reason: e,
            };
        }
    };

    if !branch_exists(git_exe, project_dir, task_branch) {
        return ApplyOutcome {
            applied: false,
            branch: task_branch.to_string(),
            target_branch: target_branch.to_string(),
            reason: format!("Task branch '{task_branch}' does not exist."),
        };
    }

    if !branch_exists(git_exe, project_dir, target_branch) {
        return ApplyOutcome {
            applied: false,
            branch: task_branch.to_string(),
            target_branch: target_branch.to_string(),
            reason: format!("Target branch '{target_branch}' does not exist."),
        };
    }

    if is_ancestor(git_exe, project_dir, task_branch, target_branch) {
        return ApplyOutcome {
            applied: true,
            branch: task_branch.to_string(),
            target_branch: target_branch.to_string(),
            reason: format!(
                "No new commits on '{task_branch}'; already contained in '{target_branch}'."
            ),
        };
    }

    if current_branch == target_branch {
        let merge_res = if has_git_identity(git_exe, project_dir) {
            git_cmd(
                git_exe,
                project_dir,
                &[
                    "merge",
                    "--no-ff",
                    "--no-edit",
                    "-m",
                    merge_msg,
                    task_branch,
                ],
            )
        } else {
            git_cmd(
                git_exe,
                project_dir,
                &[
                    "-c",
                    "user.name=autobots",
                    "-c",
                    "user.email=autobots@local",
                    "merge",
                    "--no-ff",
                    "--no-edit",
                    "-m",
                    merge_msg,
                    task_branch,
                ],
            )
        };

        return match merge_res {
            Ok(o) if o.success => ApplyOutcome {
                applied: true,
                branch: task_branch.to_string(),
                target_branch: target_branch.to_string(),
                reason: format!("Merged '{task_branch}' into '{target_branch}'."),
            },
            Ok(o) => {
                let conflicts = git_cmd(
                    git_exe,
                    project_dir,
                    &["diff", "--name-only", "--diff-filter=U"],
                )
                .map(|c| c.stdout.lines().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
                let _ = git_cmd(git_exe, project_dir, &["merge", "--abort"]);
                let detail = if !conflicts.is_empty() {
                    format!("conflicts in: {conflicts}")
                } else if !o.stderr.is_empty() {
                    o.stderr
                } else {
                    o.stdout
                };
                ApplyOutcome {
                    applied: false,
                    branch: task_branch.to_string(),
                    target_branch: target_branch.to_string(),
                    reason: format!(
                        "Cannot merge '{task_branch}' cleanly into '{target_branch}': {detail}"
                    ),
                }
            }
            Err(e) => {
                let _ = git_cmd(git_exe, project_dir, &["merge", "--abort"]);
                ApplyOutcome {
                    applied: false,
                    branch: task_branch.to_string(),
                    target_branch: target_branch.to_string(),
                    reason: format!("Failed to invoke git merge for '{task_branch}': {e}"),
                }
            }
        };
    }

    // Current HEAD is on a different branch: merge via temporary worktree without switching HEAD.
    let outcome = merge_branch_into_job(
        git_exe,
        project_dir,
        worktrees_root,
        target_branch,
        task_branch,
        merge_msg,
    );
    ApplyOutcome {
        applied: outcome.merged,
        branch: task_branch.to_string(),
        target_branch: target_branch.to_string(),
        reason: outcome.note,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn finalize_task_dependency(
    git_exe: &Path,
    project_dir: &Path,
    worktrees_root: &Path,
    job_branch: &str,
    task_branch: &str,
    wt_dir: &Path,
    job_name: &str,
    task_name: &str,
    run_number: u32,
    mode: DependencyMode,
    has_dependents: bool,
    eligible: bool,
    ineligible_reason: &str,
) -> Option<MergeOutcome> {
    let should_merge_into_job = mode == DependencyMode::DependentAutoMerge;
    if !should_merge_into_job && !has_dependents {
        return None;
    }

    if !eligible {
        return Some(MergeOutcome {
            committed: false,
            merged: false,
            failed: false,
            note: format!("Not merged/chained: {ineligible_reason}"),
        });
    }

    let commit_msg = format!("autobots: {job_name}/{task_name} (run-{run_number})");
    let committed = match commit_worktree_changes(git_exe, wt_dir, &commit_msg) {
        Ok(c) => c,
        Err(e) => {
            return Some(MergeOutcome {
                committed: false,
                merged: false,
                failed: true,
                note: format!("Failed to commit task changes on '{task_branch}': {e}"),
            });
        }
    };

    if should_merge_into_job {
        let merge_msg = format!("autobots: merge {task_name} into {job_branch} (run-{run_number})");
        let mut outcome = merge_branch_into_job(
            git_exe,
            project_dir,
            worktrees_root,
            job_branch,
            task_branch,
            &merge_msg,
        );
        outcome.committed = committed;
        if committed && !outcome.merged && !outcome.failed {
            outcome.note = format!("Committed changes on '{task_branch}'. {}", outcome.note);
        }
        Some(outcome)
    } else {
        Some(MergeOutcome {
            committed,
            merged: false,
            failed: false,
            note: if committed {
                format!("Committed '{task_branch}' for downstream dependent tasks.")
            } else {
                format!("No changes to commit on '{task_branch}'; branch ready for dependents.")
            },
        })
    }
}

// --- snapshots and diffs ---

#[derive(Debug, Clone)]
pub struct WorktreeSnapshot {
    pub branch: String,
    pub head_sha: String,
    pub changed_files: Vec<String>,
}

pub fn is_ignored_worktree_artifact(path: &str) -> bool {
    let norm = path.replace('\\', "/");
    let trimmed = norm
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    trimmed == ".codegraph" || trimmed.starts_with(".codegraph/")
}

fn parse_porcelain_paths(raw: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let body = &line[3..];
        let parsed = if let Some((_, new_path)) = body.split_once(" -> ") {
            unquote_git_path(new_path)
        } else {
            unquote_git_path(body)
        };
        if !is_ignored_worktree_artifact(&parsed) {
            files.push(parsed);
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
    let branch = git_cmd(
        git_exe,
        wt_dir,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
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

pub fn diff_full(git_exe: &Path, wt_dir: &Path) -> String {
    git_cmd(git_exe, wt_dir, &["diff"])
        .map(|o| o.stdout)
        .unwrap_or_default()
}

pub fn diff_range(git_exe: &Path, wt_dir: &Path, from_sha: &str, to_sha: &str) -> String {
    let from = from_sha.trim();
    let to = to_sha.trim();
    if from.is_empty() || to.is_empty() || from == to {
        return String::new();
    }
    let range = format!("{from}..{to}");
    git_cmd(git_exe, wt_dir, &["diff", "--stat", &range])
        .map(|stat| {
            let patch = git_cmd(git_exe, wt_dir, &["diff", &range])
                .map(|o| o.stdout)
                .unwrap_or_default();
            if stat.stdout.trim().is_empty() {
                patch
            } else if patch.trim().is_empty() {
                stat.stdout
            } else {
                format!("{}\n{}", stat.stdout.trim(), patch.trim())
            }
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_repo(repo: &Path) -> PathBuf {
        let git_exe = PathBuf::from("git");
        let r = git_cmd(&git_exe, repo, &["init", "-b", "main"]).unwrap();
        assert!(r.success, "{}", r.stderr);
        let _ = git_cmd(&git_exe, repo, &["config", "user.name", "Test User"]);
        let _ = git_cmd(
            &git_exe,
            repo,
            &["config", "user.email", "test@example.com"],
        );
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        assert!(git_cmd(&git_exe, repo, &["add", "-A"]).unwrap().success);
        assert!(
            git_cmd(&git_exe, repo, &["commit", "-m", "initial"])
                .unwrap()
                .success
        );
        git_exe
    }

    fn current_head_branch(git_exe: &Path, repo: &Path) -> String {
        git_cmd(git_exe, repo, &["symbolic-ref", "--short", "HEAD"])
            .unwrap()
            .stdout
            .trim()
            .to_string()
    }

    #[test]
    fn create_job_branch_does_not_switch_head() {
        let dir = make_temp_dir("job-branch");
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_repo(&repo);

        let job_branch = create_job_branch(&git_exe, &repo, "demo", "main", 1).unwrap();
        assert_eq!(job_branch, "job/demo");
        assert!(branch_exists(&git_exe, &repo, "job/demo"));
        assert_eq!(current_head_branch(&git_exe, &repo), "main");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dependent_auto_merge_chains_changes_without_switching_head() {
        let dir = make_temp_dir("auto-merge");
        let repo = dir.join("repo");
        let wts = dir.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_repo(&repo);

        let job_branch = create_job_branch(&git_exe, &repo, "demo", "main", 1).unwrap();
        let (t1_branch, t1_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t1", 1).unwrap();
        fs::write(t1_wt.join("a.txt"), "from t1\n").unwrap();

        let m1 = finalize_task_dependency(
            &git_exe,
            &repo,
            &wts,
            &job_branch,
            &t1_branch,
            &t1_wt,
            "demo",
            "t1",
            1,
            DependencyMode::DependentAutoMerge,
            true,
            true,
            "",
        )
        .unwrap();
        assert!(m1.committed);
        assert!(m1.merged);
        assert!(!m1.failed);
        assert_eq!(current_head_branch(&git_exe, &repo), "main");
        assert!(!repo.join("a.txt").exists());

        let (_t2_branch, t2_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t2", 1).unwrap();
        assert_eq!(
            fs::read_to_string(t2_wt.join("a.txt")).unwrap().trim(),
            "from t1"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn separate_mode_chains_dependent_without_merging_job_branch() {
        let dir = make_temp_dir("separate-chain");
        let repo = dir.join("repo");
        let wts = dir.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_repo(&repo);

        let job_branch = create_job_branch(&git_exe, &repo, "demo", "main", 1).unwrap();
        let (t1_branch, t1_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t1", 1).unwrap();
        fs::write(t1_wt.join("chained.txt"), "task1\n").unwrap();

        let m1 = finalize_task_dependency(
            &git_exe,
            &repo,
            &wts,
            &job_branch,
            &t1_branch,
            &t1_wt,
            "demo",
            "t1",
            1,
            DependencyMode::Separate,
            true,
            true,
            "",
        )
        .unwrap();
        assert!(m1.committed);
        assert!(!m1.merged);
        assert!(!m1.failed);

        // t2 branches from t1_branch -> sees chained.txt
        let (_t2_branch, t2_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &t1_branch, "t2", 1).unwrap();
        assert_eq!(
            fs::read_to_string(t2_wt.join("chained.txt"))
                .unwrap()
                .trim(),
            "task1"
        );

        // job_branch itself does NOT have chained.txt
        let (_t3_branch, t3_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t3", 1).unwrap();
        assert!(!t3_wt.join("chained.txt").exists());
        assert_eq!(current_head_branch(&git_exe, &repo), "main");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_conflict_reports_failure_and_aborts_cleanly() {
        let dir = make_temp_dir("merge-conflict");
        let repo = dir.join("repo");
        let wts = dir.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_repo(&repo);

        let job_branch = create_job_branch(&git_exe, &repo, "demo", "main", 1).unwrap();
        let (t1_branch, t1_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t1", 1).unwrap();
        let (t2_branch, t2_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t2", 1).unwrap();

        fs::write(t1_wt.join("README.md"), "change from t1\n").unwrap();
        fs::write(t2_wt.join("README.md"), "change from t2\n").unwrap();

        let m1 = finalize_task_dependency(
            &git_exe,
            &repo,
            &wts,
            &job_branch,
            &t1_branch,
            &t1_wt,
            "demo",
            "t1",
            1,
            DependencyMode::DependentAutoMerge,
            false,
            true,
            "",
        )
        .unwrap();
        assert!(m1.merged && !m1.failed);

        let m2 = finalize_task_dependency(
            &git_exe,
            &repo,
            &wts,
            &job_branch,
            &t2_branch,
            &t2_wt,
            "demo",
            "t2",
            1,
            DependencyMode::DependentAutoMerge,
            false,
            true,
            "",
        )
        .unwrap();
        assert!(m2.failed);
        assert!(
            m2.note.contains("README.md"),
            "unexpected note: {}",
            m2.note
        );
        assert_eq!(current_head_branch(&git_exe, &repo), "main");
        assert!(!wts.join("_merge").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ineligible_task_is_not_committed_or_merged() {
        let dir = make_temp_dir("ineligible");
        let repo = dir.join("repo");
        let wts = dir.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_repo(&repo);

        let job_branch = create_job_branch(&git_exe, &repo, "demo", "main", 1).unwrap();
        let (t1_branch, t1_wt) =
            create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t1", 1).unwrap();
        fs::write(t1_wt.join("bad.txt"), "bad\n").unwrap();

        let m1 = finalize_task_dependency(
            &git_exe,
            &repo,
            &wts,
            &job_branch,
            &t1_branch,
            &t1_wt,
            "demo",
            "t1",
            1,
            DependencyMode::DependentAutoMerge,
            true,
            false,
            "security audit flagged UNSECURE changes",
        )
        .unwrap();
        assert!(!m1.committed);
        assert!(!m1.merged);
        assert!(!m1.failed);
        assert!(m1.note.contains("UNSECURE"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_ignores_codegraph_directory() {
        let raw = "?? .codegraph/index.db\n?? .codegraph/\n M src/lib.rs\n";
        assert_eq!(parse_porcelain_paths(raw), vec!["src/lib.rs".to_string()]);
        assert!(is_ignored_worktree_artifact(".codegraph"));
        assert!(is_ignored_worktree_artifact(".codegraph/index.sqlite"));
        assert!(is_ignored_worktree_artifact("./.codegraph\\cache.json"));
        assert!(!is_ignored_worktree_artifact("src/codegraph.rs"));
    }

    #[test]
    fn apply_branch_safely_merges_cleanly_and_refuses_dirty_or_conflicting_base() {
        let dir = make_temp_dir("apply_safely");
        let repo = dir.join("repo");
        let wts = dir.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        let git_exe = init_repo(&repo);

        // 1. Clean apply when HEAD is on target_branch (main).
        let (t1_branch, t1_wt) =
            create_task_worktree(&git_exe, &repo, &wts, "job/d1", "main", "t1", 1).unwrap();
        fs::write(t1_wt.join("added.txt"), "hello\n").unwrap();
        assert!(commit_worktree_changes(&git_exe, &t1_wt, "add added.txt").unwrap());

        let out = apply_branch_safely(&git_exe, &repo, &wts, "main", &t1_branch, "apply t1");
        assert!(out.applied, "expected apply to succeed: {}", out.reason);
        assert_eq!(out.branch, t1_branch);
        assert_eq!(current_head_branch(&git_exe, &repo), "main");
        assert!(repo.join("added.txt").is_file());

        // 2. Dirty working tree is refused and returns task branch.
        let (t2_branch, t2_wt) =
            create_task_worktree(&git_exe, &repo, &wts, "job/d2", "main", "t2", 2).unwrap();
        fs::write(t2_wt.join("second.txt"), "two\n").unwrap();
        assert!(commit_worktree_changes(&git_exe, &t2_wt, "add second.txt").unwrap());
        fs::write(repo.join("dirty.txt"), "uncommitted\n").unwrap();

        let dirty_out = apply_branch_safely(&git_exe, &repo, &wts, "main", &t2_branch, "apply t2");
        assert!(!dirty_out.applied);
        assert_eq!(dirty_out.branch, t2_branch);
        assert!(dirty_out.reason.contains("uncommitted"));
        fs::remove_file(repo.join("dirty.txt")).unwrap();

        // 3. Moved base with non-conflicting change merges cleanly without switching HEAD.
        let (t3_branch, t3_wt) =
            create_task_worktree(&git_exe, &repo, &wts, "job/d3", "main", "t3", 3).unwrap();
        fs::write(t3_wt.join("t3.txt"), "from t3\n").unwrap();
        assert!(commit_worktree_changes(&git_exe, &t3_wt, "add t3.txt").unwrap());

        fs::write(repo.join("other.txt"), "base moved\n").unwrap();
        assert!(commit_worktree_changes(&git_exe, &repo, "base moved cleanly").unwrap());
        assert!(
            git_cmd(&git_exe, &repo, &["checkout", "-b", "feature-view"])
                .unwrap()
                .success
        );

        let moved_clean =
            apply_branch_safely(&git_exe, &repo, &wts, "main", &t3_branch, "apply t3");
        assert!(
            moved_clean.applied,
            "expected moved clean merge to succeed: {}",
            moved_clean.reason
        );
        assert_eq!(current_head_branch(&git_exe, &repo), "feature-view");

        // 4. Moved base with conflicting change is refused, aborted cleanly, and returns task branch.
        assert!(
            git_cmd(&git_exe, &repo, &["checkout", "main"])
                .unwrap()
                .success
        );
        let (t4_branch, t4_wt) =
            create_task_worktree(&git_exe, &repo, &wts, "job/d4", "main", "t4", 4).unwrap();
        fs::write(t4_wt.join("README.md"), "task 4 line\n").unwrap();
        assert!(commit_worktree_changes(&git_exe, &t4_wt, "task 4 edit").unwrap());

        fs::write(repo.join("README.md"), "base conflict line\n").unwrap();
        assert!(commit_worktree_changes(&git_exe, &repo, "base conflict edit").unwrap());

        let conflict = apply_branch_safely(&git_exe, &repo, &wts, "main", &t4_branch, "apply t4");
        assert!(!conflict.applied);
        assert_eq!(conflict.branch, t4_branch);
        assert!(
            conflict.reason.contains("README.md"),
            "unexpected reason: {}",
            conflict.reason
        );
        assert_eq!(current_head_branch(&git_exe, &repo), "main");
        assert!(verify_clean_repo(&git_exe, &repo).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
