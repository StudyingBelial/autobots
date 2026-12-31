use crate::job::normalize_bound;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

// --- task card schema (strict: unknown fields rejected) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCard {
    pub task_type: String,
    pub goal: String,
    #[serde(default)]
    pub symbols: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub write_bounds: Vec<String>,
    pub accept: AcceptSpec,
    #[serde(default)]
    pub allow: AllowSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuppliedTest {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptSpec {
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub test_files: Vec<String>,
    #[serde(default)]
    pub supplied_tests: Vec<SuppliedTest>,
    #[serde(default)]
    pub cases: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowSpec {
    #[serde(default)]
    pub new_files: bool,
    #[serde(default)]
    pub new_dependency: bool,
    #[serde(default)]
    pub public_api_change: bool,
}

// --- parsing & normalization ---

pub fn parse_task_card(raw: &str) -> Result<TaskCard, String> {
    if raw.trim().is_empty() {
        return Err("Task card JSON is empty.".to_string());
    }
    let mut card: TaskCard =
        serde_json::from_str(raw).map_err(|e| format!("Invalid task card JSON: {e}"))?;
    normalize_task_card(&mut card)?;
    Ok(card)
}

pub fn load_task_card(path: &Path) -> Result<TaskCard, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read task card {}: {e}", path.display()))?;
    parse_task_card(&raw)
        .map_err(|e| format!("Invalid task card {}: {e}", path.display()))
}

pub fn normalize_task_card(card: &mut TaskCard) -> Result<(), String> {
    card.task_type = card.task_type.trim().to_string();
    if card.task_type.is_empty() {
        return Err("Task card field 'task_type' cannot be empty.".to_string());
    }
    card.goal = card.goal.trim().to_string();
    if card.goal.is_empty() {
        return Err("Task card field 'goal' cannot be empty.".to_string());
    }
    card.symbols = card
        .symbols
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    card.decisions = card
        .decisions
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut norm_bounds = Vec::new();
    for b in &card.write_bounds {
        norm_bounds.push(normalize_bound(b)?);
    }
    card.write_bounds = norm_bounds;

    card.accept.cmd = card.accept.cmd.trim().to_string();
    let mut norm_tests = Vec::new();
    for tf in &card.accept.test_files {
        norm_tests.push(normalize_bound(tf)?);
    }
    card.accept.test_files = norm_tests;

    for st in &mut card.accept.supplied_tests {
        let p = normalize_bound(&st.path)?;
        if p == "." {
            return Err("supplied_tests entry path cannot be '.'.".to_string());
        }
        st.path = p;
    }
    card.accept.cases = card
        .accept
        .cases
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_task_card_loads_and_normalizes() {
        let raw = r#"{
            "task_type": "lint_fix",
            "goal": "Clear the unused-import warnings in the parser",
            "symbols": ["parse_token"],
            "decisions": ["No new modules"],
            "write_bounds": ["./src\\parser.rs"],
            "accept": { "cmd": "cargo check --all-targets", "test_files": [] },
            "allow": { "new_files": false, "new_dependency": false, "public_api_change": false }
        }"#;
        let card = parse_task_card(raw).unwrap();
        assert_eq!(card.task_type, "lint_fix");
        assert_eq!(card.goal, "Clear the unused-import warnings in the parser");
        assert_eq!(card.symbols, vec!["parse_token"]);
        assert_eq!(card.decisions, vec!["No new modules"]);
        assert_eq!(card.write_bounds, vec!["src/parser.rs"]);
        assert_eq!(card.accept.cmd, "cargo check --all-targets");
        assert!(card.accept.test_files.is_empty());
        assert!(!card.allow.new_files);
        assert!(!card.allow.new_dependency);
        assert!(!card.allow.public_api_change);
    }

    #[test]
    fn minimal_task_card_uses_defaults() {
        let raw = r#"{
            "task_type": "boilerplate",
            "goal": "Add Default impl",
            "write_bounds": ["src/item.rs"],
            "accept": { "cmd": "cargo test" }
        }"#;
        let card = parse_task_card(raw).unwrap();
        assert!(card.symbols.is_empty());
        assert!(card.decisions.is_empty());
        assert!(card.accept.test_files.is_empty());
        assert!(!card.allow.new_files);
    }

    #[test]
    fn unknown_field_on_task_card_is_rejected() {
        let top = r#"{
            "task_type": "lint_fix",
            "goal": "Fix lint",
            "accept": { "cmd": "cargo check" },
            "extra_field": true
        }"#;
        assert!(parse_task_card(top).is_err());

        let accept = r#"{
            "task_type": "lint_fix",
            "goal": "Fix lint",
            "accept": { "cmd": "cargo check", "bogus": 1 }
        }"#;
        assert!(parse_task_card(accept).is_err());

        let allow = r#"{
            "task_type": "lint_fix",
            "goal": "Fix lint",
            "accept": { "cmd": "cargo check" },
            "allow": { "delete_repo": true }
        }"#;
        assert!(parse_task_card(allow).is_err());
    }

    #[test]
    fn missing_accept_is_rejected() {
        let raw = r#"{
            "task_type": "lint_fix",
            "goal": "Fix lint",
            "write_bounds": ["src/parser.rs"]
        }"#;
        let err = parse_task_card(raw).unwrap_err();
        assert!(err.contains("accept"), "unexpected error: {err}");
    }

    #[test]
    fn empty_task_type_or_goal_is_rejected() {
        let empty_type = r#"{
            "task_type": "   ",
            "goal": "Fix lint",
            "accept": { "cmd": "cargo check" }
        }"#;
        assert!(parse_task_card(empty_type).is_err());

        let empty_goal = r#"{
            "task_type": "lint_fix",
            "goal": "",
            "accept": { "cmd": "cargo check" }
        }"#;
        assert!(parse_task_card(empty_goal).is_err());
    }
}
