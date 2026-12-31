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
        path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "h" | "cpp" | "hpp")
    )
}

fn collect_worktree_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if p.is_dir() {
            if !should_skip_dir(name) {
                collect_worktree_files(root, &p, out);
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
        let before_ok = line[..abs].chars().next_back().map(is_ident_boundary).unwrap_or(true);
        let after_ok = line[end..].chars().next().map(is_ident_boundary).unwrap_or(true);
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
        "fn ", "struct ", "enum ", "trait ", "type ", "const ", "static ", "mod ",
        "def ", "class ", "function ", "interface ", "export ", "func ",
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
    let symbol = symbol.trim();
    if symbol.is_empty() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_worktree_files(wt_dir, wt_dir, &mut files);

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
        let dir = std::env::temp_dir().join(format!("automationjob-context-{label}-{nanos}"));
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
            let out = Command::new(&git_exe).current_dir(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "test"]);
        run(&["config", "user.email", "test@local"]);
        run(&["add", "-A"]);
        run(&["commit", "-m", "init"]);

        // Put a decoy symbol in the repo root .codegraph/ that must NOT be read.
        fs::create_dir_all(repo.join(".codegraph")).unwrap();
        fs::write(repo.join(".codegraph/decoy.rs"), "pub fn wt_only_symbol() {}\n").unwrap();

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
        assert!(task_audit.secure, "audit should remain clean: {task_audit:?}");
        assert!(task_audit.out_of_bounds_files.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
