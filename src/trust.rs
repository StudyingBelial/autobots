use crate::config::{Config, TrustConfig};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

// --- trust ledger schema (step 5.1) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackVerdict {
    Accepted,
    Rejected,
    FixedLater,
}

impl FeedbackVerdict {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "fixed_later" | "fixed-later" => Ok(Self::FixedLater),
            other => Err(format!(
                "Invalid feedback verdict '{other}'. Use 'accepted', 'rejected', or 'fixed_later'."
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::FixedLater => "fixed_later",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLedgerEntry {
    pub timestamp: String,
    pub job_id: String,
    pub task_name: String,
    pub task_type: String,
    pub model: String,
    pub outcome: String,
    pub retries: u32,
    pub worker_tokens: u64,
    pub receipt_size: usize,
    #[serde(default)]
    pub risk_flag: bool,
    #[serde(default = "default_review_level")]
    pub review_level: String,
}

fn default_review_level() -> String {
    "full".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackLedgerEntry {
    pub timestamp: String,
    pub job_id: String,
    pub task_type: String,
    pub verdict: FeedbackVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LedgerEntry {
    Run(RunLedgerEntry),
    Feedback(FeedbackLedgerEntry),
}

// --- path & persistence ---

pub fn ledger_path(cfg: &Config) -> PathBuf {
    let base = cfg.base_dir.trim();
    if !base.is_empty() {
        PathBuf::from(base).join("trust_ledger.jsonl")
    } else {
        PathBuf::from(&cfg.logs_dir).join("trust_ledger.jsonl")
    }
}

fn append_entry(path: &Path, entry: &LedgerEntry) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create ledger directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let line = serde_json::to_string(entry)
        .map_err(|e| format!("Failed to serialize ledger entry: {e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("Failed to open ledger {}: {e}", path.display()))?;
    writeln!(file, "{line}")
        .map_err(|e| format!("Failed to write ledger {}: {e}", path.display()))?;
    file.flush()
        .map_err(|e| format!("Failed to flush ledger {}: {e}", path.display()))
}

pub fn append_run(path: &Path, mut entry: RunLedgerEntry) -> Result<LedgerEntry, String> {
    if entry.timestamp.trim().is_empty() {
        entry.timestamp = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    }
    let wrapped = LedgerEntry::Run(entry);
    append_entry(path, &wrapped)?;
    Ok(wrapped)
}

pub fn append_feedback(
    path: &Path,
    job_id: &str,
    task_type: &str,
    verdict: FeedbackVerdict,
) -> Result<LedgerEntry, String> {
    append_feedback_with_reason(path, job_id, task_type, verdict, None, None)
}

pub fn append_feedback_with_reason(
    path: &Path,
    job_id: &str,
    task_type: &str,
    verdict: FeedbackVerdict,
    reason: Option<&str>,
    commit_sha: Option<&str>,
) -> Result<LedgerEntry, String> {
    let cleaned_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if verdict == FeedbackVerdict::Rejected && cleaned_reason.is_none() {
        return Err("A non-empty reason is mandatory when verdict is 'rejected'.".to_string());
    }
    let entry = LedgerEntry::Feedback(FeedbackLedgerEntry {
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        job_id: job_id.trim().to_string(),
        task_type: task_type.trim().to_string(),
        verdict,
        reason: cleaned_reason,
        commit_sha: commit_sha
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    });
    append_entry(path, &entry)?;
    Ok(entry)
}

/// Inspect recent git commits in `project_dir` to detect if an applied job commit
/// was reverted or its files were reworked within the configured window.
/// Automatically records a `fixed_later` verdict in the ledger once per job.
pub fn detect_fixed_later(
    git_exe: &Path,
    project_dir: &Path,
    ledger_path: &Path,
    window_commits: usize,
    window_days: u64,
) -> Vec<String> {
    let entries = match load_entries(ledger_path) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    let mut already_fixed = std::collections::BTreeSet::new();
    let mut accepted_jobs: Vec<(String, String, String)> = Vec::new();
    for entry in &entries {
        if let LedgerEntry::Feedback(fb) = entry {
            match fb.verdict {
                FeedbackVerdict::FixedLater => {
                    already_fixed.insert(fb.job_id.to_ascii_lowercase());
                }
                FeedbackVerdict::Accepted => {
                    let sha = fb.commit_sha.clone().unwrap_or_default();
                    accepted_jobs.push((fb.job_id.clone(), fb.task_type.clone(), sha));
                }
                _ => {}
            }
        }
    }

    let limit = window_commits.max(1).to_string();
    let since_arg = format!("--since={} days ago", window_days.max(1));
    let log = match crate::git::git_cmd(
        git_exe,
        project_dir,
        &[
            "log",
            &format!("-n{limit}"),
            &since_arg,
            "--pretty=format:%H%x1f%s%x1f%b%x1e",
        ],
    ) {
        Ok(out) if out.success => out.stdout,
        _ => return Vec::new(),
    };

    let commits: Vec<(&str, &str, &str)> = log
        .split('\x1e')
        .filter_map(|rec| {
            let trimmed = rec.trim();
            if trimmed.is_empty() {
                return None;
            }
            let mut parts = trimmed.splitn(3, '\x1f');
            let sha = parts.next()?.trim();
            let subj = parts.next().unwrap_or("").trim();
            let body = parts.next().unwrap_or("").trim();
            Some((sha, subj, body))
        })
        .collect();

    let mut newly_flagged = Vec::new();
    for (job_id, task_type, commit_sha) in accepted_jobs {
        if already_fixed.contains(&job_id.to_ascii_lowercase()) {
            continue;
        }
        let marker = format!("autobots: apply {job_id}");
        let applied_idx = commits.iter().position(|(sha, subj, _)| {
            (!commit_sha.is_empty() && sha.starts_with(&commit_sha))
                || subj
                    .to_ascii_lowercase()
                    .contains(&marker.to_ascii_lowercase())
        });
        let Some(idx) = applied_idx else {
            continue;
        };
        let (applied_sha, _, _) = commits[idx];
        let applied_files: std::collections::BTreeSet<String> = crate::git::git_cmd(
            git_exe,
            project_dir,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                applied_sha,
            ],
        )
        .ok()
        .filter(|o| o.success)
        .map(|o| {
            o.stdout
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

        // Commits newer than `applied_idx` are indices `0..idx`.
        let mut reason: Option<String> = None;
        for (later_sha, later_subj, later_body) in &commits[..idx] {
            let combined = format!("{later_subj} {later_body}").to_ascii_lowercase();
            let short_applied = &applied_sha[..applied_sha.len().min(8)];
            if combined.contains("revert")
                && (combined.contains(&job_id.to_ascii_lowercase())
                    || combined.contains(&short_applied.to_ascii_lowercase()))
            {
                reason = Some(format!(
                    "reverted by commit {}",
                    &later_sha[..later_sha.len().min(8)]
                ));
                break;
            }
            if !applied_files.is_empty()
                && (combined.contains("fix") || combined.contains("rework"))
            {
                let later_files: std::collections::BTreeSet<String> = crate::git::git_cmd(
                    git_exe,
                    project_dir,
                    &[
                        "diff-tree",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        later_sha,
                    ],
                )
                .ok()
                .filter(|o| o.success)
                .map(|o| {
                    o.stdout
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
                let overlap: Vec<String> =
                    applied_files.intersection(&later_files).cloned().collect();
                if !overlap.is_empty() {
                    reason = Some(format!(
                        "reworked in commit {} ({})",
                        &later_sha[..later_sha.len().min(8)],
                        overlap.join(", ")
                    ));
                    break;
                }
            }
        }

        if let Some(r) = reason {
            let _ = append_feedback_with_reason(
                ledger_path,
                &job_id,
                &task_type,
                FeedbackVerdict::FixedLater,
                Some(&r),
                Some(applied_sha),
            );
            already_fixed.insert(job_id.to_ascii_lowercase());
            newly_flagged.push(job_id);
        }
    }

    newly_flagged
}

pub fn load_entries(path: &Path) -> Result<Vec<LedgerEntry>, String> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(path)
        .map_err(|e| format!("Failed to read ledger {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|e| {
            format!(
                "Failed reading ledger {} line {}: {e}",
                path.display(),
                idx + 1
            )
        })?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: LedgerEntry = serde_json::from_str(trimmed).map_err(|e| {
            format!(
                "Invalid ledger JSON in {} line {}: {e}",
                path.display(),
                idx + 1
            )
        })?;
        out.push(entry);
    }
    Ok(out)
}

pub fn find_task_type_for_job(path: &Path, job_id: &str) -> Result<Option<String>, String> {
    let entries = load_entries(path)?;
    let target = job_id.trim();
    for entry in entries.into_iter().rev() {
        if let LedgerEntry::Run(r) = entry {
            if r.job_id.eq_ignore_ascii_case(target) {
                return Ok(Some(r.task_type));
            }
        }
    }
    Ok(None)
}

// --- earned review level (step 5.2) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewLevel {
    Full,
    Sampled,
}

impl ReviewLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Sampled => "sampled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewDecision {
    pub level: ReviewLevel,
    pub consecutive_accepted: usize,
    pub requires_review: bool,
    pub receipt_label: String,
}

/// Evaluate review level for `task_type` from ledger entries using configurable defaults.
/// - Every task type starts at `full`.
/// - After `promote_after_accepted` consecutive `accepted` verdicts, moves to `sampled`.
/// - One `rejected` or `fixed_later` immediately demotes back to `full`.
/// - In `sampled` mode, 1 in `sample_every` runs requires review, plus every risk flag.
pub fn evaluate_review_decision(
    entries: &[LedgerEntry],
    task_type: &str,
    risk_flag: bool,
    cfg: &TrustConfig,
) -> ReviewDecision {
    let target = task_type.trim();
    let promote_at = cfg.promote_after_accepted;
    let sample_every = cfg.sample_every.max(1);

    let mut level = ReviewLevel::Full;
    let mut consecutive_accepted = 0usize;
    let mut runs_in_sampled = 0usize;

    for entry in entries {
        match entry {
            LedgerEntry::Feedback(fb) if fb.task_type.trim().eq_ignore_ascii_case(target) => {
                match fb.verdict {
                    FeedbackVerdict::Accepted => {
                        consecutive_accepted += 1;
                        if promote_at > 0
                            && level == ReviewLevel::Full
                            && consecutive_accepted >= promote_at
                        {
                            level = ReviewLevel::Sampled;
                            runs_in_sampled = 0;
                        }
                    }
                    FeedbackVerdict::Rejected | FeedbackVerdict::FixedLater => {
                        consecutive_accepted = 0;
                        level = ReviewLevel::Full;
                        runs_in_sampled = 0;
                    }
                }
            }
            LedgerEntry::Run(r) if r.task_type.trim().eq_ignore_ascii_case(target) => {
                if level == ReviewLevel::Sampled {
                    runs_in_sampled += 1;
                }
            }
            _ => {}
        }
    }

    let (requires_review, receipt_label) = match level {
        ReviewLevel::Full => (true, "full".to_string()),
        ReviewLevel::Sampled => {
            if risk_flag {
                (true, "sampled (review: risk)".to_string())
            } else if runs_in_sampled % sample_every == 0 {
                (true, "sampled (review)".to_string())
            } else {
                (false, "sampled".to_string())
            }
        }
    };

    ReviewDecision {
        level,
        consecutive_accepted,
        requires_review,
        receipt_label,
    }
}

pub fn compute_review_decision(
    ledger_path: &Path,
    task_type: &str,
    risk_flag: bool,
    cfg: &TrustConfig,
) -> ReviewDecision {
    let entries = load_entries(ledger_path).unwrap_or_default();
    evaluate_review_decision(&entries, task_type, risk_flag, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ledger_path(label: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "autobots_trust_test_{label}_{}_{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trust_ledger.jsonl");
        (dir, path)
    }

    #[test]
    fn feedback_verdict_parses_valid_and_rejects_invalid() {
        assert_eq!(
            FeedbackVerdict::parse("accepted").unwrap(),
            FeedbackVerdict::Accepted
        );
        assert_eq!(
            FeedbackVerdict::parse("REJECTED").unwrap(),
            FeedbackVerdict::Rejected
        );
        assert_eq!(
            FeedbackVerdict::parse("fixed_later").unwrap(),
            FeedbackVerdict::FixedLater
        );
        assert_eq!(
            FeedbackVerdict::parse("fixed-later").unwrap(),
            FeedbackVerdict::FixedLater
        );
        assert!(FeedbackVerdict::parse("maybe").is_err());
    }

    #[test]
    fn ledger_records_runs_and_feedback_fields() {
        let (dir, path) = temp_ledger_path("ledger_roundtrip");

        append_run(
            &path,
            RunLedgerEntry {
                timestamp: String::new(),
                job_id: "demo__run-1".to_string(),
                task_name: "task".to_string(),
                task_type: "lint_fix".to_string(),
                model: "qwen3-coder".to_string(),
                outcome: "PASSED".to_string(),
                retries: 1,
                worker_tokens: 4321,
                receipt_size: 64,
                risk_flag: false,
                review_level: "full".to_string(),
            },
        )
        .unwrap();

        let task_type = find_task_type_for_job(&path, "demo__run-1")
            .unwrap()
            .expect("expected task_type for demo__run-1");
        assert_eq!(task_type, "lint_fix");

        append_feedback(&path, "demo__run-1", &task_type, FeedbackVerdict::Accepted).unwrap();

        let entries = load_entries(&path).unwrap();
        assert_eq!(entries.len(), 2);
        match &entries[0] {
            LedgerEntry::Run(r) => {
                assert_eq!(r.task_type, "lint_fix");
                assert_eq!(r.model, "qwen3-coder");
                assert_eq!(r.outcome, "PASSED");
                assert_eq!(r.retries, 1);
                assert_eq!(r.worker_tokens, 4321);
                assert_eq!(r.receipt_size, 64);
            }
            _ => panic!("expected Run entry"),
        }
        match &entries[1] {
            LedgerEntry::Feedback(f) => {
                assert_eq!(f.job_id, "demo__run-1");
                assert_eq!(f.task_type, "lint_fix");
                assert_eq!(f.verdict, FeedbackVerdict::Accepted);
            }
            _ => panic!("expected Feedback entry"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    fn mk_feedback(task_type: &str, verdict: FeedbackVerdict) -> LedgerEntry {
        LedgerEntry::Feedback(FeedbackLedgerEntry {
            timestamp: "2026-01-01 00:00:00".to_string(),
            job_id: "j__run-1".to_string(),
            task_type: task_type.to_string(),
            verdict,
            reason: None,
            commit_sha: None,
        })
    }

    fn mk_run(task_type: &str) -> LedgerEntry {
        LedgerEntry::Run(RunLedgerEntry {
            timestamp: "2026-01-01 00:00:00".to_string(),
            job_id: "j__run-1".to_string(),
            task_name: "task".to_string(),
            task_type: task_type.to_string(),
            model: "local".to_string(),
            outcome: "PASSED".to_string(),
            retries: 0,
            worker_tokens: 100,
            receipt_size: 40,
            risk_flag: false,
            review_level: "sampled".to_string(),
        })
    }

    #[test]
    fn review_level_promotes_after_20_accepted_and_demotes_on_rejection() {
        let cfg = TrustConfig::default();
        assert_eq!(cfg.promote_after_accepted, 20);
        assert_eq!(cfg.sample_every, 5);

        // Starts at full.
        let d0 = evaluate_review_decision(&[], "lint_fix", false, &cfg);
        assert_eq!(d0.level, ReviewLevel::Full);
        assert!(d0.requires_review);
        assert_eq!(d0.receipt_label, "full");

        // 19 accepted stays full.
        let mut entries: Vec<LedgerEntry> = (0..19)
            .map(|_| mk_feedback("lint_fix", FeedbackVerdict::Accepted))
            .collect();
        let d19 = evaluate_review_decision(&entries, "lint_fix", false, &cfg);
        assert_eq!(d19.level, ReviewLevel::Full);
        assert_eq!(d19.consecutive_accepted, 19);

        // 20th accepted promotes to sampled.
        entries.push(mk_feedback("lint_fix", FeedbackVerdict::Accepted));
        let d20 = evaluate_review_decision(&entries, "lint_fix", false, &cfg);
        assert_eq!(d20.level, ReviewLevel::Sampled);
        assert_eq!(d20.consecutive_accepted, 20);
        assert!(d20.receipt_label.starts_with("sampled"));

        // Per-type isolation: boilerplate is still full.
        let other = evaluate_review_decision(&entries, "boilerplate", false, &cfg);
        assert_eq!(other.level, ReviewLevel::Full);

        // One rejected demotes immediately back to full.
        let mut with_reject = entries.clone();
        with_reject.push(mk_feedback("lint_fix", FeedbackVerdict::Rejected));
        let d_rej = evaluate_review_decision(&with_reject, "lint_fix", false, &cfg);
        assert_eq!(d_rej.level, ReviewLevel::Full);
        assert_eq!(d_rej.consecutive_accepted, 0);
        assert!(d_rej.requires_review);

        // One fixed_later also demotes immediately back to full.
        let mut with_fix = entries;
        with_fix.push(mk_feedback("lint_fix", FeedbackVerdict::FixedLater));
        let d_fix = evaluate_review_decision(&with_fix, "lint_fix", false, &cfg);
        assert_eq!(d_fix.level, ReviewLevel::Full);
        assert_eq!(d_fix.consecutive_accepted, 0);
        assert!(d_fix.requires_review);
    }

    #[test]
    fn review_level_sampling_risk_override_and_custom_thresholds() {
        let cfg = TrustConfig {
            promote_after_accepted: 2,
            sample_every: 5,
        };
        let mut entries = vec![
            mk_feedback("pattern_edit", FeedbackVerdict::Accepted),
            mk_feedback("pattern_edit", FeedbackVerdict::Accepted),
        ];

        // Risk flag always requires review even in sampled mode.
        let risk = evaluate_review_decision(&entries, "pattern_edit", true, &cfg);
        assert_eq!(risk.level, ReviewLevel::Sampled);
        assert!(risk.requires_review);
        assert_eq!(risk.receipt_label, "sampled (review: risk)");

        // 1 in 5 sampling across subsequent runs.
        let mut hits = 0usize;
        for _ in 0..5 {
            let d = evaluate_review_decision(&entries, "pattern_edit", false, &cfg);
            assert_eq!(d.level, ReviewLevel::Sampled);
            if d.requires_review {
                hits += 1;
            }
            entries.push(mk_run("pattern_edit"));
        }
        assert_eq!(hits, 1);

        // Receipt visibly displays the review level.
        let receipt = crate::handoff::format_receipt(&crate::handoff::ReceiptInput {
            outcome: crate::handoff::DelegationOutcome::Passed,
            file_count: 1,
            tests_passed: Some(3),
            tests_total: Some(3),
            public_api_note: "no public API change",
            review_level: &risk.receipt_label,
            reasons: &[],
            unverified_checks: &[],
            branch: Some("task/demo/t1"),
        });
        assert!(receipt.contains("review: sampled (review: risk)"));
    }
}
