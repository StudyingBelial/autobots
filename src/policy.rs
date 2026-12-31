use crate::task_card::TaskCard;
use crate::trust::{FeedbackVerdict, LedgerEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

// --- configurable delegation eligibility policy ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPolicyConfig {
    #[serde(default = "default_history_enabled")]
    pub enabled: bool,
    #[serde(default = "default_history_min_sample")]
    pub min_sample: usize,
    #[serde(default = "default_history_max_failure_pct")]
    pub max_failure_pct: u8,
    #[serde(default = "default_history_window")]
    pub window: usize,
}

fn default_history_enabled() -> bool {
    true
}
fn default_history_min_sample() -> usize {
    5
}
fn default_history_max_failure_pct() -> u8 {
    70
}
fn default_history_window() -> usize {
    20
}

impl Default for HistoryPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: default_history_enabled(),
            min_sample: default_history_min_sample(),
            max_failure_pct: default_history_max_failure_pct(),
            window: default_history_window(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub allowed_types: Vec<String>,
    pub max_files: usize,
    pub risk_patterns: Vec<String>,
    #[serde(default)]
    pub history: HistoryPolicyConfig,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            allowed_types: vec![
                "boilerplate".to_string(),
                "lint_fix".to_string(),
                "tests_from_cases".to_string(),
                "pattern_edit".to_string(),
            ],
            max_files: 3,
            risk_patterns: vec![
                "auth".to_string(),
                "concurrency".to_string(),
                "migrations".to_string(),
                "sandbox".to_string(),
                "audit".to_string(),
            ],
            history: HistoryPolicyConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    Refused(String),
}

impl Eligibility {
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Eligible => None,
            Self::Refused(r) => Some(r.as_str()),
        }
    }
}

fn single_line(msg: String) -> String {
    msg.replace(['\r', '\n'], " ").trim().to_string()
}

pub fn matches_risk_pattern(rel_path: &str, risk_patterns: &[String]) -> Option<String> {
    let norm = rel_path.replace('\\', "/").to_ascii_lowercase();
    let trimmed = norm.trim_start_matches("./");
    let tokens: Vec<&str> = trimmed
        .split(|c: char| matches!(c, '/' | '.' | '_' | '-'))
        .filter(|t| !t.is_empty())
        .collect();

    for pattern in risk_patterns {
        let p = pattern.replace('\\', "/").trim().to_ascii_lowercase();
        let p_trimmed = p.trim_matches('/');
        if p_trimmed.is_empty() {
            continue;
        }
        if p_trimmed.contains('/') {
            if trimmed == p_trimmed
                || trimmed.starts_with(&format!("{p_trimmed}/"))
                || trimmed.contains(&format!("/{p_trimmed}/"))
                || trimmed.ends_with(&format!("/{p_trimmed}"))
            {
                return Some(pattern.clone());
            }
        } else if tokens.iter().any(|tok| *tok == p_trimmed) {
            return Some(pattern.clone());
        }
    }
    None
}

pub fn check_eligibility(card: &TaskCard, policy: &PolicyConfig) -> Eligibility {
    // 1. Allowed task type.
    let task_type = card.task_type.trim();
    let type_allowed = policy
        .allowed_types
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(task_type));
    if !type_allowed {
        return Eligibility::Refused(single_line(format!(
            "refused: task_type '{task_type}' is not eligible (allowed: {})",
            policy.allowed_types.join(", ")
        )));
    }

    // 2. Machine-checkable acceptance command required.
    if card.accept.cmd.trim().is_empty() {
        return Eligibility::Refused("refused: missing accept.cmd (no machine check)".to_string());
    }

    // 3. Explicit, bounded write scope within configurable file limit.
    if card.write_bounds.is_empty() {
        return Eligibility::Refused("refused: write_bounds is empty".to_string());
    }
    let mut unique_files = BTreeSet::new();
    for bound in &card.write_bounds {
        let norm = bound
            .replace('\\', "/")
            .trim()
            .trim_end_matches('/')
            .to_string();
        if norm.is_empty() || norm == "." {
            return Eligibility::Refused(
                "refused: write_bounds cannot be unbounded '.'".to_string(),
            );
        }
        unique_files.insert(norm.to_ascii_lowercase());
    }
    if unique_files.len() > policy.max_files {
        return Eligibility::Refused(single_line(format!(
            "refused: {} files in write_bounds exceeds limit of {}",
            unique_files.len(),
            policy.max_files
        )));
    }

    // 4. Risk list check on write_bounds and accept.test_files.
    for path in card
        .write_bounds
        .iter()
        .chain(card.accept.test_files.iter())
    {
        if let Some(matched) = matches_risk_pattern(path, &policy.risk_patterns) {
            return Eligibility::Refused(single_line(format!(
                "refused: path '{path}' matches risk pattern '{matched}'"
            )));
        }
    }

    Eligibility::Eligible
}

/// Decline task types that keep failing in recent history once `min_sample` is reached,
/// unless `override_history` is explicitly set.
pub fn check_history_eligibility(
    task_type: &str,
    entries: &[LedgerEntry],
    cfg: &HistoryPolicyConfig,
    override_history: bool,
) -> Eligibility {
    if !cfg.enabled || override_history {
        return Eligibility::Eligible;
    }
    let target = task_type.trim();
    if target.is_empty() {
        return Eligibility::Eligible;
    }

    // Track any negative post-hoc feedback (rejected / fixed_later) per job_id.
    let mut bad_jobs: BTreeSet<String> = BTreeSet::new();
    let mut good_jobs: HashMap<String, bool> = HashMap::new();
    for entry in entries {
        if let LedgerEntry::Feedback(fb) = entry {
            if fb.task_type.trim().eq_ignore_ascii_case(target) {
                let key = fb.job_id.trim().to_ascii_lowercase();
                match fb.verdict {
                    FeedbackVerdict::Rejected | FeedbackVerdict::FixedLater => {
                        bad_jobs.insert(key);
                    }
                    FeedbackVerdict::Accepted => {
                        good_jobs.entry(key).or_insert(true);
                    }
                }
            }
        }
    }

    let mut recent: Vec<bool> = Vec::new();
    for entry in entries {
        if let LedgerEntry::Run(r) = entry {
            if r.task_type.trim().eq_ignore_ascii_case(target) {
                let jid = r.job_id.trim().to_ascii_lowercase();
                let failed = !r.outcome.eq_ignore_ascii_case("PASSED") || bad_jobs.contains(&jid);
                recent.push(failed);
            }
        }
    }

    let window = cfg.window.max(1);
    let slice = if recent.len() > window {
        &recent[recent.len() - window..]
    } else {
        &recent[..]
    };

    let sample = slice.len();
    if sample < cfg.min_sample {
        return Eligibility::Eligible;
    }
    let failures = slice.iter().filter(|f| **f).count();
    let fail_pct = (failures * 100) / sample;
    if fail_pct >= cfg.max_failure_pct as usize {
        return Eligibility::Refused(single_line(format!(
            "refused: task_type '{target}' failed {failures}/{sample} recent runs ({fail_pct}% >= {}% threshold); pass override_history=true to force",
            cfg.max_failure_pct
        )));
    }
    Eligibility::Eligible
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_card::{AcceptSpec, AllowSpec};

    fn base_card(task_type: &str) -> TaskCard {
        TaskCard {
            task_type: task_type.to_string(),
            goal: "Do bounded change".to_string(),
            symbols: vec!["parse_token".to_string()],
            decisions: vec!["Keep existing API".to_string()],
            write_bounds: vec!["src/parser.rs".to_string()],
            accept: AcceptSpec {
                cmd: "cargo test parser".to_string(),
                test_files: vec!["tests/parser_test.rs".to_string()],
                supplied_tests: vec![],
                cases: vec![],
            },
            allow: AllowSpec::default(),
        }
    }

    fn assert_refused_one_line(res: &Eligibility, expected_substr: &str) {
        let reason = res.reason().expect("expected refusal");
        assert!(
            !reason.contains('\n') && !reason.contains('\r'),
            "must be one line: {reason:?}"
        );
        assert!(
            reason.contains(expected_substr),
            "expected '{expected_substr}' in '{reason}'"
        );
    }

    #[test]
    fn allowed_types_pass_eligibility() {
        let policy = PolicyConfig::default();
        for t in [
            "boilerplate",
            "lint_fix",
            "tests_from_cases",
            "pattern_edit",
        ] {
            assert!(check_eligibility(&base_card(t), &policy).is_eligible());
        }
    }

    #[test]
    fn disallowed_task_type_is_refused() {
        let policy = PolicyConfig::default();
        let res = check_eligibility(&base_card("feature_redesign"), &policy);
        assert_refused_one_line(&res, "task_type 'feature_redesign'");
    }

    #[test]
    fn missing_machine_check_is_refused() {
        let policy = PolicyConfig::default();
        let mut card = base_card("lint_fix");
        card.accept.cmd = "   ".to_string();
        let res = check_eligibility(&card, &policy);
        assert_refused_one_line(&res, "no machine check");
    }

    #[test]
    fn file_count_limit_is_enforced_and_configurable() {
        let mut policy = PolicyConfig::default();
        let mut card = base_card("pattern_edit");
        card.write_bounds = vec![
            "src/a.rs".to_string(),
            "src/b.rs".to_string(),
            "src/c.rs".to_string(),
        ];
        assert_eq!(check_eligibility(&card, &policy), Eligibility::Eligible);

        card.write_bounds.push("src/d.rs".to_string());
        let res = check_eligibility(&card, &policy);
        assert_refused_one_line(&res, "exceeds limit of 3");

        policy.max_files = 4;
        assert_eq!(check_eligibility(&card, &policy), Eligibility::Eligible);
    }

    #[test]
    fn unbounded_or_empty_write_bounds_is_refused() {
        let policy = PolicyConfig::default();
        let mut card = base_card("lint_fix");
        card.write_bounds = vec![];
        assert_refused_one_line(&check_eligibility(&card, &policy), "empty");

        card.write_bounds = vec![".".to_string()];
        assert_refused_one_line(&check_eligibility(&card, &policy), "unbounded");
    }

    #[test]
    fn risk_paths_are_refused_without_false_positives() {
        let policy = PolicyConfig::default();
        for risky in [
            "src/auth/login.rs",
            "src/user_auth.rs",
            "src/concurrency/pool.rs",
            "db/migrations/001_init.sql",
            "src/sandbox.rs",
            "src/audit.rs",
        ] {
            let mut card = base_card("lint_fix");
            card.write_bounds = vec![risky.to_string()];
            assert_refused_one_line(&check_eligibility(&card, &policy), "risk pattern");
        }

        // Also check accept.test_files.
        let mut card = base_card("tests_from_cases");
        card.accept.test_files = vec!["tests/auth_flow.rs".to_string()];
        assert_refused_one_line(&check_eligibility(&card, &policy), "auth");

        // Token-boundary match avoids false positive on 'author.rs'.
        let mut safe = base_card("lint_fix");
        safe.write_bounds = vec!["src/author.rs".to_string()];
        assert_eq!(check_eligibility(&safe, &policy), Eligibility::Eligible);
    }

    #[test]
    fn history_eligibility_respects_min_sample_reason_and_override() {
        use crate::trust::{FeedbackLedgerEntry, RunLedgerEntry};
        let cfg = HistoryPolicyConfig {
            enabled: true,
            min_sample: 4,
            max_failure_pct: 75,
            window: 10,
        };
        let mk_run = |id: &str, t: &str, outcome: &str| {
            LedgerEntry::Run(RunLedgerEntry {
                timestamp: "2026-12-31 00:00:00".to_string(),
                job_id: id.to_string(),
                task_name: "task".to_string(),
                task_type: t.to_string(),
                model: "local".to_string(),
                outcome: outcome.to_string(),
                retries: 0,
                worker_tokens: 10,
                receipt_size: 20,
                risk_flag: false,
                review_level: "full".to_string(),
            })
        };

        // Below min_sample (3 < 4): still eligible even with 100% failures.
        let small = vec![
            mk_run("j1", "lint_fix", "RETURNED"),
            mk_run("j2", "lint_fix", "RETURNED"),
            mk_run("j3", "lint_fix", "RETURNED"),
        ];
        assert!(check_history_eligibility("lint_fix", &small, &cfg, false).is_eligible());

        // At min_sample with 3/4 failed (75% >= 75%): refused with reason.
        let mut bad = small;
        bad.push(mk_run("j4", "lint_fix", "PASSED"));
        let res = check_history_eligibility("lint_fix", &bad, &cfg, false);
        assert_refused_one_line(&res, "3/4 recent runs (75% >= 75% threshold)");
        assert_refused_one_line(&res, "override_history=true");

        // Override allows it through.
        assert!(check_history_eligibility("lint_fix", &bad, &cfg, true).is_eligible());

        // Per-task-type isolation.
        assert!(check_history_eligibility("boilerplate", &bad, &cfg, false).is_eligible());

        // Rejected feedback flips a PASSED run to failure.
        let mut flipped = vec![
            mk_run("p1", "pattern_edit", "PASSED"),
            mk_run("p2", "pattern_edit", "PASSED"),
            mk_run("p3", "pattern_edit", "PASSED"),
            mk_run("p4", "pattern_edit", "PASSED"),
            LedgerEntry::Feedback(FeedbackLedgerEntry {
                timestamp: "2026-12-31 01:00:00".to_string(),
                job_id: "p1".to_string(),
                task_type: "pattern_edit".to_string(),
                verdict: FeedbackVerdict::Rejected,
                reason: Some("broke caller".to_string()),
                commit_sha: None,
            }),
            LedgerEntry::Feedback(FeedbackLedgerEntry {
                timestamp: "2026-12-31 01:01:00".to_string(),
                job_id: "p2".to_string(),
                task_type: "pattern_edit".to_string(),
                verdict: FeedbackVerdict::FixedLater,
                reason: Some("reverted".to_string()),
                commit_sha: None,
            }),
            LedgerEntry::Feedback(FeedbackLedgerEntry {
                timestamp: "2026-12-31 01:02:00".to_string(),
                job_id: "p3".to_string(),
                task_type: "pattern_edit".to_string(),
                verdict: FeedbackVerdict::Rejected,
                reason: Some("bad edge case".to_string()),
                commit_sha: None,
            }),
        ];
        let f_res = check_history_eligibility("pattern_edit", &flipped, &cfg, false);
        assert_refused_one_line(&f_res, "3/4 recent runs");

        // Windowing recovers when recent runs succeed.
        for i in 5..=14 {
            flipped.push(mk_run(&format!("p{i}"), "pattern_edit", "PASSED"));
        }
        assert!(check_history_eligibility("pattern_edit", &flipped, &cfg, false).is_eligible());
    }
}
