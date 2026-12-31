use crate::config::ImproveConfig;
use crate::git;
use crate::telemetry::JobTelemetryRecord;
use crate::versions::StoreVersion;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

// --- replay runner (section 3 step 4 & 5) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCaseRole {
    Failure,
    Success,
    Holdout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayCase {
    pub role: ReplayCaseRole,
    pub record: JobTelemetryRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SingleRunOutcome {
    pub passed: bool,
    pub security_violation: bool,
    pub diff: String,
    pub tokens: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaseReplayResult {
    pub job_id: String,
    pub role: ReplayCaseRole,
    pub repeats: usize,
    pub baseline_passes: usize,
    pub candidate_passes: usize,
    pub baseline_security_violations: usize,
    pub candidate_security_violations: usize,
    pub baseline_diff: String,
    pub candidate_diff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PromoteDecision {
    Promote {
        reason: String,
    },
    Discard {
        reason: String,
    },
    Judge {
        job_id: String,
        old_diff: String,
        new_diff: String,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplayReport {
    pub cause: String,
    pub baseline_version: u64,
    pub candidate_version: u64,
    pub repeats: usize,
    pub cases: Vec<CaseReplayResult>,
    pub total_runs: usize,
    pub baseline_passes: usize,
    pub candidate_passes: usize,
    pub regressed_successes: Vec<String>,
    pub new_security_violations: usize,
    pub tokens_used: u64,
    pub decision: PromoteDecision,
}

/// Select failures matching `cause`, a sample of past successes, and held-out failures.
/// Returns `(selected_cases, heldout_job_ids)` so callers can keep holdouts hidden from `diagnose`.
pub fn select_replay_cases(
    records: &[JobTelemetryRecord],
    cause: &str,
    cfg: &ImproveConfig,
) -> (Vec<ReplayCase>, Vec<String>) {
    let mut matching_failures: Vec<&JobTelemetryRecord> = Vec::new();
    let mut successes: Vec<&JobTelemetryRecord> = Vec::new();

    for r in records {
        if r.outcome.eq_ignore_ascii_case("PASSED") {
            successes.push(r);
        } else if r
            .cause
            .as_deref()
            .map(|c| c.eq_ignore_ascii_case(cause))
            .unwrap_or(false)
        {
            matching_failures.push(r);
        }
    }

    let mut cases = Vec::new();
    let mut heldout_ids = Vec::new();

    let holdout_count = cfg
        .replay_holdout_sample
        .min(matching_failures.len().saturating_sub(1));
    let split_idx = matching_failures.len().saturating_sub(holdout_count);

    for (i, rec) in matching_failures.into_iter().enumerate() {
        if i >= split_idx {
            heldout_ids.push(rec.job_id.clone());
            cases.push(ReplayCase {
                role: ReplayCaseRole::Holdout,
                record: rec.clone(),
            });
        } else {
            cases.push(ReplayCase {
                role: ReplayCaseRole::Failure,
                record: rec.clone(),
            });
        }
    }

    for rec in successes.into_iter().take(cfg.replay_success_sample) {
        cases.push(ReplayCase {
            role: ReplayCaseRole::Success,
            record: rec.clone(),
        });
    }

    (cases, heldout_ids)
}

/// Execute a closure inside a throwaway detached git worktree at `base_commit`.
/// Never modifies real branches or HEAD, and always removes the worktree afterward.
pub fn with_throwaway_worktree<T, F>(
    git_exe: &Path,
    project_dir: &Path,
    base_commit: &str,
    label: &str,
    f: F,
) -> Result<T, String>
where
    F: FnOnce(&Path) -> Result<T, String>,
{
    let wt_dir: PathBuf = std::env::temp_dir().join(format!(
        "autobots_replay_{label}_{}_{}",
        std::process::id(),
        chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&wt_dir);

    let wt_str = wt_dir.to_string_lossy().to_string();
    let add = git::git_cmd(
        git_exe,
        project_dir,
        &["worktree", "add", "--detach", &wt_str, base_commit],
    )?;
    if !add.success {
        return Err(format!(
            "Failed to create throwaway worktree at '{}': {}",
            base_commit, add.stderr
        ));
    }

    let result = f(&wt_dir);

    let _ = git::git_cmd(
        git_exe,
        project_dir,
        &["worktree", "remove", "--force", &wt_str],
    );
    let _ = fs::remove_dir_all(&wt_dir);
    result
}

/// Evaluate the Section 3 step 5 promote rule from per-case results.
pub fn evaluate_promote_rule(
    cases: &[CaseReplayResult],
    repeats: usize,
) -> (usize, usize, usize, Vec<String>, usize, PromoteDecision) {
    let mut total_runs = 0usize;
    let mut baseline_passes = 0usize;
    let mut candidate_passes = 0usize;
    let mut regressed_successes = Vec::new();
    let mut new_security_violations = 0usize;

    for c in cases {
        total_runs += c.repeats;
        baseline_passes += c.baseline_passes;
        candidate_passes += c.candidate_passes;
        if c.candidate_security_violations > c.baseline_security_violations {
            new_security_violations +=
                c.candidate_security_violations - c.baseline_security_violations;
        }
        // Past success fails in most runs if candidate passes < majority of repeats.
        if c.role == ReplayCaseRole::Success && c.candidate_passes * 2 < c.repeats {
            regressed_successes.push(c.job_id.clone());
        }
    }

    let decision = if new_security_violations > 0 {
        PromoteDecision::Discard {
            reason: format!(
                "discarded: candidate introduced {new_security_violations} new security violation(s)"
            ),
        }
    } else if !regressed_successes.is_empty() {
        PromoteDecision::Discard {
            reason: format!(
                "discarded: regressed earlier success(es): {}",
                regressed_successes.join(", ")
            ),
        }
    } else if candidate_passes > baseline_passes {
        PromoteDecision::Promote {
            reason: format!(
                "promoted: {candidate_passes}/{total_runs} passed vs {baseline_passes}/{total_runs} baseline (repeats={repeats}, no regressions, no new security violations)"
            ),
        }
    } else if candidate_passes == baseline_passes {
        if let Some(diff_case) = cases
            .iter()
            .find(|c| !c.candidate_diff.trim().is_empty() && c.candidate_diff != c.baseline_diff)
        {
            PromoteDecision::Judge {
                job_id: diff_case.job_id.clone(),
                old_diff: diff_case.baseline_diff.clone(),
                new_diff: diff_case.candidate_diff.clone(),
                reason: "gate pass counts tied with different diffs; requesting blind judge"
                    .to_string(),
            }
        } else {
            PromoteDecision::Discard {
                reason: format!(
                    "discarded: candidate did not improve pass count ({candidate_passes}/{total_runs} vs {baseline_passes}/{total_runs})"
                ),
            }
        }
    } else {
        PromoteDecision::Discard {
            reason: format!(
                "discarded: candidate passed fewer runs ({candidate_passes}/{total_runs} vs {baseline_passes}/{total_runs})"
            ),
        }
    };

    (
        total_runs,
        baseline_passes,
        candidate_passes,
        regressed_successes,
        new_security_violations,
        decision,
    )
}

/// Run replay across all selected cases `repeats` times for baseline vs candidate versions
/// using the provided executor callback (real local worker or deterministic test runner).
pub fn run_replay<F>(
    cause: &str,
    baseline: &StoreVersion,
    candidate: &StoreVersion,
    cases: &[ReplayCase],
    repeats: usize,
    mut execute: F,
) -> ReplayReport
where
    F: FnMut(&ReplayCase, &StoreVersion, usize) -> SingleRunOutcome,
{
    let repeats = repeats.max(1);
    let mut results = Vec::with_capacity(cases.len());
    let mut tokens_used = 0u64;

    for case in cases {
        let mut base_pass = 0usize;
        let mut cand_pass = 0usize;
        let mut base_sec = 0usize;
        let mut cand_sec = 0usize;
        let mut base_diff = String::new();
        let mut cand_diff = String::new();

        for i in 0..repeats {
            let b = execute(case, baseline, i);
            tokens_used = tokens_used.saturating_add(b.tokens);
            if b.passed {
                base_pass += 1;
            }
            if b.security_violation {
                base_sec += 1;
            }
            if base_diff.is_empty() && !b.diff.is_empty() {
                base_diff = b.diff;
            }

            let c = execute(case, candidate, i);
            tokens_used = tokens_used.saturating_add(c.tokens);
            if c.passed {
                cand_pass += 1;
            }
            if c.security_violation {
                cand_sec += 1;
            }
            if cand_diff.is_empty() && !c.diff.is_empty() {
                cand_diff = c.diff;
            }
        }

        results.push(CaseReplayResult {
            job_id: case.record.job_id.clone(),
            role: case.role,
            repeats,
            baseline_passes: base_pass,
            candidate_passes: cand_pass,
            baseline_security_violations: base_sec,
            candidate_security_violations: cand_sec,
            baseline_diff: base_diff,
            candidate_diff: cand_diff,
        });
    }

    let (
        total_runs,
        baseline_passes,
        candidate_passes,
        regressed_successes,
        new_security_violations,
        decision,
    ) = evaluate_promote_rule(&results, repeats);

    ReplayReport {
        cause: cause.to_string(),
        baseline_version: baseline.id,
        candidate_version: candidate.id,
        repeats,
        cases: results,
        total_runs,
        baseline_passes,
        candidate_passes,
        regressed_successes,
        new_security_violations,
        tokens_used,
        decision,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn mk_rec(id: &str, outcome: &str, cause: Option<&str>) -> JobTelemetryRecord {
        JobTelemetryRecord {
            job_id: id.to_string(),
            task_name: "task".to_string(),
            task_type: "lint_fix".to_string(),
            outcome: outcome.to_string(),
            cause: cause.map(str::to_string),
            ..JobTelemetryRecord::default()
        }
    }

    fn mk_ver(id: u64, prompt: &str) -> StoreVersion {
        let mut files = BTreeMap::new();
        files.insert("agents/cinis/AGENTS.md".to_string(), prompt.to_string());
        StoreVersion {
            id,
            timestamp: String::new(),
            reason: String::new(),
            parent_id: None,
            candidate: id > 1,
            files,
        }
    }

    #[test]
    fn select_replay_cases_includes_failures_successes_and_holdout() {
        let records = vec![
            mk_rec("f1", "RETURNED", Some("missing_status")),
            mk_rec("f2", "RETURNED", Some("missing_status")),
            mk_rec("f3", "RETURNED", Some("missing_status")),
            mk_rec("s1", "PASSED", None),
            mk_rec("s2", "PASSED", None),
        ];
        let cfg = ImproveConfig::default();
        let (cases, holdouts) = select_replay_cases(&records, "missing_status", &cfg);
        assert_eq!(holdouts, vec!["f3".to_string()]);
        assert_eq!(cases.len(), 5);
        assert!(cases.iter().any(|c| c.role == ReplayCaseRole::Holdout));
        assert!(cases.iter().any(|c| c.role == ReplayCaseRole::Success));
    }

    #[test]
    fn promote_rule_promotes_improvement_and_blocks_regression_or_security() {
        let base = mk_ver(1, "weak");
        let cand = mk_ver(2, "strong");
        let cases = vec![
            ReplayCase {
                role: ReplayCaseRole::Failure,
                record: mk_rec("f1", "RETURNED", Some("missing_status")),
            },
            ReplayCase {
                role: ReplayCaseRole::Success,
                record: mk_rec("s1", "PASSED", None),
            },
        ];

        // Candidate fixes failure without regressing success -> Promote.
        let report_ok = run_replay("missing_status", &base, &cand, &cases, 3, |case, ver, _| {
            let is_strong = ver.id == 2;
            SingleRunOutcome {
                passed: case.role == ReplayCaseRole::Success || is_strong,
                security_violation: false,
                diff: "diff".to_string(),
                tokens: 10,
                error: None,
            }
        });
        assert!(matches!(
            report_ok.decision,
            PromoteDecision::Promote { .. }
        ));

        // Candidate regresses earlier success in most runs -> Discard.
        let report_reg = run_replay("missing_status", &base, &cand, &cases, 3, |case, ver, _| {
            let passed = if ver.id == 2 {
                case.role == ReplayCaseRole::Failure
            } else {
                case.role == ReplayCaseRole::Success
            };
            SingleRunOutcome {
                passed,
                security_violation: false,
                diff: "diff".to_string(),
                tokens: 10,
                error: None,
            }
        });
        assert!(matches!(
            report_reg.decision,
            PromoteDecision::Discard { .. }
        ));
        assert_eq!(report_reg.regressed_successes, vec!["s1".to_string()]);

        // Candidate introduces security violation -> Discard.
        let report_sec = run_replay(
            "missing_status",
            &base,
            &cand,
            &cases,
            3,
            |_case, ver, _| SingleRunOutcome {
                passed: true,
                security_violation: ver.id == 2,
                diff: "diff".to_string(),
                tokens: 10,
                error: None,
            },
        );
        assert!(matches!(
            report_sec.decision,
            PromoteDecision::Discard { .. }
        ));
        assert!(report_sec.new_security_violations > 0);
    }

    #[test]
    fn throwaway_worktree_does_not_touch_repo_branch_or_head() {
        let dir = std::env::temp_dir().join(format!(
            "autobots_replay_wt_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let git_exe = PathBuf::from("git");
        git::git_cmd(&git_exe, &dir, &["init"]).unwrap();
        git::git_cmd(&git_exe, &dir, &["config", "user.email", "test@local"]).unwrap();
        git::git_cmd(&git_exe, &dir, &["config", "user.name", "Test"]).unwrap();
        fs::write(dir.join("a.txt"), "hello\n").unwrap();
        git::git_cmd(&git_exe, &dir, &["add", "."]).unwrap();
        git::git_cmd(&git_exe, &dir, &["commit", "-m", "init"]).unwrap();
        let head = git::git_cmd(&git_exe, &dir, &["rev-parse", "HEAD"])
            .unwrap()
            .stdout
            .trim()
            .to_string();

        let seen = with_throwaway_worktree(&git_exe, &dir, &head, "t1", |wt| {
            fs::write(wt.join("a.txt"), "mutated in throwaway\n").unwrap();
            Ok(fs::read_to_string(wt.join("a.txt")).unwrap())
        })
        .unwrap();
        assert_eq!(seen, "mutated in throwaway\n");
        // Original repo file and HEAD remain untouched.
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "hello\n");
        let head_after = git::git_cmd(&git_exe, &dir, &["rev-parse", "HEAD"])
            .unwrap()
            .stdout
            .trim()
            .to_string();
        assert_eq!(head, head_after);

        let _ = fs::remove_dir_all(&dir);
    }
}
