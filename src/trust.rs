use crate::config::Config;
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
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create ledger directory {}: {e}", parent.display()))?;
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
    let entry = LedgerEntry::Feedback(FeedbackLedgerEntry {
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        job_id: job_id.trim().to_string(),
        task_type: task_type.trim().to_string(),
        verdict,
    });
    append_entry(path, &entry)?;
    Ok(entry)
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
        let line = line_res
            .map_err(|e| format!("Failed reading ledger {} line {}: {e}", path.display(), idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: LedgerEntry = serde_json::from_str(trimmed).map_err(|e| {
            format!("Invalid ledger JSON in {} line {}: {e}", path.display(), idx + 1)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ledger_path(label: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "automationjob_trust_test_{label}_{}_{}",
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
        assert_eq!(FeedbackVerdict::parse("accepted").unwrap(), FeedbackVerdict::Accepted);
        assert_eq!(FeedbackVerdict::parse("REJECTED").unwrap(), FeedbackVerdict::Rejected);
        assert_eq!(FeedbackVerdict::parse("fixed_later").unwrap(), FeedbackVerdict::FixedLater);
        assert_eq!(FeedbackVerdict::parse("fixed-later").unwrap(), FeedbackVerdict::FixedLater);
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
}
