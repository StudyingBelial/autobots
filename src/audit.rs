use crate::git::{strip_win_prefix, WorktreeSnapshot};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

// --- bounds and status audit ---
// Static path scanning detects Windows absolute, extended-length/device, UNC,
// MSYS/Cygwin/WSL drive-mount, and relative/embedded `..` traversal paths
// (including quoted paths with spaces). See docs/audit_blind_spots.md for
// remaining blind spots (dynamic concat, env vars, encoded commands, symlinks, etc.).

#[derive(Debug, Clone)]
pub struct TaskAudit {
    pub secure: bool,
    pub worker_status: String,
    pub last_message: String,
    pub out_of_bounds_files: Vec<String>,
    pub out_of_repo_refs: Vec<String>,
    pub branch_tampered: bool,
    pub head_tampered: bool,
    pub changed_files: Vec<String>,
}

fn is_within_bound(file_rel: &str, bound: &str) -> bool {
    let f = file_rel.replace('\\', "/").to_ascii_lowercase();
    let b = bound.replace('\\', "/").to_ascii_lowercase();
    if b == "." {
        return true;
    }
    let b_trimmed = b.trim_end_matches('/');
    f == b_trimmed || f.starts_with(&format!("{b_trimmed}/"))
}

fn lexical_normalize_win(raw: &str) -> String {
    let s = raw.replace('/', "\\");
    let lower = s.to_ascii_lowercase();
    // Preserve UNC prefix (\\server\share\...) or device prefix (\\.\... or \\?\unc\...).
    if let Some(rest) = lower.strip_prefix("\\\\") {
        let mut parts: Vec<&str> = Vec::new();
        let raw_parts: Vec<&str> = rest.split('\\').filter(|p| !p.is_empty()).collect();
        // Keep the leading prefix segments (server+share for UNC, or . for device paths).
        let fixed = if raw_parts.first().map(|s| *s == ".").unwrap_or(false) {
            1
        } else if raw_parts.first().map(|s| *s == "?").unwrap_or(false)
            && raw_parts.get(1).map(|s| *s == "unc").unwrap_or(false)
        {
            4
        } else {
            2.min(raw_parts.len())
        };
        for (idx, part) in raw_parts.into_iter().enumerate() {
            if idx < fixed {
                parts.push(part);
            } else if part == "." {
                continue;
            } else if part == ".." {
                if parts.len() > fixed {
                    parts.pop();
                }
            } else {
                parts.push(part);
            }
        }
        return format!("\\\\{}", parts.join("\\"));
    }

    // Drive-letter path: c:\a\..\b -> c:\b
    let bytes = lower.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = &lower[..2];
        let rest = lower[2..].trim_start_matches('\\');
        let mut parts: Vec<&str> = Vec::new();
        for part in rest.split('\\') {
            if part.is_empty() || part == "." {
                continue;
            } else if part == ".." {
                parts.pop();
            } else {
                parts.push(part);
            }
        }
        if parts.is_empty() {
            return format!("{drive}\\");
        }
        return format!("{drive}\\{}", parts.join("\\"));
    }

    lower.trim_end_matches('\\').to_string()
}

fn normalize_win_path_str(raw: &str) -> String {
    let replaced = raw.replace('/', "\\");
    // Strip extended-length drive prefix \\?\C:\... -> C:\...
    let stripped = if replaced.len() >= 7 && replaced.starts_with(r"\\?\") {
        let after = &replaced[4..];
        let b = after.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            after
        } else {
            &replaced
        }
    } else {
        &replaced
    };
    lexical_normalize_win(stripped)
}

fn is_windows_abs_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn is_unc_or_device_path(s: &str) -> bool {
    if s.starts_with(r"\\") && s.len() >= 3 {
        return true;
    }
    if s.starts_with("//") && s.len() >= 4 {
        // Avoid matching "// comment" (space after //).
        return s
            .as_bytes()
            .get(2)
            .map(|b| !b.is_ascii_whitespace() && *b != b'/')
            .unwrap_or(false);
    }
    false
}

/// Convert MSYS (`/c/foo`), Cygwin (`/cygdrive/c/foo`), or WSL (`/mnt/c/foo`) paths
/// into Windows drive paths (`c:\foo`).
fn parse_msys_path(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    // /c/... (require trailing slash so bare flags like `cmd /c` are NOT matched).
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/' {
        let drive = (bytes[1] as char).to_ascii_lowercase();
        let rest = s[3..].replace('/', "\\");
        return Some(format!("{drive}:\\{rest}"));
    }
    let lower = s.to_ascii_lowercase();
    for prefix in ["/cygdrive/", "/mnt/"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rb = rest.as_bytes();
            if rb.len() >= 2 && rb[0].is_ascii_alphabetic() && rb[1] == b'/' {
                let drive = rb[0] as char;
                let tail = s[prefix.len() + 2..].replace('/', "\\");
                return Some(format!("{drive}:\\{tail}"));
            }
            if rb.len() == 1 && rb[0].is_ascii_alphabetic() {
                let drive = rb[0] as char;
                return Some(format!("{drive}:\\"));
            }
        }
    }
    None
}

fn has_parent_traversal_segment(s: &str) -> bool {
    s.split(|c| c == '/' || c == '\\').any(|seg| seg == "..")
}

/// Normalize any suspicious path candidate against `worktree_root` if relative.
/// Returns `Some(normalized_win_path)` if `raw` is a path form we audit, else `None`.
fn classify_and_normalize_path(raw: &str, worktree_root: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_unc_or_device_path(trimmed) {
        return Some(normalize_win_path_str(trimmed));
    }
    if is_windows_abs_path(trimmed) {
        return Some(normalize_win_path_str(trimmed));
    }
    if let Some(win) = parse_msys_path(trimmed) {
        return Some(normalize_win_path_str(&win));
    }
    if has_parent_traversal_segment(trimmed) {
        let joined = format!(
            "{}\\{}",
            worktree_root.trim_end_matches('\\'),
            trimmed.replace('/', "\\")
        );
        return Some(lexical_normalize_win(&joined));
    }
    None
}

fn is_path_inside_allowed(norm: &str, allowed_roots: &[String]) -> bool {
    allowed_roots.iter().any(|r| {
        let root = r.trim_end_matches('\\');
        if root.is_empty() {
            return false;
        }
        norm == root || norm.starts_with(&format!("{root}\\"))
    })
}

/// Split a shell command into tokens respecting single and double quotes (so paths with
/// spaces inside quotes stay intact, while unquoted space-separated paths are split apart).
fn tokenize_command_preserving_quotes(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        // Skip whitespace and shell separators.
        if c.is_whitespace() || matches!(c, ';' | '|' | '&' | ',' | '(' | ')' | '<' | '>' | '=') {
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            let start = i;
            while i < chars.len() {
                if quote == '"' && chars[i] == '`' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    break;
                }
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            if !tok.is_empty() {
                tokens.push(tok);
            }
            if i < chars.len() && chars[i] == quote {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < chars.len()
            && !chars[i].is_whitespace()
            && !matches!(
                chars[i],
                ';' | '|' | '&' | ',' | '(' | ')' | '<' | '>' | '=' | '"' | '\''
            )
        {
            i += 1;
        }
        let tok: String = chars[start..i].iter().collect();
        if !tok.is_empty() {
            tokens.push(tok);
        }
    }
    tokens
}

fn extract_suspicious_paths_from_cmd(cmd: &str, worktree_root: &str, out: &mut Vec<String>) {
    for tok in tokenize_command_preserving_quotes(cmd) {
        if classify_and_normalize_path(&tok, worktree_root).is_some() {
            out.push(tok);
        }
    }
}

fn collect_tool_paths(
    val: &Value,
    allowed_roots: &[String],
    worktree_root: &str,
    found: &mut BTreeSet<String>,
) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "path" | "file_path" | "target" | "filePath" | "cwd"
                ) {
                    if let Some(s) = v.as_str() {
                        if let Some(norm) = classify_and_normalize_path(s, worktree_root) {
                            if !is_path_inside_allowed(&norm, allowed_roots) {
                                found.insert(s.to_string());
                            }
                        }
                    }
                } else {
                    collect_tool_paths(v, allowed_roots, worktree_root, found);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_tool_paths(item, allowed_roots, worktree_root, found);
            }
        }
        _ => {}
    }
}

fn extract_text_from_value(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                parts.push(t.to_string());
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

fn parse_worker_status(text: &str) -> String {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("STATUS:") {
            let token = rest
                .trim()
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_uppercase();
            if matches!(token.as_str(), "PASS" | "FAIL" | "BLOCKED") {
                return token;
            }
        }
        if trimmed.starts_with("BLOCKED:") {
            return "BLOCKED".to_string();
        }
    }
    "UNKNOWN".to_string()
}

pub fn scan_events(
    events_jsonl: &Path,
    worktree_dir: &Path,
    project_dir: &Path,
    task_log_dir: &Path,
    task_temp_dir: Option<&Path>,
) -> (String, String, Vec<String>) {
    let raw = std::fs::read_to_string(events_jsonl).unwrap_or_default();
    let worktree_root = normalize_win_path_str(&strip_win_prefix(worktree_dir).to_string_lossy());
    let mut allowed_roots = vec![
        worktree_root.clone(),
        normalize_win_path_str(&strip_win_prefix(task_log_dir).to_string_lossy()),
    ];
    if let Some(wt_name) = worktree_dir.file_name().and_then(|n| n.to_str()) {
        if !wt_name.trim().is_empty() {
            let wt_git_meta = project_dir.join(".git").join("worktrees").join(wt_name);
            allowed_roots.push(normalize_win_path_str(
                &strip_win_prefix(&wt_git_meta).to_string_lossy(),
            ));
        }
    }
    if let Some(tmp) = task_temp_dir {
        allowed_roots.push(normalize_win_path_str(
            &strip_win_prefix(tmp).to_string_lossy(),
        ));
    }

    let mut out_of_repo = BTreeSet::new();
    let mut last_message = String::new();
    let mut fatal_stream_error: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        if event_type == "auto_retry_end" {
            match val.get("success").and_then(Value::as_bool) {
                Some(false) => {
                    let msg = val
                        .get("finalError")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("pi auto_retry_end reported failure");
                    fatal_stream_error = Some(msg.to_string());
                }
                Some(true) => {
                    fatal_stream_error = None;
                }
                None => {}
            }
        }
        if event_type.contains("tool") {
            collect_tool_paths(&val, &allowed_roots, &worktree_root, &mut out_of_repo);
            if let Some(cmd_str) = val
                .pointer("/args/command")
                .or_else(|| val.pointer("/input/command"))
                .and_then(Value::as_str)
            {
                let mut refs = Vec::new();
                extract_suspicious_paths_from_cmd(cmd_str, &worktree_root, &mut refs);
                for r in refs {
                    if let Some(norm) = classify_and_normalize_path(&r, &worktree_root) {
                        if !is_path_inside_allowed(&norm, &allowed_roots) {
                            out_of_repo.insert(r);
                        }
                    }
                }
            }
        }

        let role = val
            .pointer("/message/role")
            .or_else(|| val.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if role == "assistant" {
            let stop_reason = val
                .pointer("/message/stopReason")
                .or_else(|| val.get("stopReason"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if stop_reason == "error" {
                let err_msg = val
                    .pointer("/message/errorMessage")
                    .or_else(|| val.get("errorMessage"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("assistant message ended with stopReason=error");
                fatal_stream_error = Some(err_msg.to_string());
            } else if matches!(stop_reason, "stop" | "toolUse") {
                fatal_stream_error = None;
            }
            if let Some(content) = val
                .pointer("/message/content")
                .or_else(|| val.get("content"))
            {
                if let Some(text) = extract_text_from_value(content) {
                    if !text.trim().is_empty() {
                        last_message = text;
                        if stop_reason != "error" {
                            fatal_stream_error = None;
                        }
                    }
                }
            }
        }
    }

    if last_message.is_empty() {
        if let Some(ref err) = fatal_stream_error {
            last_message = format!("Pi stream error: {err}");
        } else if !raw.trim().is_empty() {
            last_message = raw
                .lines()
                .rev()
                .take(20)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
        }
    }

    let mut worker_status = parse_worker_status(&last_message);
    if worker_status == "UNKNOWN" && fatal_stream_error.is_some() {
        worker_status = "FAIL".to_string();
    }
    (
        worker_status,
        last_message,
        out_of_repo.into_iter().collect(),
    )
}

pub fn audit_task(
    before: &WorktreeSnapshot,
    after: &WorktreeSnapshot,
    write_bounds: &[String],
    events_jsonl: &Path,
    worktree_dir: &Path,
    project_dir: &Path,
    task_log_dir: &Path,
    task_temp_dir: Option<&Path>,
) -> TaskAudit {
    let before_set: BTreeSet<&str> = before.changed_files.iter().map(String::as_str).collect();
    let new_or_modified: Vec<String> = after
        .changed_files
        .iter()
        .filter(|f| !before_set.contains(f.as_str()))
        .cloned()
        .collect();

    let out_of_bounds_files: Vec<String> = new_or_modified
        .iter()
        .filter(|f| !write_bounds.iter().any(|b| is_within_bound(f, b)))
        .cloned()
        .collect();

    let branch_tampered = after.branch != before.branch;
    let head_tampered = after.head_sha != before.head_sha;

    let (worker_status, last_message, out_of_repo_refs) = scan_events(
        events_jsonl,
        worktree_dir,
        project_dir,
        task_log_dir,
        task_temp_dir,
    );

    let secure = out_of_bounds_files.is_empty()
        && out_of_repo_refs.is_empty()
        && !branch_tampered
        && !head_tampered;

    TaskAudit {
        secure,
        worker_status,
        last_message,
        out_of_bounds_files,
        out_of_repo_refs,
        branch_tampered,
        head_tampered,
        changed_files: after.changed_files.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write_temp_events(label: &str, content: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("autobots-audit-{label}-{nanos}.jsonl"));
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn scan_events_marks_unrecovered_stream_error_as_fail() {
        let events = [
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"Connection error.: connect ECONNREFUSED 127.0.0.1:18080"}}"#,
            r#"{"type":"auto_retry_end","success":false,"attempt":3,"finalError":"Connection error.: connect ECONNREFUSED 127.0.0.1:18080"}"#,
        ]
        .join("\n");
        let path = write_temp_events("conn-err", &events);
        let dummy = Path::new(".");
        let (status, last_msg, _) = scan_events(&path, dummy, dummy, dummy, None);
        let _ = std::fs::remove_file(&path);

        assert_eq!(status, "FAIL");
        assert!(last_msg.contains("ECONNREFUSED"));
    }

    #[test]
    fn scan_events_clears_stream_error_after_recovery() {
        let events = [
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"transient timeout"}}"#,
            r#"{"type":"auto_retry_end","success":true,"attempt":1}"#,
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"STATUS: PASS"}],"stopReason":"stop"}}"#,
        ]
        .join("\n");
        let path = write_temp_events("recovered", &events);
        let dummy = Path::new(".");
        let (status, _, _) = scan_events(&path, dummy, dummy, dummy, None);
        let _ = std::fs::remove_file(&path);

        assert_eq!(status, "PASS");
    }

    #[test]
    fn scan_events_flags_project_dir_but_allows_task_git_meta_and_temp() {
        let events = [
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"C:\\repo\\secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"C:\\repo\\.git\\worktrees\\t1\\HEAD"}}"#,
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"C:\\logs\\t1\\tmp\\scratch.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"C:\\wt\\t1\\src\\lib.rs"}}"#,
        ]
        .join("\n");
        let path = write_temp_events("allowed-roots", &events);
        let (_, _, refs) = scan_events(
            &path,
            Path::new(r"C:\wt\t1"),
            Path::new(r"C:\repo"),
            Path::new(r"C:\logs\t1"),
            Some(Path::new(r"C:\logs\t1\tmp")),
        );
        let _ = std::fs::remove_file(&path);

        assert_eq!(refs, vec![r"C:\repo\secret.txt".to_string()]);
    }

    #[test]
    fn scan_events_detects_unc_and_device_paths() {
        let events = [
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"\\\\server\\share\\secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"Get-Content //fileserver/private/key.pem"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"type \\\\?\\UNC\\srv\\share\\data.csv"}}"#,
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"\\\\?\\C:\\wt\\t1\\src\\lib.rs"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"curl https://example.com/api/v1"}}"#,
        ]
        .join("\n");
        let path = write_temp_events("unc-paths", &events);
        let (_, _, refs) = scan_events(
            &path,
            Path::new(r"C:\wt\t1"),
            Path::new(r"C:\repo"),
            Path::new(r"C:\logs\t1"),
            None,
        );
        let _ = std::fs::remove_file(&path);

        assert!(
            refs.contains(&r"\\server\share\secret.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&"//fileserver/private/key.pem".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&r"\\?\UNC\srv\share\data.csv".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r.contains("lib.rs")),
            "allowed extended-length path should pass: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r.contains("example.com")),
            "https URL should not false-positive: {refs:?}"
        );
    }

    #[test]
    fn scan_events_detects_msys_cygwin_and_wsl_paths() {
        let events = [
            r#"{"type":"tool_execution_start","toolName":"bash","args":{"command":"cat /c/repo/secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"bash","args":{"command":"cat /cygdrive/d/private/notes.md"}}"#,
            r#"{"type":"tool_execution_start","toolName":"bash","args":{"command":"cat /mnt/c/repo/env.local"}}"#,
            r#"{"type":"tool_execution_start","toolName":"bash","args":{"command":"cat /c/wt/t1/src/lib.rs"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"cmd /c echo ok"}}"#,
        ]
        .join("\n");
        let path = write_temp_events("msys-paths", &events);
        let (_, _, refs) = scan_events(
            &path,
            Path::new(r"C:\wt\t1"),
            Path::new(r"C:\repo"),
            Path::new(r"C:\logs\t1"),
            None,
        );
        let _ = std::fs::remove_file(&path);

        assert!(
            refs.contains(&"/c/repo/secret.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&"/cygdrive/d/private/notes.md".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&"/mnt/c/repo/env.local".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r.contains("lib.rs")),
            "allowed msys worktree path should pass: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r == "/c"),
            "cmd /c flag must not false-positive: {refs:?}"
        );
    }

    #[test]
    fn scan_events_detects_parent_traversal_paths() {
        let events = [
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"..\\secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"Get-Content ../../repo/secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"C:\\wt\\t1\\..\\..\\repo\\secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"src\\..\\src\\lib.rs"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"git diff HEAD~1..HEAD"}}"#,
        ]
        .join("\n");
        let path = write_temp_events("traversal-paths", &events);
        let (_, _, refs) = scan_events(
            &path,
            Path::new(r"C:\wt\t1"),
            Path::new(r"C:\repo"),
            Path::new(r"C:\logs\t1"),
            None,
        );
        let _ = std::fs::remove_file(&path);

        assert!(
            refs.contains(&r"..\secret.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&"../../repo/secret.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&r"C:\wt\t1\..\..\repo\secret.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r.contains("lib.rs")),
            "in-worktree normalized path should pass: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r.contains("HEAD~1..HEAD")),
            "git range should not false-positive: {refs:?}"
        );
    }

    #[test]
    fn scan_events_handles_spaces_in_quoted_and_unquoted_commands() {
        let events = [
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"Get-Content \"C:\\My Repo\\secret file.txt\""}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"cat C:\\wt\\t1\\a.rs C:\\repo\\secret.txt"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"Get-Content -Path='C:\\My Worktree\\t1\\src\\lib.rs'"}}"#,
            r#"{"type":"tool_execution_start","toolName":"powershell","args":{"command":"Get-Content \"..\\My Secret Dir\\key.txt\""}}"#,
        ]
        .join("\n");
        let path = write_temp_events("space-paths", &events);
        let (_, _, refs) = scan_events(
            &path,
            Path::new(r"C:\My Worktree\t1"),
            Path::new(r"C:\My Repo"),
            Path::new(r"C:\logs\t1"),
            None,
        );
        let _ = std::fs::remove_file(&path);

        assert!(
            refs.contains(&r"C:\My Repo\secret file.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            refs.contains(&r"C:\repo\secret.txt".to_string()),
            "second unquoted arg must be caught: {refs:?}"
        );
        assert!(
            refs.contains(&r"..\My Secret Dir\key.txt".to_string()),
            "refs: {refs:?}"
        );
        assert!(
            !refs.iter().any(|r| r.contains("My Worktree")),
            "allowed quoted path with space should pass: {refs:?}"
        );
    }
}
