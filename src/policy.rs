use crate::task_card::TaskCard;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

// --- configurable delegation eligibility policy ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub allowed_types: Vec<String>,
    pub max_files: usize,
    pub risk_patterns: Vec<String>,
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
        return Eligibility::Refused(
            "refused: missing accept.cmd (no machine check)".to_string(),
        );
    }

    // 3. Explicit, bounded write scope within configurable file limit.
    if card.write_bounds.is_empty() {
        return Eligibility::Refused(
            "refused: write_bounds is empty".to_string(),
        );
    }
    let mut unique_files = BTreeSet::new();
    for bound in &card.write_bounds {
        let norm = bound.replace('\\', "/").trim().trim_end_matches('/').to_string();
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
    for path in card.write_bounds.iter().chain(card.accept.test_files.iter()) {
        if let Some(matched) = matches_risk_pattern(path, &policy.risk_patterns) {
            return Eligibility::Refused(single_line(format!(
                "refused: path '{path}' matches risk pattern '{matched}'"
            )));
        }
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
        assert!(!reason.contains('\n') && !reason.contains('\r'), "must be one line: {reason:?}");
        assert!(
            reason.contains(expected_substr),
            "expected '{expected_substr}' in '{reason}'"
        );
    }

    #[test]
    fn allowed_types_pass_eligibility() {
        let policy = PolicyConfig::default();
        for t in ["boilerplate", "lint_fix", "tests_from_cases", "pattern_edit"] {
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
}
