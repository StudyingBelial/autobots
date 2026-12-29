use crate::git::{strip_win_prefix, WorktreeSnapshot};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

// --- bounds and status audit ---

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

fn normalize_win_path_str(raw: &str) -> String {
    raw.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase()
}

fn is_windows_abs_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn extract_win_paths(text: &str, out: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            let prev_ok = i == 0
                || matches!(bytes[i - 1], b' ' | b'"' | b'\'' | b'(' | b'=' | b',' | b';' | b'\n' | b'\r' | b'\t');
            if prev_ok {
                let mut end = i + 3;
                while end < bytes.len()
                    && !matches!(bytes[end], b'"' | b'\'' | b'\n' | b'\r' | b'\t' | b')' | b',' | b';')
                {
                    end += 1;
                }
                if let Ok(slice) = std::str::from_utf8(&bytes[i..end]) {
                    let trimmed = slice.trim();
                    if is_windows_abs_path(trimmed) {
                        out.push(trimmed.to_string());
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn collect_tool_paths(val: &Value, allowed_roots: &[String], found: &mut BTreeSet<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(k.as_str(), "path" | "file_path" | "target" | "filePath" | "cwd") {
                    if let Some(s) = v.as_str() {
                        if is_windows_abs_path(s) {
                            let norm = normalize_win_path_str(s);
                            let inside = allowed_roots
                                .iter()
                                .any(|r| norm == *r || norm.starts_with(&format!("{r}\\")));
                            if !inside {
                                found.insert(s.to_string());
                            }
                        }
                    }
                } else {
                    collect_tool_paths(v, allowed_roots, found);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_tool_paths(item, allowed_roots, found);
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
    let mut allowed_roots = vec![
        normalize_win_path_str(&strip_win_prefix(worktree_dir).to_string_lossy()),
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
            collect_tool_paths(&val, &allowed_roots, &mut out_of_repo);
            if let Some(cmd_str) = val
                .pointer("/args/command")
                .or_else(|| val.pointer("/input/command"))
                .and_then(Value::as_str)
            {
                let mut refs = Vec::new();
                extract_win_paths(cmd_str, &mut refs);
                for r in refs {
                    let norm = normalize_win_path_str(&r);
                    let inside = allowed_roots
                        .iter()
                        .any(|root| norm == *root || norm.starts_with(&format!("{root}\\")));
                    if !inside {
                        out_of_repo.insert(r);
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
            if let Some(content) = val.pointer("/message/content").or_else(|| val.get("content")) {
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
    (worker_status, last_message, out_of_repo.into_iter().collect())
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
        let path = std::env::temp_dir().join(format!("automationjob-audit-{label}-{nanos}.jsonl"));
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
}
