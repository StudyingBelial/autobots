use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

// --- telemetry schema ---

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Telemetry {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub stream_events: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_breakdown: BTreeMap<String, u64>,
}

impl Telemetry {
    pub fn is_empty(&self) -> bool {
        self.total_tokens == 0
            && self.input_tokens == 0
            && self.output_tokens == 0
            && self.tool_calls == 0
            && self.turns == 0
            && self.duration_ms == 0
            && self.stream_events == 0
    }

    pub fn merge_from(&mut self, other: &Telemetry) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        if let Some(c) = other.cost_usd {
            *self.cost_usd.get_or_insert(0.0) += c;
        }
        self.tool_calls = self.tool_calls.saturating_add(other.tool_calls);
        self.turns = self.turns.saturating_add(other.turns);
        self.duration_ms = self.duration_ms.saturating_add(other.duration_ms);
        self.duration_secs = self.duration_ms / 1000;
        self.stream_events = self.stream_events.saturating_add(other.stream_events);
        for (k, v) in &other.tool_breakdown {
            *self.tool_breakdown.entry(k.clone()).or_insert(0) += *v;
        }
    }

    pub fn ensure_totals(&mut self) {
        let computed = self
            .input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens);
        if self.total_tokens == 0 && computed > 0 {
            self.total_tokens = computed;
        }
        if self.duration_ms > 0 {
            self.duration_secs = self.duration_ms / 1000;
        } else if self.duration_secs > 0 {
            self.duration_ms = self.duration_secs.saturating_mul(1000);
        }
    }
}

// --- prompt version fingerprinting (zero external deps, FNV-1a 64-bit) ---

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

/// Computes a deterministic fingerprint for an agent's AGENTS.md and skill files.
/// Returns `"none"` if no prompt files exist.
pub fn compute_prompt_version(agent_dir: &Path, skill_paths: &[PathBuf]) -> String {
    let mut hash = FNV_OFFSET;
    let mut files_hashed = 0usize;

    let agents_md = agent_dir.join("AGENTS.md");
    if let Ok(bytes) = fs::read(&agents_md) {
        fnv1a_update(&mut hash, b"AGENTS.md\0");
        fnv1a_update(&mut hash, &bytes);
        fnv1a_update(&mut hash, b"\0");
        files_hashed += 1;
    }

    let mut sorted_skills: Vec<&PathBuf> = skill_paths.iter().collect();
    sorted_skills.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));

    for sp in sorted_skills {
        if let Ok(bytes) = fs::read(sp) {
            let label = sp.file_name().and_then(|n| n.to_str()).unwrap_or("skill");
            fnv1a_update(&mut hash, b"SKILL:");
            fnv1a_update(&mut hash, label.as_bytes());
            fnv1a_update(&mut hash, b"\0");
            fnv1a_update(&mut hash, &bytes);
            fnv1a_update(&mut hash, b"\0");
            files_hashed += 1;
        }
    }

    if files_hashed == 0 {
        "none".to_string()
    } else {
        format!("fnv1a:{:012x}", hash & 0x0000_ffff_ffff_ffff)
    }
}

// --- JSONL usage extraction helpers ---

#[derive(Debug, Default)]
struct UsageSample {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total: u64,
    cost_usd: Option<f64>,
}

impl UsageSample {
    fn has_any(&self) -> bool {
        self.input > 0
            || self.output > 0
            || self.cache_read > 0
            || self.cache_write > 0
            || self.total > 0
            || self.cost_usd.is_some()
    }

    fn apply_to(&self, t: &mut Telemetry) {
        t.input_tokens = t.input_tokens.saturating_add(self.input);
        t.output_tokens = t.output_tokens.saturating_add(self.output);
        t.cache_read_tokens = t.cache_read_tokens.saturating_add(self.cache_read);
        t.cache_write_tokens = t.cache_write_tokens.saturating_add(self.cache_write);
        let row_total = if self.total > 0 {
            self.total
        } else {
            self.input
                .saturating_add(self.output)
                .saturating_add(self.cache_read)
                .saturating_add(self.cache_write)
        };
        t.total_tokens = t.total_tokens.saturating_add(row_total);
        if let Some(c) = self.cost_usd {
            *t.cost_usd.get_or_insert(0.0) += c;
        }
    }
}

fn read_u64_keys(obj: &Value, keys: &[&str]) -> u64 {
    for k in keys {
        if let Some(v) = obj.get(*k).and_then(Value::as_u64) {
            return v;
        }
    }
    0
}

fn extract_usage(val: &Value) -> Option<UsageSample> {
    let usage = val
        .get("usage")
        .or_else(|| val.pointer("/message/usage"))
        .or_else(|| val.pointer("/data/usage"))?;
    if !usage.is_object() {
        return None;
    }
    let input = read_u64_keys(usage, &["input", "input_tokens", "prompt_tokens"]);
    let output = read_u64_keys(usage, &["output", "output_tokens", "completion_tokens"]);
    let cache_read = read_u64_keys(usage, &["cacheRead", "cache_read_tokens", "cached_tokens"]);
    let cache_write = read_u64_keys(usage, &["cacheWrite", "cache_write_tokens"]);
    let total = read_u64_keys(usage, &["totalTokens", "total_tokens"]);
    let cost_usd = usage
        .pointer("/cost/total")
        .and_then(Value::as_f64)
        .or_else(|| usage.get("cost_usd").and_then(Value::as_f64))
        .or_else(|| usage.get("cost").and_then(Value::as_f64));

    let sample = UsageSample {
        input,
        output,
        cache_read,
        cache_write,
        total,
        cost_usd,
    };
    sample.has_any().then_some(sample)
}

fn extract_tool_name(val: &Value) -> String {
    val.get("toolName")
        .or_else(|| val.get("tool_name"))
        .or_else(|| val.get("name"))
        .or_else(|| val.pointer("/tool/name"))
        .or_else(|| val.pointer("/data/toolName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

fn is_tool_start_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "tool_execution_start" | "tool_call" | "tool_use" | "tool_start"
    )
}

/// Parses a `pi --mode json` JSONL event log and combines it with wall-clock duration.
pub fn parse_events_telemetry(events_jsonl: &Path, duration_ms: u64) -> Telemetry {
    let raw = fs::read_to_string(events_jsonl).unwrap_or_default();
    parse_events_telemetry_str(&raw, duration_ms)
}

pub fn parse_events_telemetry_str(raw: &str, duration_ms: u64) -> Telemetry {
    let mut t = Telemetry {
        duration_ms,
        duration_secs: duration_ms / 1000,
        ..Telemetry::default()
    };

    let mut message_end_usage_seen = false;
    let mut turn_end_usage = Telemetry::default();
    let mut fallback_usage = Telemetry::default();
    let mut agent_end_messages_usage = Telemetry::default();
    let mut turn_start_count = 0u64;
    let mut turn_end_count = 0u64;
    let mut assistant_message_ends = 0u64;
    let mut tool_start_seen = false;
    let mut tool_end_count = 0u64;
    let mut tool_end_breakdown: BTreeMap<String, u64> = BTreeMap::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        t.stream_events = t.stream_events.saturating_add(1);

        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let role = val
            .pointer("/message/role")
            .or_else(|| val.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("");

        if event_type == "turn_start" {
            turn_start_count = turn_start_count.saturating_add(1);
        } else if event_type == "turn_end" {
            turn_end_count = turn_end_count.saturating_add(1);
            if let Some(u) = extract_usage(&val) {
                u.apply_to(&mut turn_end_usage);
            }
        }

        if is_tool_start_event(event_type) {
            tool_start_seen = true;
            t.tool_calls = t.tool_calls.saturating_add(1);
            let name = extract_tool_name(&val);
            *t.tool_breakdown.entry(name).or_insert(0) += 1;
        } else if matches!(event_type, "tool_execution_end" | "tool_result") {
            tool_end_count = tool_end_count.saturating_add(1);
            let name = extract_tool_name(&val);
            *tool_end_breakdown.entry(name).or_insert(0) += 1;
        } else if event_type == "message_end" && role == "assistant" {
            assistant_message_ends = assistant_message_ends.saturating_add(1);
            if let Some(u) = extract_usage(&val) {
                message_end_usage_seen = true;
                u.apply_to(&mut t);
            }
        } else if event_type == "agent_end" {
            if let Some(msgs) = val.get("messages").and_then(Value::as_array) {
                for m in msgs {
                    let mr = m.get("role").and_then(Value::as_str).unwrap_or("");
                    if mr == "assistant" {
                        if let Some(u) = extract_usage(m) {
                            u.apply_to(&mut agent_end_messages_usage);
                        }
                    }
                }
            }
            if let Some(u) = extract_usage(&val) {
                u.apply_to(&mut fallback_usage);
            }
        } else if !event_type.starts_with("turn_")
            && event_type != "message_end"
            && event_type != "message_update"
        {
            if let Some(u) = extract_usage(&val) {
                u.apply_to(&mut fallback_usage);
            }
        }
    }

    if !tool_start_seen && tool_end_count > 0 {
        t.tool_calls = tool_end_count;
        t.tool_breakdown = tool_end_breakdown;
    }

    if !message_end_usage_seen {
        if turn_end_usage.total_tokens > 0
            || turn_end_usage.input_tokens > 0
            || turn_end_usage.output_tokens > 0
        {
            t.merge_from(&Telemetry {
                duration_ms: 0,
                duration_secs: 0,
                stream_events: 0,
                tool_calls: 0,
                turns: 0,
                tool_breakdown: BTreeMap::new(),
                ..turn_end_usage
            });
        } else if agent_end_messages_usage.total_tokens > 0
            || agent_end_messages_usage.input_tokens > 0
            || agent_end_messages_usage.output_tokens > 0
        {
            t.merge_from(&Telemetry {
                duration_ms: 0,
                duration_secs: 0,
                stream_events: 0,
                tool_calls: 0,
                turns: 0,
                tool_breakdown: BTreeMap::new(),
                ..agent_end_messages_usage
            });
        } else {
            t.merge_from(&Telemetry {
                duration_ms: 0,
                duration_secs: 0,
                stream_events: 0,
                tool_calls: 0,
                turns: 0,
                tool_breakdown: BTreeMap::new(),
                ..fallback_usage
            });
        }
    }

    t.turns = if turn_end_count > 0 {
        turn_end_count
    } else if turn_start_count > 0 {
        turn_start_count
    } else {
        assistant_message_ends
    };

    t.ensure_totals();
    t
}

// --- live stream formatting ---

fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let collapsed: String = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn summarize_tool_args(val: &Value) -> String {
    let args = val.get("args").or_else(|| val.get("input"));
    let Some(obj) = args.and_then(Value::as_object) else {
        return String::new();
    };
    for key in [
        "path",
        "file_path",
        "filePath",
        "target",
        "command",
        "pattern",
        "query",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return truncate_single_line(trimmed, 80);
            }
        }
    }
    String::new()
}

/// Converts a single `pi --mode json` event line into a concise live progress line.
/// Returns `None` for noisy delta events (e.g. token-by-token `message_update`).
pub fn format_live_event(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return Some(format!("  | {}", truncate_single_line(trimmed, 120)));
    };
    let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    match event_type {
        "tool_execution_start" | "tool_call" | "tool_use" | "tool_start" => {
            let name = extract_tool_name(&val);
            let detail = summarize_tool_args(&val);
            if detail.is_empty() {
                Some(format!("  [tool] {name}"))
            } else {
                Some(format!("  [tool] {name}: {detail}"))
            }
        }
        "tool_execution_end" => {
            let is_err = val.get("isError").and_then(Value::as_bool).unwrap_or(false);
            if is_err {
                let name = extract_tool_name(&val);
                Some(format!("  [tool:err] {name}"))
            } else {
                None
            }
        }
        "turn_end" => {
            if let Some(u) = extract_usage(&val) {
                Some(format!(
                    "  [turn] tokens: {} in / {} out",
                    u.input, u.output
                ))
            } else {
                Some("  [turn] completed".to_string())
            }
        }
        "message_end" => {
            let role = val
                .pointer("/message/role")
                .or_else(|| val.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if role != "assistant" {
                return None;
            }
            let text = val
                .pointer("/message/content")
                .or_else(|| val.get("content"))
                .and_then(|c| {
                    if let Some(s) = c.as_str() {
                        Some(s.to_string())
                    } else if let Some(arr) = c.as_array() {
                        let parts: Vec<&str> = arr
                            .iter()
                            .filter_map(|item| item.get("text").and_then(Value::as_str))
                            .collect();
                        (!parts.is_empty()).then(|| parts.join(" "))
                    } else {
                        None
                    }
                })
                .unwrap_or_default();
            let usage_suffix = extract_usage(&val)
                .map(|u| format!(" ({} in / {} out tok)", u.input, u.output))
                .unwrap_or_default();
            let preview = truncate_single_line(&text, 100);
            if preview.is_empty() && usage_suffix.is_empty() {
                None
            } else if preview.is_empty() {
                Some(format!("  [assistant]{usage_suffix}"))
            } else {
                Some(format!("  [assistant] {preview}{usage_suffix}"))
            }
        }
        "error" => {
            let msg = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            Some(format!("  [error] {}", truncate_single_line(msg, 120)))
        }
        _ => None,
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        let mins = secs / 60;
        let rem = secs % 60;
        format!("{mins}m {rem:02}s")
    }
}

pub fn format_tokens_compact(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

// --- section 1 full job telemetry & refusal records ---

pub fn fingerprint_bytes(label: &str, bytes: &[u8]) -> String {
    let mut hash = FNV_OFFSET;
    fnv1a_update(&mut hash, label.as_bytes());
    fnv1a_update(&mut hash, b"\0");
    fnv1a_update(&mut hash, bytes);
    format!("fnv1a:{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

pub fn fingerprint_str(label: &str, text: &str) -> String {
    fingerprint_bytes(label, text.as_bytes())
}

pub fn fingerprint_files(tag: &str, paths: &[PathBuf]) -> String {
    let mut sorted: Vec<&PathBuf> = paths.iter().collect();
    sorted.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
    let mut hash = FNV_OFFSET;
    let mut count = 0usize;
    for p in sorted {
        if let Ok(bytes) = fs::read(p) {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file");
            fnv1a_update(&mut hash, tag.as_bytes());
            fnv1a_update(&mut hash, b":");
            fnv1a_update(&mut hash, name.as_bytes());
            fnv1a_update(&mut hash, b"\0");
            fnv1a_update(&mut hash, &bytes);
            fnv1a_update(&mut hash, b"\0");
            count += 1;
        }
    }
    if count == 0 {
        "none".to_string()
    } else {
        format!("fnv1a:{:012x}", hash & 0x0000_ffff_ffff_ffff)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionSnapshot {
    #[serde(default)]
    pub agent_prompt: String,
    #[serde(default)]
    pub skills: String,
    #[serde(default)]
    pub conventions: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub settings: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_version: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AttemptTelemetryRecord {
    pub attempt: u32,
    #[serde(default)]
    pub diff: String,
    #[serde(default)]
    pub checks_passed: Vec<String>,
    #[serde(default)]
    pub checks_failed: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub worker_status: String,
    #[serde(default)]
    pub security: String,
    #[serde(default)]
    pub test_result: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct JobTelemetryRecord {
    pub job_id: String,
    pub task_name: String,
    pub task_type: String,
    #[serde(default)]
    pub base_commit: String,
    #[serde(default)]
    pub project_dir: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_card: Option<crate::task_card::TaskCard>,
    #[serde(default)]
    pub acceptance_files: Vec<String>,
    #[serde(default)]
    pub context_packet: String,
    #[serde(default)]
    pub versions: VersionSnapshot,
    #[serde(default)]
    pub attempts: Vec<AttemptTelemetryRecord>,
    #[serde(default)]
    pub overall_status: String,
    #[serde(default)]
    pub security: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefusalRecord {
    pub timestamp: String,
    #[serde(default)]
    pub task_type: String,
    pub reason: String,
    #[serde(default)]
    pub card: Value,
}

pub fn normalize_failure_cause(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "unknown_failure".to_string();
    }
    if lower.contains("unsecure")
        || lower.contains("protected path")
        || lower.contains("out of bounds")
        || lower.contains("out-of-bounds")
    {
        return "security_violation".to_string();
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return "timeout".to_string();
    }
    if lower.contains("missing status") || lower.contains("no status") {
        return "missing_status".to_string();
    }
    if lower.contains("zero test") || lower.contains("0 tests") || lower.contains("no tests ran") {
        return "zero_tests".to_string();
    }
    if lower.contains("missing case") || lower.contains("required test case") {
        return "missing_test_case".to_string();
    }
    if lower.contains("public api") {
        return "public_api_change".to_string();
    }
    if lower.contains("new file") {
        return "disallowed_new_file".to_string();
    }
    if lower.contains("new depend") {
        return "disallowed_new_dependency".to_string();
    }
    if lower.contains("test failed")
        || lower.contains("exit 1")
        || lower.contains("assertion")
        || lower.contains("test_failed")
    {
        return "acceptance_test_failed".to_string();
    }
    if lower.contains("blocked") {
        return "worker_blocked".to_string();
    }
    if lower.contains("process") || lower.contains("exit code") {
        return "worker_process_error".to_string();
    }
    let slug: String = lower
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let compact: Vec<&str> = slug.split('_').filter(|s| !s.is_empty()).take(5).collect();
    if compact.is_empty() {
        "unknown_failure".to_string()
    } else {
        compact.join("_")
    }
}

pub fn write_job_telemetry(
    run_log_dir: &Path,
    record: &JobTelemetryRecord,
) -> Result<PathBuf, String> {
    fs::create_dir_all(run_log_dir).map_err(|e| {
        format!(
            "Failed to create telemetry dir {}: {e}",
            run_log_dir.display()
        )
    })?;
    let path = run_log_dir.join("telemetry.json");
    let content = serde_json::to_string_pretty(record)
        .map_err(|e| format!("Failed to serialize JobTelemetryRecord: {e}"))?;
    fs::write(&path, format!("{content}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(path)
}

pub fn load_job_telemetry(path: &Path) -> Result<JobTelemetryRecord, String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid JobTelemetryRecord in {}: {e}", path.display()))
}

fn walk_for_telemetry(dir: &Path, depth: usize, out: &mut Vec<JobTelemetryRecord>) {
    if depth > 6 {
        return;
    }
    let path = dir.join("telemetry.json");
    if path.is_file() {
        if let Ok(rec) = load_job_telemetry(&path) {
            out.push(rec);
        }
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "worktrees" | "tasks" | "stages" | "hand off") {
                continue;
            }
            walk_for_telemetry(&p, depth + 1, out);
        }
    }
}

pub fn collect_job_telemetry(logs_root: &Path) -> Vec<JobTelemetryRecord> {
    let mut out = Vec::new();
    if logs_root.is_dir() {
        walk_for_telemetry(logs_root, 0, &mut out);
    }
    out.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.job_id.cmp(&a.job_id))
    });
    out
}

pub fn refusals_path(base_dir: &Path) -> PathBuf {
    base_dir.join("refusals.jsonl")
}

pub fn record_refusal(
    base_dir: &Path,
    card: &Value,
    reason: &str,
) -> Result<RefusalRecord, String> {
    let task_type = card
        .get("task_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let rec = RefusalRecord {
        timestamp: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        task_type,
        reason: reason.trim().to_string(),
        card: card.clone(),
    };
    fs::create_dir_all(base_dir)
        .map_err(|e| format!("Failed to create base dir {}: {e}", base_dir.display()))?;
    let path = refusals_path(base_dir);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    use std::io::Write;
    let line = serde_json::to_string(&rec).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    file.flush().map_err(|e| e.to_string())?;
    Ok(rec)
}

#[allow(dead_code)]
pub fn load_refusals(base_dir: &Path) -> Vec<RefusalRecord> {
    let path = refusals_path(base_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<RefusalRecord>(l).ok())
        .collect()
}

// --- frontier delegation call & size metrics (estimates) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierMetricKind {
    Delegate,
    Result,
    Apply,
    Takeover,
}

fn default_true() -> bool {
    true
}

fn default_one_u64() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FrontierMetricEvent {
    pub timestamp: String,
    pub kind: FrontierMetricKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default)]
    pub task_type: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default = "default_one_u64")]
    pub calls: u64,
    #[serde(default)]
    pub card_chars_est: usize,
    #[serde(default)]
    pub response_chars_est: usize,
    #[serde(default)]
    pub receipt_chars_est: usize,
    #[serde(default)]
    pub worker_tokens: u64,
    #[serde(default)]
    pub worker_input_tokens: u64,
    #[serde(default)]
    pub worker_output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default = "default_true")]
    pub chars_is_estimate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn frontier_metrics_path(base_dir: &Path) -> PathBuf {
    base_dir.join("frontier_metrics.jsonl")
}

pub fn record_frontier_metric(base_dir: &Path, event: &FrontierMetricEvent) -> Result<(), String> {
    fs::create_dir_all(base_dir)
        .map_err(|e| format!("Failed to create base dir {}: {e}", base_dir.display()))?;
    let path = frontier_metrics_path(base_dir);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    use std::io::Write;
    let line = serde_json::to_string(event).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    file.flush().map_err(|e| e.to_string())
}

pub fn load_frontier_metrics(base_dir: &Path) -> Vec<FrontierMetricEvent> {
    let path = frontier_metrics_path(base_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<FrontierMetricEvent>(l).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parse_events_extracts_tokens_tools_and_turns_without_double_count() {
        let sample = r#"
{"type":"turn_start"}
{"type":"message_update","delta":"hello"}
{"type":"tool_execution_start","toolName":"read","args":{"path":"src/main.rs"}}
{"type":"tool_execution_end","toolName":"read","isError":false}
{"type":"tool_execution_start","toolName":"edit","args":{"path":"src/lib.rs"}}
{"type":"tool_execution_end","toolName":"edit","isError":false}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Updated lib."}],"usage":{"input":1000,"output":250,"cacheRead":200,"cacheWrite":50,"totalTokens":1500,"cost":{"total":0.012}}}}
{"type":"turn_end","usage":{"input":1000,"output":250,"totalTokens":1250}}
{"type":"turn_start"}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"STATUS: PASS"}],"usage":{"input":400,"output":100,"totalTokens":500,"cost":{"total":0.005}}}}
{"type":"turn_end"}
not valid json
"#;
        let t = parse_events_telemetry_str(sample, 4250);
        assert_eq!(t.input_tokens, 1400);
        assert_eq!(t.output_tokens, 350);
        assert_eq!(t.cache_read_tokens, 200);
        assert_eq!(t.cache_write_tokens, 50);
        assert_eq!(t.total_tokens, 2000);
        assert!((t.cost_usd.unwrap() - 0.017).abs() < 1e-6);
        assert_eq!(t.tool_calls, 2);
        assert_eq!(t.tool_breakdown.get("read"), Some(&1));
        assert_eq!(t.tool_breakdown.get("edit"), Some(&1));
        assert_eq!(t.turns, 2);
        assert_eq!(t.duration_ms, 4250);
        assert_eq!(t.duration_secs, 4);
        assert_eq!(t.stream_events, 11);
    }

    #[test]
    fn parse_events_falls_back_to_turn_end_and_tool_result() {
        let sample = r#"
{"type":"tool_result","name":"bash"}
{"type":"turn_end","usage":{"prompt_tokens":300,"completion_tokens":80}}
"#;
        let t = parse_events_telemetry_str(sample, 1200);
        assert_eq!(t.input_tokens, 300);
        assert_eq!(t.output_tokens, 80);
        assert_eq!(t.total_tokens, 380);
        assert_eq!(t.tool_calls, 1);
        assert_eq!(t.turns, 1);
    }

    #[test]
    fn format_live_event_skips_deltas_and_formats_key_events() {
        assert!(format_live_event(r#"{"type":"message_update","delta":"x"}"#).is_none());
        let tool = format_live_event(
            r#"{"type":"tool_execution_start","toolName":"read","args":{"path":"src/main.rs"}}"#,
        )
        .unwrap();
        assert!(tool.contains("[tool] read: src/main.rs"));

        let msg = format_live_event(
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"STATUS: PASS"}],"usage":{"input":10,"output":5}}}"#,
        )
        .unwrap();
        assert!(msg.contains("STATUS: PASS"));
        assert!(msg.contains("10 in / 5 out tok"));
    }

    #[test]
    fn prompt_version_changes_when_content_changes() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-pv-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(compute_prompt_version(&dir, &[]), "none");

        fs::write(dir.join("AGENTS.md"), "v1 instructions").unwrap();
        let v1 = compute_prompt_version(&dir, &[]);
        assert!(v1.starts_with("fnv1a:"));

        let skill = dir.join("s.md");
        fs::write(&skill, "skill a").unwrap();
        let v2 = compute_prompt_version(&dir, &[skill.clone()]);
        assert_ne!(v1, v2);

        fs::write(&skill, "skill b").unwrap();
        let v3 = compute_prompt_version(&dir, &[skill]);
        assert_ne!(v2, v3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn frontier_metrics_round_trip_preserves_estimate_flag() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-fm-{nanos}"));
        let ev = FrontierMetricEvent {
            timestamp: "2026-12-31 11:00:00".to_string(),
            kind: FrontierMetricKind::Delegate,
            job_id: Some("j__run-1".to_string()),
            task_type: "lint_fix".to_string(),
            model: "local".to_string(),
            accepted: true,
            outcome: Some("ACCEPTED".to_string()),
            calls: 1,
            card_chars_est: 123,
            response_chars_est: 456,
            receipt_chars_est: 0,
            worker_tokens: 1000,
            worker_input_tokens: 600,
            worker_output_tokens: 400,
            estimated_cost_usd: Some(0.01),
            chars_is_estimate: true,
            note: None,
        };
        record_frontier_metric(&dir, &ev).unwrap();
        let loaded = load_frontier_metrics(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], ev);
        assert!(loaded[0].chars_is_estimate);
        let _ = fs::remove_dir_all(&dir);
    }
}
