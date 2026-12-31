// --- secret detection and redaction ---

const REDACTED: &str = "[REDACTED]";

const SAFE_ENV_NAMES: &[&str] = &[
    "KEY",
    "PUBLIC_KEY",
    "SSH_AUTH_SOCK",
    "CARGO_TARGET_DIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "NODE_PATH",
    "NODE_OPTIONS",
    "TEMP",
    "TMP",
    "TMPDIR",
];

pub fn is_secret_env_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if upper.is_empty() || SAFE_ENV_NAMES.contains(&upper.as_str()) {
        return false;
    }
    if upper.starts_with("AUTOBOTS_") {
        return upper.contains("SECRET")
            || upper.contains("TOKEN")
            || upper.contains("KEY")
            || upper.contains("PASSWORD");
    }
    upper.ends_with("_KEY")
        || upper.ends_with("_APIKEY")
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_SECRET")
        || upper.ends_with("_PASSWORD")
        || upper.ends_with("_PASSWD")
        || upper.ends_with("_CREDENTIAL")
        || upper.ends_with("_CREDENTIALS")
        || matches!(
            upper.as_str(),
            "OPENAI_API_KEY"
                | "ANTHROPIC_API_KEY"
                | "GEMINI_API_KEY"
                | "GOOGLE_API_KEY"
                | "AZURE_OPENAI_API_KEY"
                | "AWS_ACCESS_KEY_ID"
                | "AWS_SECRET_ACCESS_KEY"
                | "AWS_SESSION_TOKEN"
                | "GH_TOKEN"
                | "GITHUB_TOKEN"
                | "GITLAB_TOKEN"
                | "HF_TOKEN"
                | "HUGGING_FACE_HUB_TOKEN"
                | "NPM_TOKEN"
                | "PYPI_API_TOKEN"
                | "CARGO_REGISTRY_TOKEN"
                | "SLACK_BOT_TOKEN"
                | "DISCORD_TOKEN"
                | "STRIPE_API_KEY"
                | "DATABASE_URL"
        )
        || upper.contains("SECRET_KEY")
        || upper.contains("ACCESS_TOKEN")
        || upper.contains("AUTH_TOKEN")
        || upper.contains("PRIVATE_KEY")
        || upper.contains("PASSWORD")
}

pub fn extra_secrets_from_api_key(api_key: &str) -> Vec<String> {
    let trimmed = api_key.trim();
    if trimmed.len() < 6 {
        return Vec::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "local" | "none" | "dummy" | "test" | "empty" | "unused" | "no-key" | "sk-local"
    ) {
        return Vec::new();
    }
    vec![trimmed.to_string()]
}

pub fn mask_secret(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return "(unset)".to_string();
    }
    if extra_secrets_from_api_key(trimmed).is_empty() {
        return trimmed.to_string();
    }
    REDACTED.to_string()
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=')
}

fn is_boundary_before(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    !bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_'
}

fn redact_prefixes(input: &str) -> String {
    const PREFIXES: &[(&str, usize)] = &[
        ("github_pat_", 12),
        ("sk-proj-", 10),
        ("sk-ant-", 10),
        ("sk-", 16),
        ("ghp_", 12),
        ("gho_", 12),
        ("ghu_", 12),
        ("ghs_", 12),
        ("ghr_", 12),
        ("hf_", 12),
        ("AKIA", 16),
        ("ASIA", 16),
        ("AIza", 20),
        ("xoxb-", 10),
        ("xoxp-", 10),
        ("xoxa-", 10),
        ("xoxr-", 10),
        ("xoxs-", 10),
    ];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let mut matched = None;
        if is_boundary_before(bytes, i) {
            for &(prefix, min_tail) in PREFIXES {
                if bytes[i..].starts_with(prefix.as_bytes()) {
                    let mut end = i + prefix.len();
                    while end < bytes.len() && is_token_char(bytes[end]) {
                        end += 1;
                    }
                    let tail_len = end - (i + prefix.len());
                    if tail_len >= min_tail {
                        let akia_ok = !matches!(prefix, "AKIA" | "ASIA")
                            || (tail_len == 16
                                && bytes[i + prefix.len()..end]
                                    .iter()
                                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
                        if akia_ok {
                            matched = Some((prefix, end));
                            break;
                        }
                    }
                }
            }
        }

        if let Some((_, end)) = matched {
            out.push_str(REDACTED);
            i = end;
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_bearer(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if is_boundary_before(bytes, i) && lower[i..].starts_with("bearer ") {
            let token_start = i + 7;
            let mut ws = token_start;
            while ws < bytes.len() && bytes[ws] == b' ' {
                ws += 1;
            }
            let mut end = ws;
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            let tok = &input[ws..end];
            if tok.len() >= 8 && tok != REDACTED && tok != "REDACTED" {
                out.push_str(&input[i..ws]);
                out.push_str(REDACTED);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_sensitive_kv_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "api_key"
            | "apikey"
            | "api-key"
            | "token"
            | "access_token"
            | "auth_token"
            | "refresh_token"
            | "secret"
            | "client_secret"
            | "password"
            | "passwd"
            | "authorization"
    ) || lower.ends_with("_api_key")
        || lower.ends_with("_token")
        || lower.ends_with("_secret")
        || lower.ends_with("_password")
}

fn redact_kv_pairs(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if is_boundary_before(bytes, i) && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            let key_start = i;
            let mut key_end = i;
            while key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric() || matches!(bytes[key_end], b'_' | b'-'))
            {
                key_end += 1;
            }
            let key = &input[key_start..key_end];
            if is_sensitive_kv_key(key) {
                let mut p = key_end;
                let mut quoted_key = false;
                if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
                    quoted_key = true;
                    p += 1;
                }
                while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < bytes.len() && matches!(bytes[p], b'=' | b':') {
                    let sep_end = p + 1;
                    let mut v_start = sep_end;
                    while v_start < bytes.len() && matches!(bytes[v_start], b' ' | b'\t') {
                        v_start += 1;
                    }
                    let quote = if v_start < bytes.len() && matches!(bytes[v_start], b'"' | b'\'') {
                        let q = bytes[v_start];
                        v_start += 1;
                        Some(q)
                    } else {
                        None
                    };
                    let _ = quoted_key;
                    let mut v_end = v_start;
                    while v_end < bytes.len() {
                        let b = bytes[v_end];
                        if let Some(q) = quote {
                            if b == q {
                                break;
                            }
                        } else if matches!(
                            b,
                            b' ' | b'\t'
                                | b'\r'
                                | b'\n'
                                | b','
                                | b';'
                                | b')'
                                | b']'
                                | b'}'
                                | b'"'
                                | b'\''
                        ) {
                            break;
                        }
                        v_end += 1;
                    }
                    let val = &input[v_start..v_end];
                    let val_lower = val.to_ascii_lowercase();
                    let skip = val.len() < 6
                        || val == REDACTED
                        || val.starts_with('[')
                        || val.starts_with('$')
                        || val.starts_with('%')
                        || matches!(
                            val_lower.as_str(),
                            "local" | "none" | "dummy" | "test" | "false" | "true"
                        );
                    if !skip {
                        out.push_str(&input[key_start..v_start]);
                        out.push_str(REDACTED);
                        i = v_end;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn redact_secrets(text: &str, extra_secrets: &[String]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut s = text.to_string();
    for secret in extra_secrets {
        let trimmed = secret.trim();
        if trimmed.len() >= 6 && s.contains(trimmed) {
            s = s.replace(trimmed, REDACTED);
        }
    }
    let s = redact_bearer(&s);
    let s = redact_prefixes(&s);
    redact_kv_pairs(&s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_secret_env_vars_without_blocking_runtime_vars() {
        assert!(is_secret_env_name("OPENAI_API_KEY"));
        assert!(is_secret_env_name("GITHUB_TOKEN"));
        assert!(is_secret_env_name("HF_TOKEN"));
        assert!(is_secret_env_name("MY_SERVICE_PASSWORD"));
        assert!(is_secret_env_name("AWS_SECRET_ACCESS_KEY"));
        assert!(is_secret_env_name("CARGO_REGISTRY_TOKEN"));
        assert!(!is_secret_env_name("PATH"));
        assert!(!is_secret_env_name("USERPROFILE"));
        assert!(!is_secret_env_name("CARGO_HOME"));
        assert!(!is_secret_env_name("TEMP"));
        assert!(!is_secret_env_name("AUTOBOTS_JOB_ID"));
    }

    #[test]
    fn redacts_tokens_bearer_kv_and_configured_api_key() {
        let extra = extra_secrets_from_api_key("my-custom-secret-key-123");
        let raw = concat!(
            "Authorization: Bearer abcDEF1234567890\n",
            "openai=sk-1234567890abcdefghij\n",
            "gh=ghp_1234567890abcdef\n",
            "hf=hf_abcdef1234567890\n",
            "aws=AKIAIOSFODNN7EXAMPLE\n",
            "json={\"api_key\": \"supersecret99\", \"model\": \"qwen\"}\n",
            "cfg=my-custom-secret-key-123\n",
            "safe=local\n"
        );
        let out = redact_secrets(raw, &extra);
        assert!(!out.contains("abcDEF1234567890"));
        assert!(!out.contains("sk-1234567890abcdefghij"));
        assert!(!out.contains("ghp_1234567890abcdef"));
        assert!(!out.contains("hf_abcdef1234567890"));
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!out.contains("supersecret99"));
        assert!(!out.contains("my-custom-secret-key-123"));
        assert!(out.contains("\"model\": \"qwen\""));
        assert!(out.contains("safe=local"));
    }
}
