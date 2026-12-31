use crate::folder::AccessConfig;
use crate::job::normalize_bound;
use crate::policy::{self, PolicyConfig};
use crate::task_card::TaskCard;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

// --- per-worktree index (step 3.1) ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexStatus {
    Initialized,
    Synced,
    Unavailable(String),
    Failed(String),
}

impl IndexStatus {
    pub fn as_label(&self) -> &'static str {
        match self {
            Self::Initialized => "initialized",
            Self::Synced => "synced",
            Self::Unavailable(_) => "unavailable",
            Self::Failed(_) => "failed",
        }
    }
}

/// Runs `codegraph init` (or `codegraph sync` when `.codegraph/` already exists)
/// strictly inside `wt_dir`. Never reads or falls back to a repo-root index.
pub fn ensure_worktree_index(wt_dir: &Path, codegraph_bin: Option<&str>) -> IndexStatus {
    let bin = codegraph_bin.unwrap_or("codegraph");
    let already_initialized = wt_dir.join(".codegraph").is_dir();
    let subcmd = if already_initialized { "sync" } else { "init" };

    let out = match Command::new(bin).arg(subcmd).current_dir(wt_dir).output() {
        Ok(o) => o,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return IndexStatus::Unavailable(format!("'{bin}' not found on PATH"));
        }
        Err(e) => {
            return IndexStatus::Failed(format!("failed to invoke '{bin} {subcmd}': {e}"));
        }
    };

    if out.status.success() {
        if already_initialized {
            IndexStatus::Synced
        } else {
            IndexStatus::Initialized
        }
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        IndexStatus::Failed(format!("'{bin} {subcmd}' exited non-zero: {detail}"))
    }
}

// --- worktree-scoped symbol & source discovery ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolHit {
    pub path: String,
    pub line: usize,
    pub signature: String,
    pub source_snippet: String,
}

fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".codegraph" | "target" | "node_modules" | "dist" | "build" | "__pycache__"
    )
}

fn is_source_file(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "h" | "cpp" | "hpp")
    )
}

fn collect_worktree_files(
    root: &Path,
    dir: &Path,
    access: Option<&AccessConfig>,
    out: &mut Vec<PathBuf>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let rel = to_rel_slash(root, &p);
        if access.is_some_and(|a| a.is_hidden(&rel)) {
            continue;
        }
        if p.is_dir() {
            if !should_skip_dir(name) {
                collect_worktree_files(root, &p, access, out);
            }
        } else if p.is_file() {
            out.push(p);
        }
    }
}

fn to_rel_slash(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_ident_boundary(ch: char) -> bool {
    !(ch.is_ascii_alphanumeric() || ch == '_')
}

fn contains_identifier(line: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = line[start..].find(ident) {
        let abs = start + pos;
        let end = abs + ident.len();
        let before_ok = line[..abs]
            .chars()
            .next_back()
            .map(is_ident_boundary)
            .unwrap_or(true);
        let after_ok = line[end..]
            .chars()
            .next()
            .map(is_ident_boundary)
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        start = abs + ident.len();
    }
    false
}

fn is_definition_line(line: &str, symbol: &str) -> bool {
    let t = line.trim();
    if t.starts_with("//") || t.starts_with('#') || t.starts_with('*') || t.starts_with("/*") {
        return false;
    }
    let keywords = [
        "fn ",
        "struct ",
        "enum ",
        "trait ",
        "type ",
        "const ",
        "static ",
        "mod ",
        "def ",
        "class ",
        "function ",
        "interface ",
        "export ",
        "func ",
    ];
    if !contains_identifier(t, symbol) {
        return false;
    }
    keywords.iter().any(|kw| {
        if let Some(idx) = t.find(kw) {
            let after_kw = &t[idx + kw.len()..];
            after_kw.starts_with(symbol)
                && after_kw[symbol.len()..]
                    .chars()
                    .next()
                    .map(is_ident_boundary)
                    .unwrap_or(true)
        } else {
            false
        }
    })
}

fn extract_snippet(lines: &[&str], start_idx: usize, max_lines: usize) -> String {
    let end = (start_idx + max_lines).min(lines.len());
    lines[start_idx..end].join("\n")
}

/// Finds definitions of `symbol` strictly inside `wt_dir`, ignoring `.codegraph/` and `.git/`.
/// Results are sorted deterministically by `(path, line)`.
pub fn find_symbol_in_worktree(wt_dir: &Path, symbol: &str) -> Vec<SymbolHit> {
    find_symbol_in_worktree_with_access(wt_dir, symbol, None)
}

pub fn find_symbol_in_worktree_with_access(
    wt_dir: &Path,
    symbol: &str,
    access: Option<&AccessConfig>,
) -> Vec<SymbolHit> {
    let symbol = symbol.trim();
    if symbol.is_empty() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_worktree_files(wt_dir, wt_dir, access, &mut files);

    let mut hits = Vec::new();
    for path in files {
        if !is_source_file(&path) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        let rel = to_rel_slash(wt_dir, &path);
        for (idx, line) in lines.iter().enumerate() {
            if is_definition_line(line, symbol) {
                hits.push(SymbolHit {
                    path: rel.clone(),
                    line: idx + 1,
                    signature: line.trim().to_string(),
                    source_snippet: extract_snippet(&lines, idx, 25),
                });
            }
        }
    }

    hits.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));
    hits
}

// --- context packet builder (step 3.2) ---

pub const DEFAULT_CONTEXT_TOKEN_BUDGET: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextConfig {
    pub token_budget: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            token_budget: DEFAULT_CONTEXT_TOKEN_BUDGET,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerSignature {
    pub path: String,
    pub line: usize,
    pub symbol: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConventionFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPacket {
    pub markdown: String,
    pub estimated_tokens: usize,
    pub budget: usize,
    pub symbol_sources: Vec<SymbolHit>,
    pub caller_signatures: Vec<CallerSignature>,
    pub affected_tests: Vec<String>,
    pub conventions: Vec<ConventionFile>,
}

pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.len().div_ceil(4)
    }
}

fn is_signature_header(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("fn ")
        || t.starts_with("pub fn ")
        || t.starts_with("pub(crate) fn ")
        || t.starts_with("async fn ")
        || t.starts_with("pub async fn ")
        || t.starts_with("def ")
        || t.starts_with("async def ")
        || t.starts_with("function ")
        || t.starts_with("export function ")
        || t.starts_with("func ")
}

fn is_test_path(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || file_name.starts_with("test_")
        || file_name.contains("_test.")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
}

#[allow(dead_code)]
pub fn find_caller_signatures(wt_dir: &Path, symbols: &[String]) -> Vec<CallerSignature> {
    find_caller_signatures_with_access(wt_dir, symbols, None)
}

pub fn find_caller_signatures_with_access(
    wt_dir: &Path,
    symbols: &[String],
    access: Option<&AccessConfig>,
) -> Vec<CallerSignature> {
    let mut clean_symbols: Vec<&str> = symbols
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    clean_symbols.sort();
    clean_symbols.dedup();
    if clean_symbols.is_empty() {
        return Vec::new();
    }

    let mut files = Vec::new();
    collect_worktree_files(wt_dir, wt_dir, access, &mut files);

    let mut callers = Vec::new();
    let mut seen = BTreeSet::new();
    for path in files {
        if !is_source_file(&path) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        let rel = to_rel_slash(wt_dir, &path);

        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || trimmed.starts_with('#') {
                continue;
            }
            for sym in &clean_symbols {
                if !contains_identifier(trimmed, sym) || is_definition_line(trimmed, sym) {
                    continue;
                }
                let sig = (0..=idx)
                    .rev()
                    .find_map(|k| {
                        is_signature_header(lines[k]).then(|| lines[k].trim().to_string())
                    })
                    .unwrap_or_else(|| trimmed.to_string());
                let key = (rel.clone(), idx + 1, (*sym).to_string());
                if seen.insert(key) {
                    callers.push(CallerSignature {
                        path: rel.clone(),
                        line: idx + 1,
                        symbol: (*sym).to_string(),
                        signature: sig,
                    });
                }
            }
        }
    }

    callers.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    callers
}

#[allow(dead_code)]
pub fn find_affected_tests(wt_dir: &Path, card: &TaskCard) -> Vec<String> {
    find_affected_tests_with_access(wt_dir, card, None)
}

pub fn find_affected_tests_with_access(
    wt_dir: &Path,
    card: &TaskCard,
    access: Option<&AccessConfig>,
) -> Vec<String> {
    let mut tests = BTreeSet::new();
    for tf in &card.accept.test_files {
        let t = tf.trim().replace('\\', "/");
        if !t.is_empty() {
            tests.insert(t);
        }
    }
    for st in &card.accept.supplied_tests {
        let t = st.path.trim().replace('\\', "/");
        if !t.is_empty() {
            tests.insert(t);
        }
    }

    let symbols: Vec<&str> = card
        .symbols
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !symbols.is_empty() {
        let mut files = Vec::new();
        collect_worktree_files(wt_dir, wt_dir, access, &mut files);
        for path in files {
            let rel = to_rel_slash(wt_dir, &path);
            if !is_test_path(&rel) {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&path) {
                if symbols.iter().any(|sym| contains_identifier(&content, sym)) {
                    tests.insert(rel);
                }
            }
        }
    }

    tests.into_iter().collect()
}

pub fn load_project_conventions(wt_dir: &Path) -> Vec<ConventionFile> {
    const CANDIDATES: &[&str] = &[
        "AGENTS.md",
        "CLAUDE.md",
        "CONTRIBUTING.md",
        "rustfmt.toml",
        ".editorconfig",
    ];
    let mut out = Vec::new();
    for rel in CANDIDATES {
        let full = wt_dir.join(rel);
        if full.is_file() {
            if let Ok(content) = fs::read_to_string(&full) {
                let normalized = content.replace("\r\n", "\n");
                out.push(ConventionFile {
                    path: (*rel).to_string(),
                    content: normalized,
                });
            }
        }
    }
    out
}

/// Builds a deterministic context packet for a delegated task strictly from `wt_dir`.
/// Refuses the task if the full packet exceeds `cfg.token_budget`; never silently truncates.
pub fn build_context_packet(
    wt_dir: &Path,
    card: &TaskCard,
    cfg: &ContextConfig,
) -> Result<ContextPacket, String> {
    build_context_packet_with_access(wt_dir, card, cfg, None)
}

pub fn build_context_packet_with_access(
    wt_dir: &Path,
    card: &TaskCard,
    cfg: &ContextConfig,
    access: Option<&AccessConfig>,
) -> Result<ContextPacket, String> {
    let mut sorted_symbols: Vec<String> = card
        .symbols
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    sorted_symbols.sort();
    sorted_symbols.dedup();

    let mut symbol_sources = Vec::new();
    let mut seen_hits = BTreeSet::new();
    for sym in &sorted_symbols {
        for hit in find_symbol_in_worktree_with_access(wt_dir, sym, access) {
            if seen_hits.insert((hit.path.clone(), hit.line)) {
                symbol_sources.push(hit);
            }
        }
    }
    symbol_sources.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));

    let caller_signatures = find_caller_signatures_with_access(wt_dir, &sorted_symbols, access);
    let affected_tests = find_affected_tests_with_access(wt_dir, card, access);
    let conventions = load_project_conventions(wt_dir);

    let mut sorted_bounds = card.write_bounds.clone();
    sorted_bounds.sort();
    sorted_bounds.dedup();

    let mut md = String::new();
    md.push_str("# Context Packet\n\n");

    md.push_str("## Task Card\n\n```json\n");
    let card_json = serde_json::to_string_pretty(card)
        .map_err(|e| format!("failed to serialize task card: {e}"))?;
    md.push_str(&card_json);
    md.push_str("\n```\n\n");

    md.push_str("## Write Bounds\n\n");
    if sorted_bounds.is_empty() {
        md.push_str("- (none)\n");
    } else {
        for b in &sorted_bounds {
            md.push_str(&format!("- `{b}`\n"));
        }
    }
    md.push('\n');

    md.push_str("## Symbol Source\n\n");
    if symbol_sources.is_empty() {
        md.push_str("(no matching symbol definitions found in worktree)\n\n");
    } else {
        for hit in &symbol_sources {
            md.push_str(&format!(
                "### `{}:{}`\n\n```\n{}\n```\n\n",
                hit.path, hit.line, hit.source_snippet
            ));
        }
    }

    md.push_str("## Caller Signatures\n\n");
    if caller_signatures.is_empty() {
        md.push_str("(no callers found in worktree)\n\n");
    } else {
        for c in &caller_signatures {
            md.push_str(&format!(
                "- `{}:{}` ({}) — `{}`\n",
                c.path, c.line, c.symbol, c.signature
            ));
        }
        md.push('\n');
    }

    md.push_str("## Affected Tests\n\n");
    if affected_tests.is_empty() {
        md.push_str("(none identified)\n\n");
    } else {
        for t in &affected_tests {
            md.push_str(&format!("- `{t}`\n"));
        }
        md.push('\n');
    }

    md.push_str("## Project Conventions\n\n");
    if conventions.is_empty() {
        md.push_str("(no convention files found)\n");
    } else {
        for c in &conventions {
            md.push_str(&format!("### `{}`\n\n{}\n\n", c.path, c.content.trim_end()));
        }
    }

    let estimated_tokens = estimate_tokens(&md);
    if estimated_tokens > cfg.token_budget {
        return Err(format!(
            "refused: context packet exceeds budget ({estimated_tokens} > {} tokens); refusing without truncation",
            cfg.token_budget
        ));
    }

    Ok(ContextPacket {
        markdown: md,
        estimated_tokens,
        budget: cfg.token_budget,
        symbol_sources,
        caller_signatures,
        affected_tests,
        conventions,
    })
}

// --- BLOCKED: NEEDS <path> scope expansion (step 3.3) ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsDecision {
    Grant { path: String },
    NeedsDecision { reason: String },
}

pub fn parse_blocked_needs(message: &str) -> Option<String> {
    for line in message.lines() {
        let trimmed = line.trim();
        let prefix = "blocked: needs ";
        if trimmed.len() > prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let rest = trimmed[prefix.len()..]
                .trim()
                .trim_matches(|c| matches!(c, '`' | '"' | '\'' | ',' | ';'));
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn parent_module_dir(rel_path: &str) -> &str {
    match rel_path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

/// Evaluates a worker's `BLOCKED: NEEDS <path>` request.
/// Grants it only once, inside the same module as an existing write bound,
/// within `policy.max_files`, and not matching any risk pattern.
pub fn evaluate_needs_request(
    requested_raw: &str,
    current_bounds: &[String],
    policy: &PolicyConfig,
    already_granted: bool,
) -> NeedsDecision {
    if already_granted {
        return NeedsDecision::NeedsDecision {
            reason: "already granted one scope expansion for this task".to_string(),
        };
    }

    let norm = match normalize_bound(requested_raw) {
        Ok(p) if p != "." => p,
        Ok(_) => {
            return NeedsDecision::NeedsDecision {
                reason: "requested path '.' is unbounded".to_string(),
            };
        }
        Err(e) => {
            return NeedsDecision::NeedsDecision {
                reason: format!("invalid requested path '{requested_raw}': {e}"),
            };
        }
    };

    if current_bounds
        .iter()
        .any(|b| b.replace('\\', "/").eq_ignore_ascii_case(&norm))
    {
        return NeedsDecision::NeedsDecision {
            reason: format!("requested path '{norm}' is already in write_bounds"),
        };
    }

    if let Some(matched) = policy::matches_risk_pattern(&norm, &policy.risk_patterns) {
        return NeedsDecision::NeedsDecision {
            reason: format!("requested path '{norm}' matches risk pattern '{matched}'"),
        };
    }

    let req_dir = parent_module_dir(&norm);
    let same_module = current_bounds.iter().any(|b| {
        let b_norm = b.replace('\\', "/");
        let b_trimmed = b_norm.trim_end_matches('/');
        parent_module_dir(b_trimmed).eq_ignore_ascii_case(req_dir)
    });
    if !same_module {
        return NeedsDecision::NeedsDecision {
            reason: format!("requested path '{norm}' is outside the current module"),
        };
    }

    let mut unique: BTreeSet<String> = current_bounds
        .iter()
        .map(|b| {
            b.replace('\\', "/")
                .trim_end_matches('/')
                .to_ascii_lowercase()
        })
        .collect();
    unique.insert(norm.to_ascii_lowercase());
    if unique.len() > policy.max_files {
        return NeedsDecision::NeedsDecision {
            reason: format!(
                "adding '{norm}' would reach {} files (limit: {})",
                unique.len(),
                policy.max_files
            ),
        };
    }

    NeedsDecision::Grant { path: norm }
}

// --- companion file suggestions from past BLOCKED: NEEDS <path> expansions ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionExpansionRecord {
    pub timestamp: String,
    pub job_id: String,
    pub task_type: String,
    pub base_bounds: Vec<String>,
    pub requested_path: String,
    pub granted: bool,
}

pub fn companion_expansions_path(base_dir: &Path) -> PathBuf {
    base_dir.join("companion_expansions.jsonl")
}

pub fn record_companion_expansion(
    base_dir: &Path,
    record: &CompanionExpansionRecord,
) -> Result<(), String> {
    fs::create_dir_all(base_dir)
        .map_err(|e| format!("Failed to create base dir {}: {e}", base_dir.display()))?;
    let path = companion_expansions_path(base_dir);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    use std::io::Write;
    let line = serde_json::to_string(record).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    file.flush().map_err(|e| e.to_string())
}

pub fn load_companion_expansions(base_dir: &Path) -> Vec<CompanionExpansionRecord> {
    let path = companion_expansions_path(base_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<CompanionExpansionRecord>(l).ok())
        .collect()
}

fn norm_cmp_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// Suggest companion files based on past `BLOCKED: NEEDS <path>` expansions whose
/// base bounds overlapped `write_bounds`. Read-only suggestions: never widens write access.
pub fn suggest_companion_files(
    records: &[CompanionExpansionRecord],
    write_bounds: &[String],
    max_suggestions: usize,
) -> Vec<String> {
    if records.is_empty() || write_bounds.is_empty() || max_suggestions == 0 {
        return Vec::new();
    }
    let current_set: BTreeSet<String> = write_bounds.iter().map(|b| norm_cmp_path(b)).collect();
    let mut scores: BTreeMap<String, (usize, String)> = BTreeMap::new();

    for rec in records {
        let overlaps = rec
            .base_bounds
            .iter()
            .any(|b| current_set.contains(&norm_cmp_path(b)));
        if !overlaps {
            continue;
        }
        let req_raw = rec.requested_path.trim().replace('\\', "/");
        let req_norm = norm_cmp_path(&req_raw);
        if req_norm.is_empty() || current_set.contains(&req_norm) {
            continue;
        }
        let weight = if rec.granted { 2 } else { 1 };
        let entry = scores.entry(req_norm).or_insert_with(|| (0, req_raw));
        entry.0 += weight;
    }

    let mut ranked: Vec<(usize, String)> = scores.into_values().collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked
        .into_iter()
        .take(max_suggestions)
        .map(|(_, path)| path)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit;
    use crate::git;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-context-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ensure_worktree_index_reports_unavailable_when_binary_missing() {
        let dir = make_temp_dir("missing-bin");
        let status = ensure_worktree_index(&dir, Some("definitely-missing-codegraph-bin"));
        assert!(matches!(status, IndexStatus::Unavailable(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn symbol_added_in_worktree_is_found_and_audit_stays_clean() {
        let dir = make_temp_dir("wt-symbol");
        let repo = dir.join("repo");
        let wts = dir.join("worktrees");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join(".gitignore"), ".codegraph/\n").unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn base() -> i32 { 1 }\n").unwrap();

        let git_exe = PathBuf::from("git");
        let run = |args: &[&str]| {
            let out = Command::new(&git_exe)
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "test"]);
        run(&["config", "user.email", "test@local"]);
        run(&["add", "-A"]);
        run(&["commit", "-m", "init"]);

        // Put a decoy symbol in the repo root .codegraph/ that must NOT be read.
        fs::create_dir_all(repo.join(".codegraph")).unwrap();
        fs::write(
            repo.join(".codegraph/decoy.rs"),
            "pub fn wt_only_symbol() {}\n",
        )
        .unwrap();

        let job_branch = git::create_job_branch(&git_exe, &repo, "demo", "main", 1).unwrap();
        let (_tb, wt_dir) =
            git::create_task_worktree(&git_exe, &repo, &wts, &job_branch, &job_branch, "t1", 1)
                .unwrap();

        // Simulate a per-worktree .codegraph/ index directory.
        fs::create_dir_all(wt_dir.join(".codegraph")).unwrap();
        fs::write(wt_dir.join(".codegraph/index.sqlite"), "dummy").unwrap();

        let before = git::snapshot_worktree(&git_exe, &wt_dir).unwrap();
        assert!(before.changed_files.is_empty());

        // Add a new symbol in the worktree within write_bounds.
        fs::write(
            wt_dir.join("src/lib.rs"),
            "pub fn base() -> i32 { 1 }\npub fn wt_only_symbol() -> i32 { 42 }\n",
        )
        .unwrap();

        // Wait: ensure it's found strictly in the worktree.
        let hits = find_symbol_in_worktree(&wt_dir, "wt_only_symbol");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/lib.rs");
        assert_eq!(hits[0].line, 2);

        // And repo-root decoy is not found when searching repo (skipping .codegraph/).
        assert!(find_symbol_in_worktree(&repo, "wt_only_symbol").is_empty());

        let after = git::snapshot_worktree(&git_exe, &wt_dir).unwrap();
        assert_eq!(after.changed_files, vec!["src/lib.rs".to_string()]);

        let events = dir.join("events.jsonl");
        fs::write(
            &events,
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"STATUS: PASS"}]}}"#,
        )
        .unwrap();
        let task_audit = audit::audit_task(
            &before,
            &after,
            &["src/lib.rs".to_string()],
            &events,
            &wt_dir,
            &repo,
            &dir,
            None,
        );
        assert!(
            task_audit.secure,
            "audit should remain clean: {task_audit:?}"
        );
        assert!(task_audit.out_of_bounds_files.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    fn sample_card() -> TaskCard {
        use crate::task_card::{AcceptSpec, AllowSpec};
        TaskCard {
            task_type: "lint_fix".to_string(),
            goal: "Update parse_token cleanly".to_string(),
            symbols: vec!["parse_token".to_string()],
            decisions: vec!["Keep signature unchanged".to_string()],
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

    #[test]
    fn context_packet_is_deterministic_and_complete() {
        let dir = make_temp_dir("packet-det");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::write(
            dir.join("AGENTS.md"),
            "Always run cargo test before finishing.\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/parser.rs"),
            "pub fn parse_token(s: &str) -> &str {\n    s.trim()\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/main.rs"),
            "pub fn run_all() {\n    let _ = crate::parser::parse_token(\"hi\");\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("tests/parser_test.rs"),
            "#[test]\nfn parses() { assert_eq!(parse_token(\" x \"), \"x\"); }\n",
        )
        .unwrap();

        let card = sample_card();
        let cfg = ContextConfig::default();
        let p1 = build_context_packet(&dir, &card, &cfg).unwrap();
        let p2 = build_context_packet(&dir, &card, &cfg).unwrap();

        assert_eq!(p1.markdown, p2.markdown);
        assert_eq!(p1.estimated_tokens, p2.estimated_tokens);
        assert!(p1.markdown.contains("## Task Card"));
        assert!(p1.markdown.contains("## Write Bounds"));
        assert!(p1.markdown.contains("## Symbol Source"));
        assert!(p1.markdown.contains("## Caller Signatures"));
        assert!(p1.markdown.contains("## Affected Tests"));
        assert!(p1.markdown.contains("## Project Conventions"));
        assert!(p1.markdown.contains("pub fn parse_token"));
        assert!(p1.markdown.contains("pub fn run_all()"));
        assert!(p1.markdown.contains("tests/parser_test.rs"));
        assert!(p1.markdown.contains("Always run cargo test"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_packet_refuses_when_over_budget_without_truncation() {
        let dir = make_temp_dir("packet-budget");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/parser.rs"), "pub fn parse_token() {}\n").unwrap();

        let card = sample_card();
        let tiny_cfg = ContextConfig { token_budget: 20 };
        let err = build_context_packet(&dir, &card, &tiny_cfg).unwrap_err();
        assert!(err.contains("exceeds budget"), "unexpected error: {err}");
        assert!(
            err.contains("without truncation"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocked_needs_grants_once_inside_module_and_within_limit() {
        let policy = PolicyConfig::default();
        let bounds = vec!["src/parser.rs".to_string()];

        assert_eq!(
            parse_blocked_needs("I am stuck.\nBLOCKED: NEEDS `src/lexer.rs`\n"),
            Some("src/lexer.rs".to_string())
        );
        assert_eq!(parse_blocked_needs("STATUS: PASS"), None);

        let granted = evaluate_needs_request("src/lexer.rs", &bounds, &policy, false);
        assert_eq!(
            granted,
            NeedsDecision::Grant {
                path: "src/lexer.rs".to_string()
            }
        );

        // Second request is refused -> NEEDS_DECISION.
        let second = evaluate_needs_request("src/tokens.rs", &bounds, &policy, true);
        assert!(
            matches!(second, NeedsDecision::NeedsDecision { reason } if reason.contains("already granted"))
        );
    }

    #[test]
    fn blocked_needs_returns_needs_decision_outside_module_over_limit_or_risky() {
        let policy = PolicyConfig::default();

        // Outside module.
        let cross_mod = evaluate_needs_request(
            "src/other/helper.rs",
            &["src/parser/mod.rs".to_string()],
            &policy,
            false,
        );
        assert!(
            matches!(cross_mod, NeedsDecision::NeedsDecision { reason } if reason.contains("outside the current module"))
        );

        // Exceeds file limit (default 3).
        let over_limit = evaluate_needs_request(
            "src/d.rs",
            &[
                "src/a.rs".to_string(),
                "src/b.rs".to_string(),
                "src/c.rs".to_string(),
            ],
            &policy,
            false,
        );
        assert!(
            matches!(over_limit, NeedsDecision::NeedsDecision { reason } if reason.contains("limit: 3"))
        );

        // Risk path.
        let risky = evaluate_needs_request(
            "src/auth.rs",
            &["src/parser.rs".to_string()],
            &policy,
            false,
        );
        assert!(
            matches!(risky, NeedsDecision::NeedsDecision { reason } if reason.contains("risk pattern"))
        );

        // Invalid path traversal.
        let invalid = evaluate_needs_request(
            "../outside.rs",
            &["src/parser.rs".to_string()],
            &policy,
            false,
        );
        assert!(matches!(invalid, NeedsDecision::NeedsDecision { .. }));
    }

    #[test]
    fn companion_file_suggestions_rank_history_and_exclude_existing_bounds() {
        let dir = make_temp_dir("companion-suggest");
        let base_bounds = vec!["src/parser.rs".to_string()];

        record_companion_expansion(
            &dir,
            &CompanionExpansionRecord {
                timestamp: "2026-12-31 10:00:00".to_string(),
                job_id: "j__run-1".to_string(),
                task_type: "pattern_edit".to_string(),
                base_bounds: base_bounds.clone(),
                requested_path: "src/lexer.rs".to_string(),
                granted: true,
            },
        )
        .unwrap();
        record_companion_expansion(
            &dir,
            &CompanionExpansionRecord {
                timestamp: "2026-12-31 10:01:00".to_string(),
                job_id: "j__run-2".to_string(),
                task_type: "pattern_edit".to_string(),
                base_bounds: base_bounds.clone(),
                requested_path: "src/tokens.rs".to_string(),
                granted: false,
            },
        )
        .unwrap();
        record_companion_expansion(
            &dir,
            &CompanionExpansionRecord {
                timestamp: "2026-12-31 10:02:00".to_string(),
                job_id: "j__run-3".to_string(),
                task_type: "pattern_edit".to_string(),
                base_bounds: vec!["src/unrelated.rs".to_string()],
                requested_path: "src/other.rs".to_string(),
                granted: true,
            },
        )
        .unwrap();

        let loaded = load_companion_expansions(&dir);
        assert_eq!(loaded.len(), 3);

        // Suggests src/lexer.rs first (granted weight=2) then src/tokens.rs (weight=1), ignoring unrelated.
        let s1 = suggest_companion_files(&loaded, &["src/parser.rs".to_string()], 5);
        assert_eq!(
            s1,
            vec!["src/lexer.rs".to_string(), "src/tokens.rs".to_string()]
        );

        // Already-included files are excluded.
        let s2 = suggest_companion_files(
            &loaded,
            &["src/parser.rs".to_string(), "src/lexer.rs".to_string()],
            5,
        );
        assert_eq!(s2, vec!["src/tokens.rs".to_string()]);

        // Verify read-only: suggestions respect max_suggestions.
        let s3 = suggest_companion_files(&loaded, &["src/parser.rs".to_string()], 1);
        assert_eq!(s3, vec!["src/lexer.rs".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_paths_are_excluded_from_context_packet() {
        let dir = make_temp_dir("hidden-access");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("vendor")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn target_fn() -> i32 { 1 }\n").unwrap();
        fs::write(
            dir.join("vendor/dep.rs"),
            "pub fn target_fn() -> i32 { 2 }\n",
        )
        .unwrap();

        let mut card = sample_card();
        card.symbols = vec!["target_fn".to_string()];
        let access = AccessConfig::default();

        let packet =
            build_context_packet_with_access(&dir, &card, &ContextConfig::default(), Some(&access))
                .unwrap();
        assert_eq!(packet.symbol_sources.len(), 1);
        assert_eq!(packet.symbol_sources[0].path, "src/lib.rs");
        assert!(!packet.markdown.contains("vendor/dep.rs"));

        let _ = fs::remove_dir_all(&dir);
    }
}
