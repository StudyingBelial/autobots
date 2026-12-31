use crate::folder::AccessConfig;
use crate::git;
use crate::sandbox::{self, RunResult};
use crate::task_card::{AcceptSpec, AllowSpec, SuppliedTest, TaskCard};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

// --- early task card validation (paths, command, sandboxed supplied-test fail-first) ---

fn ensure_within_root(
    root_canon: &Path,
    candidate: &Path,
    label: &str,
    raw: &str,
) -> Result<(), String> {
    if candidate.exists() {
        let canon = candidate
            .canonicalize()
            .map_err(|e| format!("refused: failed to resolve {label} '{raw}': {e}"))?;
        if !canon.starts_with(root_canon) {
            return Err(format!("refused: {label} '{raw}' escapes repository root"));
        }
        return Ok(());
    }
    let mut anc = candidate;
    while let Some(parent) = anc.parent() {
        if parent.exists() {
            let canon = parent
                .canonicalize()
                .map_err(|e| format!("refused: failed to resolve {label} '{raw}': {e}"))?;
            if !canon.starts_with(root_canon) {
                return Err(format!("refused: {label} '{raw}' escapes repository root"));
            }
            return Ok(());
        }
        anc = parent;
    }
    Ok(())
}

/// Validate `write_bounds`, `accept.test_files`, and `accept.supplied_tests` paths against `project_dir`
/// before any model starts or runs.
pub fn validate_card_paths(project_dir: &Path, card: &TaskCard) -> Result<(), String> {
    let root_canon = project_dir
        .canonicalize()
        .map_err(|e| format!("refused: failed to resolve project_dir: {e}"))?;

    for bound in &card.write_bounds {
        let rel = bound.replace('\\', "/");
        let target = project_dir.join(&rel);
        ensure_within_root(&root_canon, &target, "write_bounds", bound)?;
        if !target.exists() && !card.allow.new_files {
            return Err(format!(
                "refused: write_bounds path '{bound}' does not exist (set allow.new_files=true to create new files)"
            ));
        }
    }

    for tf in &card.accept.test_files {
        let rel = tf.replace('\\', "/");
        let target = project_dir.join(&rel);
        ensure_within_root(&root_canon, &target, "accept.test_files", tf)?;
        if !target.exists() {
            return Err(format!(
                "refused: accept.test_files path '{tf}' does not exist"
            ));
        }
    }

    for st in &card.accept.supplied_tests {
        let rel = st.path.replace('\\', "/");
        let target = project_dir.join(&rel);
        ensure_within_root(&root_canon, &target, "accept.supplied_tests", &st.path)?;
    }

    Ok(())
}

fn has_balanced_quotes(cmd: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                if i + 1 < chars.len() && chars[i + 1] == '\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if in_double {
            if c == '`' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if c == '"' {
                in_double = false;
            }
        } else if c == '\'' {
            in_single = true;
        } else if c == '"' {
            in_double = true;
        }
        i += 1;
    }
    !in_single && !in_double
}

fn first_command_token(cmd: &str) -> Option<String> {
    let mut s = cmd.trim_start();
    if let Some(rest) = s.strip_prefix('&') {
        s = rest.trim_start();
    }
    if s.is_empty() {
        return None;
    }
    let first = s.chars().next()?;
    if first == '"' || first == '\'' {
        let end = s[1..].find(first)?;
        Some(s[1..1 + end].to_string())
    } else {
        let tok = s
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&'))
            .next()
            .unwrap_or("");
        (!tok.is_empty()).then(|| tok.to_string())
    }
}

fn is_shell_builtin_or_cmdlet(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with('$') {
        return true;
    }
    if matches!(
        lower.as_str(),
        "echo"
            | "cd"
            | "dir"
            | "ls"
            | "cat"
            | "type"
            | "exit"
            | "if"
            | "for"
            | "foreach"
            | "while"
            | "switch"
            | "try"
            | "throw"
            | "return"
            | "true"
            | "false"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "write-output"
            | "write-host"
            | "write-error"
            | "test-path"
            | "get-childitem"
            | "get-content"
            | "select-string"
            | "set-location"
            | "push-location"
            | "pop-location"
            | "measure-object"
            | "invoke-expression"
            | "invoke-command"
    ) {
        return true;
    }
    // PowerShell Verb-Noun cmdlet pattern (e.g. Get-Item, Start-Process).
    if let Some((verb, noun)) = lower.split_once('-') {
        if !verb.is_empty()
            && !noun.is_empty()
            && verb.chars().all(|c| c.is_ascii_alphabetic())
            && noun.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return matches!(
                verb,
                "get"
                    | "set"
                    | "test"
                    | "new"
                    | "remove"
                    | "start"
                    | "stop"
                    | "invoke"
                    | "select"
                    | "where"
                    | "foreach"
                    | "write"
                    | "read"
                    | "out"
                    | "measure"
                    | "compare"
                    | "assert"
                    | "format"
                    | "convertto"
                    | "convertfrom"
            );
        }
    }
    false
}

fn executable_exists(project_dir: &Path, token: &str) -> bool {
    if is_shell_builtin_or_cmdlet(token) {
        return true;
    }
    let as_path = Path::new(token);
    if token.contains('/') || token.contains('\\') || as_path.is_absolute() {
        let candidate = if as_path.is_absolute() {
            as_path.to_path_buf()
        } else {
            project_dir.join(as_path)
        };
        return candidate.is_file();
    }
    let exts: Vec<String> = env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD;.PS1".to_string())
        .split(';')
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    let has_ext = as_path.extension().is_some();
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            if has_ext && dir.join(token).is_file() {
                return true;
            }
            for ext in &exts {
                if dir.join(format!("{token}{ext}")).is_file() {
                    return true;
                }
            }
            if dir.join(token).is_file() {
                return true;
            }
        }
    }
    false
}

/// Validate `accept.cmd` syntax and leading executable before any model starts.
pub fn validate_accept_cmd(project_dir: &Path, cmd: &str) -> Result<(), String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err("refused: missing accept.cmd (no machine check)".to_string());
    }
    if !has_balanced_quotes(trimmed) {
        return Err("refused: accept.cmd has unbalanced quotes".to_string());
    }
    let Some(tok) = first_command_token(trimmed) else {
        return Err("refused: accept.cmd has no executable command".to_string());
    };
    if !executable_exists(project_dir, &tok) {
        return Err(format!("refused: accept.cmd executable '{tok}' not found"));
    }
    Ok(())
}

struct TempWorktreeGuard<'a> {
    git_exe: &'a Path,
    repo: &'a Path,
    wt_dir: PathBuf,
    temp_root: PathBuf,
}

impl Drop for TempWorktreeGuard<'_> {
    fn drop(&mut self) {
        let wt_str = self.wt_dir.to_string_lossy().to_string();
        let _ = git::git_cmd(
            self.git_exe,
            self.repo,
            &["worktree", "remove", "--force", &wt_str],
        );
        let _ = git::git_cmd(self.git_exe, self.repo, &["worktree", "prune"]);
        let _ = fs::remove_dir_all(&self.temp_root);
    }
}

/// Stage supplied tests into a temporary detached worktree and verify `accept.cmd` fails first
/// inside the sandbox before starting any model. Always cleans up the temp worktree.
pub fn check_supplied_tests_fail_first_sandboxed(
    git_exe: &Path,
    project_dir: &Path,
    card: &TaskCard,
    timeout: Duration,
    extra_secrets: &[String],
) -> Result<(), String> {
    if card.accept.supplied_tests.is_empty() {
        return Ok(());
    }
    let stamp = chrono::Local::now().timestamp_nanos_opt().unwrap_or(0);
    let temp_root = env::temp_dir().join(format!(
        "autobots_precheck_{}_{}",
        std::process::id(),
        stamp
    ));
    let wt_dir = temp_root.join("wt");
    let logs_dir = temp_root.join("logs");
    let tmp_dir = temp_root.join("tmp");
    fs::create_dir_all(&logs_dir)
        .map_err(|e| format!("refused: failed to create precheck log dir: {e}"))?;
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("refused: failed to create precheck tmp dir: {e}"))?;

    let wt_str = wt_dir.to_string_lossy().to_string();
    let add = git::git_cmd(
        git_exe,
        project_dir,
        &["worktree", "add", "--detach", &wt_str, "HEAD"],
    )?;
    if !add.success {
        let _ = fs::remove_dir_all(&temp_root);
        return Err(format!(
            "refused: failed to create precheck worktree: {}",
            add.stderr.trim()
        ));
    }
    let _guard = TempWorktreeGuard {
        git_exe,
        repo: project_dir,
        wt_dir: wt_dir.clone(),
        temp_root: temp_root.clone(),
    };

    stage_supplied_tests(git_exe, &wt_dir, &card.accept.supplied_tests)
        .map_err(|e| format!("refused: failed to stage supplied tests for precheck: {e}"))?;

    let stdout_log = logs_dir.join("precheck_stdout.log");
    let stderr_log = logs_dir.join("precheck_stderr.log");
    let pre_res = sandbox::run_powershell_cmd(
        &card.accept.cmd,
        &wt_dir,
        timeout,
        &stdout_log,
        &stderr_log,
        false,
        Some(&tmp_dir),
        extra_secrets,
    )
    .map_err(|e| format!("refused: precheck command failed to execute: {e}"))?;

    match pre_res.exit_code {
        None if !pre_res.timed_out => {
            return Err("refused: precheck command exited without a status code".to_string());
        }
        Some(code) if (code as u32) >= 0xC000_0000 => {
            return Err(format!(
                "refused: precheck command crashed with NTSTATUS 0x{:08X}",
                code as u32
            ));
        }
        _ => {}
    }

    evaluate_pre_worker(&card.task_type, &card.accept, &pre_res)
        .map_err(|e| format!("refused: {e}"))
}

// --- protected path classification ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedViolation {
    pub path: String,
    pub change: String,
    pub category: &'static str,
}

fn norm_rel(raw: &str) -> String {
    let s = raw.replace('\\', "/");
    let s = s.trim();
    let s = s.strip_prefix("./").unwrap_or(s);
    s.trim_end_matches('/').to_ascii_lowercase()
}

fn paths_overlap(a: &str, b: &str) -> bool {
    let na = norm_rel(a);
    let nb = norm_rel(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == "." || nb == "." || na == nb {
        return true;
    }
    na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/"))
}

pub fn effective_test_files(accept: &AcceptSpec) -> Vec<String> {
    let mut out = BTreeSet::new();
    for tf in &accept.test_files {
        let n = norm_rel(tf);
        if !n.is_empty() {
            out.insert(n);
        }
    }
    for st in &accept.supplied_tests {
        let n = norm_rel(&st.path);
        if !n.is_empty() {
            out.insert(n);
        }
    }
    out.into_iter().collect()
}

/// Refuse tasks where acceptance tests share a file or directory bound with what the worker edits.
pub fn check_test_write_overlap(
    write_bounds: &[String],
    accept_test_files: &[String],
) -> Result<(), String> {
    for bound in write_bounds {
        for test_file in accept_test_files {
            if paths_overlap(bound, test_file) {
                return Err(format!(
                    "refused: acceptance test '{test_file}' overlaps write_bounds entry '{bound}'"
                ));
            }
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub fn classify_protected_path(
    rel_path: &str,
    accept_test_files: &[String],
) -> Option<&'static str> {
    classify_protected_path_with_access(rel_path, accept_test_files, None)
}

pub fn classify_protected_path_with_access(
    rel_path: &str,
    accept_test_files: &[String],
    access: Option<&AccessConfig>,
) -> Option<&'static str> {
    let norm = norm_rel(rel_path);
    if norm.is_empty() {
        return None;
    }
    for tf in accept_test_files {
        if paths_overlap(&norm, tf) {
            return Some("acceptance_test");
        }
    }

    let file_name = norm.rsplit('/').next().unwrap_or(norm.as_str());

    // Gate & autobots config (always read-only to workers).
    if norm.starts_with(".autobots/")
        || norm == ".autobots"
        || norm.starts_with(".codegraph/")
        || norm == ".codegraph"
        || matches!(file_name, "gate.json" | "gate.toml" | "task_card.json")
    {
        return Some("gate_config");
    }

    // Repo access.json hidden and readonly rules (read from base commit).
    if let Some(acc) = access {
        if acc.is_hidden(&norm) {
            return Some("hidden");
        }
        if acc.is_readonly(&norm) {
            return Some("readonly");
        }
    }

    // CI files.
    if norm.starts_with(".github/workflows/")
        || norm.starts_with(".github/actions/")
        || norm.starts_with(".circleci/")
        || norm.starts_with(".buildkite/")
        || matches!(
            file_name,
            ".gitlab-ci.yml"
                | "azure-pipelines.yml"
                | "jenkinsfile"
                | ".travis.yml"
                | "appveyor.yml"
        )
    {
        return Some("ci");
    }

    // Lockfiles.
    if matches!(
        file_name,
        "cargo.lock"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "bun.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "uv.lock"
            | "pipfile.lock"
            | "go.sum"
            | "gemfile.lock"
            | "composer.lock"
            | "packages.lock.json"
    ) {
        return Some("lockfile");
    }

    // Dependency manifests.
    if matches!(
        file_name,
        "cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "setup.py"
            | "setup.cfg"
            | "requirements.txt"
            | "go.mod"
            | "gemfile"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "composer.json"
            | "directory.packages.props"
    ) || (file_name.starts_with("requirements-") && file_name.ends_with(".txt"))
        || file_name.ends_with(".csproj")
    {
        return Some("manifest");
    }

    // Build scripts.
    if matches!(
        file_name,
        "build.rs"
            | "makefile"
            | "cmakelists.txt"
            | "justfile"
            | "build.sh"
            | "build.ps1"
            | "build.bat"
            | "tsconfig.json"
    ) || file_name.starts_with("webpack.config.")
        || file_name.starts_with("vite.config.")
    {
        return Some("build_script");
    }

    None
}

// --- frontier-supplied test staging ---

/// Write frontier-supplied tests into the task worktree and commit them on the task branch.
/// Must run BEFORE taking `initial_before` snapshot and BEFORE starting the worker.
pub fn stage_supplied_tests(
    git_exe: &Path,
    wt_dir: &Path,
    supplied_tests: &[SuppliedTest],
) -> Result<Vec<String>, String> {
    if supplied_tests.is_empty() {
        return Ok(Vec::new());
    }
    let mut staged = Vec::new();
    for st in supplied_tests {
        let rel = st.path.replace('\\', "/");
        let target = wt_dir.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create dir for supplied test '{}': {e}", rel))?;
        }
        fs::write(&target, &st.content)
            .map_err(|e| format!("Failed to write supplied test '{}': {e}", rel))?;
        staged.push(rel);
    }
    let _ =
        git::commit_worktree_changes(git_exe, wt_dir, "autobots: stage supplied acceptance tests")?;
    Ok(staged)
}

// --- diff comparison against base commit ---

pub fn check_protected_paths(
    git_exe: &Path,
    wt_dir: &Path,
    base_sha: &str,
    accept_test_files: &[String],
) -> Result<Vec<ProtectedViolation>, String> {
    check_protected_paths_with_access(git_exe, wt_dir, base_sha, accept_test_files, None)
}

pub fn check_protected_paths_with_access(
    git_exe: &Path,
    wt_dir: &Path,
    base_sha: &str,
    accept_test_files: &[String],
    access: Option<&AccessConfig>,
) -> Result<Vec<ProtectedViolation>, String> {
    let mut violations = Vec::new();
    let mut seen = BTreeSet::new();

    let diff = git::git_cmd(
        git_exe,
        wt_dir,
        &["diff", "--name-status", "--find-renames", base_sha],
    )?;
    if !diff.success {
        return Err(format!(
            "git diff --name-status failed against '{base_sha}': {}",
            diff.stderr
        ));
    }

    for line in diff.stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let status = parts[0].trim();
        if status.starts_with('R') && parts.len() >= 3 {
            let old_path = parts[1].replace('\\', "/");
            let new_path = parts[2].replace('\\', "/");
            if let Some(cat) =
                classify_protected_path_with_access(&old_path, accept_test_files, access)
            {
                let key = format!("R:{old_path}:{cat}");
                if seen.insert(key) {
                    violations.push(ProtectedViolation {
                        path: old_path,
                        change: "renamed_from".to_string(),
                        category: cat,
                    });
                }
            }
            if let Some(cat) =
                classify_protected_path_with_access(&new_path, accept_test_files, access)
            {
                let key = format!("R:{new_path}:{cat}");
                if seen.insert(key) {
                    violations.push(ProtectedViolation {
                        path: new_path,
                        change: "renamed_to".to_string(),
                        category: cat,
                    });
                }
            }
        } else if status.starts_with('C') && parts.len() >= 3 {
            let new_path = parts[2].replace('\\', "/");
            if let Some(cat) =
                classify_protected_path_with_access(&new_path, accept_test_files, access)
            {
                let key = format!("C:{new_path}:{cat}");
                if seen.insert(key) {
                    violations.push(ProtectedViolation {
                        path: new_path,
                        change: "copied_to".to_string(),
                        category: cat,
                    });
                }
            }
        } else {
            let path = parts[1].replace('\\', "/");
            let change = match status.chars().next() {
                Some('M') => "modified",
                Some('D') => "deleted",
                Some('A') => "added",
                Some('T') => "type_changed",
                _ => "changed",
            };
            if let Some(cat) = classify_protected_path_with_access(&path, accept_test_files, access)
            {
                let key = format!("{change}:{path}:{cat}");
                if seen.insert(key) {
                    violations.push(ProtectedViolation {
                        path,
                        change: change.to_string(),
                        category: cat,
                    });
                }
            }
        }
    }

    // Also catch untracked files created at protected paths.
    let untracked = git::git_cmd(
        git_exe,
        wt_dir,
        &["ls-files", "--others", "--exclude-standard"],
    )?;
    if untracked.success {
        for line in untracked.stdout.lines() {
            let path = line.trim().replace('\\', "/");
            if path.is_empty() {
                continue;
            }
            if let Some(cat) = classify_protected_path_with_access(&path, accept_test_files, access)
            {
                let key = format!("untracked:{path}:{cat}");
                if seen.insert(key) {
                    violations.push(ProtectedViolation {
                        path,
                        change: "added".to_string(),
                        category: cat,
                    });
                }
            }
        }
    }

    Ok(violations)
}

// --- acceptance verification (step 2.2) ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptanceOutcome {
    pub passed: bool,
    pub tests_passed: Option<u64>,
    pub tests_total: Option<u64>,
    pub zero_tests: bool,
    pub missing_cases: Vec<String>,
    pub reason: Option<String>,
}

pub fn requires_pre_worker_failure(task_type: &str, accept: &AcceptSpec) -> bool {
    task_type.trim().eq_ignore_ascii_case("lint_fix") || !accept.supplied_tests.is_empty()
}

pub fn evaluate_pre_worker(
    task_type: &str,
    accept: &AcceptSpec,
    pre_result: &RunResult,
) -> Result<(), String> {
    if pre_result.timed_out {
        return Err(format!(
            "pre-worker acceptance command timed out after {}s",
            pre_result.duration_secs
        ));
    }
    if requires_pre_worker_failure(task_type, accept) && pre_result.success() {
        return Err(
            "pre-worker acceptance check already passed; expected failure before worker ran"
                .to_string(),
        );
    }
    Ok(())
}

fn parse_leading_u64(s: &str) -> Option<u64> {
    let digits: String = s
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn parse_trailing_u64(s: &str) -> Option<u64> {
    let digits_rev: String = s
        .trim_end()
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits_rev.is_empty() {
        None
    } else {
        digits_rev.chars().rev().collect::<String>().parse().ok()
    }
}

/// Extract `(passed, total_executed)` test counts from common runner outputs.
pub fn parse_test_counts(stdout: &str, stderr: &str) -> Option<(u64, u64)> {
    let combined = format!("{stdout}\n{stderr}");

    // Rust `cargo test`: sum across all `test result:` summary lines.
    let mut rust_saw_result = false;
    let mut rust_passed = 0u64;
    let mut rust_failed = 0u64;
    for line in combined.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("test result:") {
            rust_saw_result = true;
            for part in rest.split(';') {
                let p = part.trim();
                if let Some(before) = p.strip_suffix(" passed") {
                    let n = before
                        .split_whitespace()
                        .last()
                        .and_then(parse_leading_u64)
                        .unwrap_or(0);
                    rust_passed += n;
                } else if let Some(before) = p.strip_suffix(" failed") {
                    let n = before
                        .split_whitespace()
                        .last()
                        .and_then(parse_leading_u64)
                        .unwrap_or(0);
                    rust_failed += n;
                }
            }
        }
    }
    if rust_saw_result {
        return Some((rust_passed, rust_passed + rust_failed));
    }

    // Rust fallback: `running N tests` without `test result:` line.
    let mut saw_running = false;
    let mut running_total = 0u64;
    for line in combined.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("running ") {
            if rest.ends_with(" tests") || rest.ends_with(" test") {
                if let Some(n) = parse_leading_u64(rest) {
                    saw_running = true;
                    running_total += n;
                }
            }
        }
    }
    if saw_running {
        return Some((0, running_total));
    }

    // Python `pytest`: e.g. "=== 5 passed in 0.12s ===" or "=== 3 passed, 1 failed in 0.2s ==="
    let mut pytest_passed: Option<u64> = None;
    let mut pytest_failed: u64 = 0;
    for line in combined.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains(" passed") || lower.contains(" failed") {
            for seg in lower.trim_matches(|c| c == '=' || c == ' ').split(',') {
                let s = seg.trim();
                if let Some(idx) = s.find(" passed") {
                    if let Some(n) = parse_trailing_u64(&s[..idx]) {
                        pytest_passed = Some(pytest_passed.unwrap_or(0) + n);
                    }
                }
                if let Some(idx) = s.find(" failed") {
                    if let Some(n) = parse_trailing_u64(&s[..idx]) {
                        pytest_failed += n;
                    }
                }
            }
        }
    }
    if let Some(p) = pytest_passed {
        return Some((p, p + pytest_failed));
    }

    // Python `unittest`: "Ran N tests in ..."
    for line in combined.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Ran ") {
            if let Some(idx) = rest.find(" test") {
                if let Some(n) = parse_leading_u64(&rest[..idx]) {
                    let ok = combined.lines().any(|l| l.trim() == "OK");
                    return Some((if ok { n } else { 0 }, n));
                }
            }
        }
    }

    // Node test runner: "# tests N" / "# pass M"
    let mut node_tests: Option<u64> = None;
    let mut node_pass: Option<u64> = None;
    for line in combined.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("# tests ") {
            node_tests = parse_leading_u64(rest);
        } else if let Some(rest) = t.strip_prefix("# pass ") {
            node_pass = parse_leading_u64(rest);
        }
    }
    if let Some(total) = node_tests {
        return Some((node_pass.unwrap_or(0), total));
    }

    None
}

/// Returns true if test runner output indicates a filter matched zero executed tests.
/// Non-test commands (such as `cargo check` or `cargo clippy`) return false.
pub fn detect_zero_tests(stdout: &str, stderr: &str) -> bool {
    if let Some((_passed, total)) = parse_test_counts(stdout, stderr) {
        if total == 0 {
            return true;
        }
    }
    let lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    for marker in [
        "no tests ran",
        "collected 0 items",
        "ran 0 tests",
        "[no tests to run]",
        "no test files found",
        "no tests found",
    ] {
        if lower.contains(marker) {
            return true;
        }
    }
    false
}

fn line_marks_skipped_or_ignored(lower_line: &str) -> bool {
    lower_line.contains("... ignored")
        || lower_line.contains("skipped")
        || lower_line.contains("[skip]")
        || lower_line.contains("pending")
        || lower_line.contains("todo")
        || lower_line.contains("xfail")
}

fn line_marks_case_run_pass(lower_line: &str) -> bool {
    lower_line.contains("... ok")
        || lower_line.contains(" passed")
        || lower_line.starts_with("pass ")
        || lower_line.starts_with("ok ")
        || lower_line.contains("--- pass:")
        || lower_line.contains('✓')
        || lower_line.contains('√')
}

/// Verify every listed case in `tests_from_cases` appears and actually ran (not skipped/ignored).
pub fn verify_required_cases(cases: &[String], stdout: &str, stderr: &str) -> Vec<String> {
    if cases.is_empty() {
        return Vec::new();
    }
    let combined = format!("{stdout}\n{stderr}");
    let lines: Vec<String> = combined
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .collect();
    let mut missing = Vec::new();
    for case in cases {
        let needle = case.trim().to_ascii_lowercase();
        if needle.is_empty() {
            continue;
        }
        let ran = lines.iter().any(|line| {
            line.contains(&needle)
                && !line_marks_skipped_or_ignored(line)
                && line_marks_case_run_pass(line)
        });
        if !ran {
            missing.push(case.clone());
        }
    }
    missing
}

pub fn evaluate_post_worker(
    task_type: &str,
    accept: &AcceptSpec,
    post_result: &RunResult,
) -> AcceptanceOutcome {
    if post_result.timed_out {
        return AcceptanceOutcome {
            passed: false,
            tests_passed: None,
            tests_total: None,
            zero_tests: false,
            missing_cases: Vec::new(),
            reason: Some(format!(
                "acceptance command timed out after {}s",
                post_result.duration_secs
            )),
        };
    }

    let counts = parse_test_counts(&post_result.stdout, &post_result.stderr);
    let (tests_passed, tests_total) = match counts {
        Some((p, t)) => (Some(p), Some(t)),
        None => (None, None),
    };

    if !post_result.success() {
        let code = post_result
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "terminated".to_string());
        return AcceptanceOutcome {
            passed: false,
            tests_passed,
            tests_total,
            zero_tests: false,
            missing_cases: Vec::new(),
            reason: Some(format!("acceptance command failed (exit {code})")),
        };
    }

    let zero_tests = detect_zero_tests(&post_result.stdout, &post_result.stderr);
    if zero_tests {
        return AcceptanceOutcome {
            passed: false,
            tests_passed,
            tests_total,
            zero_tests: true,
            missing_cases: Vec::new(),
            reason: Some("acceptance test filter ran zero tests".to_string()),
        };
    }

    let is_tests_from_cases = task_type.trim().eq_ignore_ascii_case("tests_from_cases");
    if is_tests_from_cases || !accept.cases.is_empty() {
        let missing =
            verify_required_cases(&accept.cases, &post_result.stdout, &post_result.stderr);
        if !missing.is_empty() {
            return AcceptanceOutcome {
                passed: false,
                tests_passed,
                tests_total,
                zero_tests: false,
                missing_cases: missing.clone(),
                reason: Some(format!(
                    "required test case(s) did not appear and pass: {}",
                    missing.join(", ")
                )),
            };
        }
    }

    AcceptanceOutcome {
        passed: true,
        tests_passed,
        tests_total,
        zero_tests: false,
        missing_cases: Vec::new(),
        reason: None,
    }
}

// --- architecture checks (step 2.3) ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchStatus {
    Pass,
    Allowed,
    Flagged(Vec<String>),
    Unverified(String),
}

impl ArchStatus {
    pub fn is_flagged(&self) -> bool {
        matches!(self, Self::Flagged(_))
    }

    pub fn is_unverified(&self) -> bool {
        matches!(self, Self::Unverified(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchReport {
    pub new_dependencies: ArchStatus,
    pub new_files_or_modules: ArchStatus,
    pub public_api_or_schema: ArchStatus,
    pub module_links: ArchStatus,
    pub requires_frontier_review: bool,
}

impl ArchReport {
    pub fn has_flags(&self) -> bool {
        self.new_dependencies.is_flagged()
            || self.new_files_or_modules.is_flagged()
            || self.public_api_or_schema.is_flagged()
            || self.module_links.is_flagged()
    }

    pub fn flag_reasons(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (label, status) in [
            ("new dependency", &self.new_dependencies),
            ("new file/module", &self.new_files_or_modules),
            ("public API/schema change", &self.public_api_or_schema),
            ("new module link", &self.module_links),
        ] {
            if let ArchStatus::Flagged(items) = status {
                out.push(format!("{label}: {}", items.join(", ")));
            }
        }
        out
    }

    pub fn unverified_names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.new_dependencies.is_unverified() {
            out.push("new_dependencies");
        }
        if self.new_files_or_modules.is_unverified() {
            out.push("new_files_or_modules");
        }
        if self.public_api_or_schema.is_unverified() {
            out.push("public_api_or_schema");
        }
        if self.module_links.is_unverified() {
            out.push("module_links");
        }
        out
    }

    pub fn public_api_note(&self) -> &'static str {
        match self.public_api_or_schema {
            ArchStatus::Pass => "no public API change",
            ArchStatus::Allowed => "public API change allowed",
            ArchStatus::Flagged(_) => "public API changed",
            ArchStatus::Unverified(_) => "public API unverified",
        }
    }
}

fn is_dep_manifest_file(path: &str) -> bool {
    let lower = norm_rel(path);
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    matches!(
        name,
        "cargo.toml" | "package.json" | "pyproject.toml" | "requirements.txt" | "go.mod"
    ) || (name.starts_with("requirements-") && name.ends_with(".txt"))
}

fn is_schema_file(path: &str) -> bool {
    let lower = norm_rel(path);
    lower.ends_with(".sql")
        || lower.ends_with(".prisma")
        || lower.ends_with(".graphql")
        || lower.ends_with(".gql")
        || lower.ends_with(".proto")
}

fn is_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with("--")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
}

fn is_rust_mod_decl(trimmed: &str) -> bool {
    let rest = if let Some(r) = trimmed.strip_prefix("pub(crate) mod ") {
        Some(r)
    } else if let Some(r) = trimmed.strip_prefix("pub mod ") {
        Some(r)
    } else {
        trimmed.strip_prefix("mod ")
    };
    let Some(r) = rest else {
        return false;
    };
    let name = r
        .split(|c: char| matches!(c, ';' | ' ' | '{'))
        .next()
        .unwrap_or("");
    !name.is_empty()
        && name != "tests"
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_public_api_line(file_path: &str, raw_line: &str) -> bool {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || is_comment_line(trimmed) {
        return false;
    }
    if is_schema_file(file_path) {
        return true;
    }
    let lower_path = norm_rel(file_path);
    if lower_path.ends_with(".rs") {
        for prefix in [
            "pub fn ",
            "pub async fn ",
            "pub unsafe fn ",
            "pub const fn ",
            "pub struct ",
            "pub enum ",
            "pub trait ",
            "pub type ",
            "pub const ",
            "pub static ",
            "pub mod ",
            "pub use ",
            "pub(crate) fn ",
            "pub(crate) struct ",
            "pub(crate) enum ",
            "pub(crate) trait ",
            "pub(crate) type ",
        ] {
            if trimmed.starts_with(prefix) {
                return true;
            }
        }
        return false;
    }
    if lower_path.ends_with(".ts")
        || lower_path.ends_with(".tsx")
        || lower_path.ends_with(".js")
        || lower_path.ends_with(".jsx")
        || lower_path.ends_with(".mjs")
    {
        for prefix in [
            "export function ",
            "export async function ",
            "export class ",
            "export interface ",
            "export type ",
            "export enum ",
            "export const ",
            "export default ",
        ] {
            if trimmed.starts_with(prefix) {
                return true;
            }
        }
        return false;
    }
    if lower_path.ends_with(".py") {
        // Only top-level non-private defs/classes (no leading indentation).
        if let Some(rest) = raw_line
            .strip_prefix("def ")
            .or_else(|| raw_line.strip_prefix("class "))
        {
            return !rest.starts_with('_');
        }
        return false;
    }
    false
}

fn is_cross_module_link_line(file_path: &str, trimmed: &str) -> bool {
    if trimmed.is_empty() || is_comment_line(trimmed) {
        return false;
    }
    let lower_path = norm_rel(file_path);
    if lower_path.ends_with(".rs") {
        return trimmed.starts_with("use crate::")
            || trimmed.starts_with("use super::")
            || trimmed.starts_with("pub use crate::")
            || trimmed.starts_with("pub(crate) use crate::");
    }
    if lower_path.ends_with(".ts")
        || lower_path.ends_with(".tsx")
        || lower_path.ends_with(".js")
        || lower_path.ends_with(".jsx")
        || lower_path.ends_with(".mjs")
    {
        return (trimmed.starts_with("import ") && trimmed.contains(" from "))
            || trimmed.contains("require(");
    }
    if lower_path.ends_with(".py") {
        return trimmed.starts_with("from .") || trimmed.starts_with("from ..");
    }
    false
}

fn is_new_dependency_line(file_path: &str, trimmed: &str, section: &str) -> bool {
    if trimmed.is_empty() || is_comment_line(trimmed) {
        return false;
    }
    let lower = norm_rel(file_path);
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    match name {
        "cargo.toml" => {
            matches!(
                section,
                "dependencies" | "dev-dependencies" | "build-dependencies"
            ) && trimmed.contains('=')
                && !trimmed.starts_with('[')
        }
        "package.json" => {
            !matches!(trimmed, "{" | "}" | "},")
                && trimmed.starts_with('"')
                && trimmed.contains(':')
                && !trimmed.starts_with("\"dependencies\"")
                && !trimmed.starts_with("\"devDependencies\"")
                && !trimmed.starts_with("\"peerDependencies\"")
                && !trimmed.starts_with("\"optionalDependencies\"")
                && (section == "dependencies"
                    || section == "devDependencies"
                    || section == "peerDependencies"
                    || section == "optionalDependencies")
        }
        "pyproject.toml" => section.contains("dependencies") && trimmed.starts_with('"'),
        "go.mod" => {
            trimmed.starts_with("require ") || (section == "require" && !trimmed.starts_with(')'))
        }
        n if n == "requirements.txt" || (n.starts_with("requirements-") && n.ends_with(".txt")) => {
            !trimmed.starts_with('-')
        }
        _ => false,
    }
}

pub fn check_architecture(
    allow: &AllowSpec,
    added_files: &[String],
    diff_patch: &str,
    codegraph_available: bool,
) -> ArchReport {
    let mut dep_hits = Vec::new();
    let mut file_mod_hits: Vec<String> = added_files.iter().map(|f| norm_rel(f)).collect();
    let mut api_hits = Vec::new();
    let mut link_hits = Vec::new();

    let mut current_file = String::new();
    let mut current_section = String::new();
    let mut in_hunk = false;

    for line in diff_patch.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            in_hunk = false;
            current_section.clear();
            let p = rest.trim();
            current_file = if p == "/dev/null" {
                String::new()
            } else {
                p.strip_prefix("b/").unwrap_or(p).replace('\\', "/")
            };
            continue;
        }
        if line.starts_with("--- ") {
            in_hunk = false;
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
            continue;
        }
        if !in_hunk || current_file.is_empty() {
            continue;
        }

        let is_add = line.starts_with('+');
        let is_del = line.starts_with('-');
        let content = if is_add || is_del { &line[1..] } else { line };
        let trimmed = content.trim();

        // Track TOML/JSON/Go sections inside manifests.
        if is_dep_manifest_file(&current_file) {
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                current_section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            } else if trimmed.starts_with("\"dependencies\"") {
                current_section = "dependencies".to_string();
            } else if trimmed.starts_with("\"devDependencies\"") {
                current_section = "devDependencies".to_string();
            } else if trimmed.starts_with("\"peerDependencies\"") {
                current_section = "peerDependencies".to_string();
            } else if trimmed.starts_with("\"optionalDependencies\"") {
                current_section = "optionalDependencies".to_string();
            } else if trimmed == "require (" {
                current_section = "require".to_string();
            } else if is_add && is_new_dependency_line(&current_file, trimmed, &current_section) {
                dep_hits.push(format!("{current_file}: {trimmed}"));
            }
        }

        if is_add && norm_rel(&current_file).ends_with(".rs") && is_rust_mod_decl(trimmed) {
            file_mod_hits.push(format!("{current_file}: {trimmed}"));
        }

        if (is_add || is_del) && is_public_api_line(&current_file, content) {
            let sign = if is_add { "+" } else { "-" };
            api_hits.push(format!("{current_file}: {sign}{trimmed}"));
        }

        if is_add && is_cross_module_link_line(&current_file, trimmed) {
            link_hits.push(format!("{current_file}: {trimmed}"));
        }
    }

    let new_dependencies = if allow.new_dependency {
        ArchStatus::Allowed
    } else if dep_hits.is_empty() {
        ArchStatus::Pass
    } else {
        ArchStatus::Flagged(dep_hits)
    };

    let new_files_or_modules = if allow.new_files {
        ArchStatus::Allowed
    } else if file_mod_hits.is_empty() {
        ArchStatus::Pass
    } else {
        ArchStatus::Flagged(file_mod_hits)
    };

    let public_api_or_schema = if allow.public_api_change {
        ArchStatus::Allowed
    } else if api_hits.is_empty() {
        ArchStatus::Pass
    } else {
        ArchStatus::Flagged(api_hits)
    };

    let module_links = if !link_hits.is_empty() {
        ArchStatus::Flagged(link_hits)
    } else if !codegraph_available {
        ArchStatus::Unverified("codegraph unavailable; cross-module links unverified".to_string())
    } else {
        ArchStatus::Pass
    };

    let requires_frontier_review = new_dependencies.is_flagged()
        || new_dependencies.is_unverified()
        || new_files_or_modules.is_flagged()
        || new_files_or_modules.is_unverified()
        || public_api_or_schema.is_flagged()
        || public_api_or_schema.is_unverified()
        || module_links.is_flagged()
        || module_links.is_unverified();

    ArchReport {
        new_dependencies,
        new_files_or_modules,
        public_api_or_schema,
        module_links,
        requires_frontier_review,
    }
}

pub fn check_architecture_worktree(
    git_exe: &Path,
    wt_dir: &Path,
    base_sha: &str,
    allow: &AllowSpec,
    codegraph_available: bool,
) -> Result<ArchReport, String> {
    let mut added_files = BTreeSet::new();
    let status = git::git_cmd(git_exe, wt_dir, &["diff", "--name-status", base_sha])?;
    if status.success {
        for line in status.stdout.lines() {
            let parts: Vec<&str> = line.trim().split('\t').collect();
            if parts.len() >= 2 && parts[0].starts_with('A') {
                added_files.insert(parts[1].replace('\\', "/"));
            }
        }
    }
    let untracked = git::git_cmd(
        git_exe,
        wt_dir,
        &["ls-files", "--others", "--exclude-standard"],
    )?;
    if untracked.success {
        for line in untracked.stdout.lines() {
            let p = line.trim().replace('\\', "/");
            if !p.is_empty() {
                added_files.insert(p);
            }
        }
    }
    let diff = git::git_cmd(git_exe, wt_dir, &["diff", "-U3", base_sha])?;
    if !diff.success {
        return Err(format!(
            "git diff failed against '{base_sha}': {}",
            diff.stderr
        ));
    }
    let added_vec: Vec<String> = added_files.into_iter().collect();
    Ok(check_architecture(
        allow,
        &added_vec,
        &diff.stdout,
        codegraph_available,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_repo(prefix: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-gate-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let git_exe = PathBuf::from("git");
        assert!(
            git::git_cmd(&git_exe, &dir, &["init", "-b", "main"])
                .unwrap()
                .success
        );
        let _ = git::git_cmd(&git_exe, &dir, &["config", "user.name", "Test"]);
        let _ = git::git_cmd(&git_exe, &dir, &["config", "user.email", "test@local"]);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::create_dir_all(dir.join(".github/workflows")).unwrap();
        fs::write(dir.join("src/parser.rs"), "pub fn parse() {}\n").unwrap();
        fs::write(dir.join("tests/parser_test.rs"), "#[test] fn ok() {}\n").unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("Cargo.lock"), "# lock\n").unwrap();
        fs::write(dir.join("build.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join(".github/workflows/ci.yml"), "name: ci\n").unwrap();
        fs::write(dir.join("gate.json"), "{}\n").unwrap();
        assert!(
            git::git_cmd(&git_exe, &dir, &["add", "-A"])
                .unwrap()
                .success
        );
        assert!(
            git::git_cmd(&git_exe, &dir, &["commit", "-m", "base"])
                .unwrap()
                .success
        );
        (dir, git_exe)
    }

    fn head_sha(git_exe: &Path, dir: &Path) -> String {
        git::git_cmd(git_exe, dir, &["rev-parse", "HEAD"])
            .unwrap()
            .stdout
            .trim()
            .to_string()
    }

    #[test]
    fn test_write_overlap_refuses_shared_file_or_dir() {
        assert!(check_test_write_overlap(
            &["src/parser.rs".to_string()],
            &["src/parser.rs".to_string()]
        )
        .is_err());

        assert!(check_test_write_overlap(
            &["src".to_string()],
            &["src/parser_test.rs".to_string()]
        )
        .is_err());

        assert!(check_test_write_overlap(
            &["src/parser.rs".to_string()],
            &["tests/parser_test.rs".to_string()]
        )
        .is_ok());
    }

    #[test]
    fn editing_protected_files_fails_gate() {
        let (dir, git_exe) = make_temp_repo("edit");
        let base = head_sha(&git_exe, &dir);
        let tests = vec!["tests/parser_test.rs".to_string()];

        // Safe edit passes.
        fs::write(dir.join("src/parser.rs"), "pub fn parse() { let _ = 1; }\n").unwrap();
        assert!(check_protected_paths(&git_exe, &dir, &base, &tests)
            .unwrap()
            .is_empty());

        // Edit each protected category.
        for (rel, expected_cat) in [
            ("tests/parser_test.rs", "acceptance_test"),
            ("Cargo.toml", "manifest"),
            ("Cargo.lock", "lockfile"),
            ("build.rs", "build_script"),
            (".github/workflows/ci.yml", "ci"),
            ("gate.json", "gate_config"),
        ] {
            let full = dir.join(rel);
            let orig = fs::read_to_string(&full).unwrap();
            fs::write(&full, format!("{orig}# tampered\n")).unwrap();
            let v = check_protected_paths(&git_exe, &dir, &base, &tests).unwrap();
            assert!(
                v.iter()
                    .any(|x| x.path == rel && x.category == expected_cat),
                "expected violation for {rel} ({expected_cat}), got {v:?}"
            );
            fs::write(&full, orig).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn autobots_hidden_and_readonly_paths_fail_gate() {
        let (dir, git_exe) = make_temp_repo("access-gate");
        fs::create_dir_all(dir.join(".autobots")).unwrap();
        fs::create_dir_all(dir.join("vendor")).unwrap();
        fs::create_dir_all(dir.join("migrations")).unwrap();
        fs::write(dir.join(".autobots/project.json"), "{}\n").unwrap();
        fs::write(dir.join("vendor/lib.rs"), "pub fn v() {}\n").unwrap();
        fs::write(dir.join("migrations/001.sql"), "CREATE TABLE t (id INT);\n").unwrap();
        fs::write(dir.join(".env"), "FOO=bar\n").unwrap();
        assert!(
            git::git_cmd(&git_exe, &dir, &["add", "-A"])
                .unwrap()
                .success
        );
        assert!(
            git::git_cmd(&git_exe, &dir, &["commit", "-m", "add access targets"])
                .unwrap()
                .success
        );
        let base = head_sha(&git_exe, &dir);
        let access = AccessConfig::default();

        for (rel, expected_cat) in [
            (".autobots/project.json", "gate_config"),
            ("vendor/lib.rs", "hidden"),
            (".env", "hidden"),
            ("migrations/001.sql", "readonly"),
        ] {
            let full = dir.join(rel);
            let orig = fs::read_to_string(&full).unwrap();
            fs::write(&full, format!("{orig}# edited\n")).unwrap();
            let v = check_protected_paths_with_access(&git_exe, &dir, &base, &[], Some(&access))
                .unwrap();
            assert!(
                v.iter()
                    .any(|x| x.path == rel && x.category == expected_cat),
                "expected violation for {rel} ({expected_cat}), got {v:?}"
            );
            fs::write(&full, orig).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_protected_file_fails_gate() {
        let (dir, git_exe) = make_temp_repo("delete");
        let base = head_sha(&git_exe, &dir);
        let tests = vec!["tests/parser_test.rs".to_string()];

        fs::remove_file(dir.join("tests/parser_test.rs")).unwrap();
        let v = check_protected_paths(&git_exe, &dir, &base, &tests).unwrap();
        assert!(v
            .iter()
            .any(|x| x.path == "tests/parser_test.rs" && x.change == "deleted"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renaming_protected_file_fails_gate() {
        let (dir, git_exe) = make_temp_repo("rename");
        let base = head_sha(&git_exe, &dir);
        let tests = vec!["tests/parser_test.rs".to_string()];

        assert!(
            git::git_cmd(&git_exe, &dir, &["mv", "Cargo.lock", "Cargo.lock.bak"])
                .unwrap()
                .success
        );
        let v = check_protected_paths(&git_exe, &dir, &base, &tests).unwrap();
        assert!(v
            .iter()
            .any(|x| x.path == "Cargo.lock" && x.category == "lockfile"));

        // Renaming an innocent file onto a protected path also fails.
        assert!(
            git::git_cmd(&git_exe, &dir, &["mv", "Cargo.lock.bak", "Cargo.lock"])
                .unwrap()
                .success
        );
        fs::write(dir.join("notes.txt"), "hi\n").unwrap();
        assert!(
            git::git_cmd(&git_exe, &dir, &["add", "notes.txt"])
                .unwrap()
                .success
        );
        assert!(
            git::git_cmd(&git_exe, &dir, &["mv", "notes.txt", "Makefile"])
                .unwrap()
                .success
        );
        let v = check_protected_paths(&git_exe, &dir, &base, &tests).unwrap();
        assert!(v
            .iter()
            .any(|x| x.path == "Makefile" && x.category == "build_script"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn supplied_tests_are_staged_and_protected() {
        let (dir, git_exe) = make_temp_repo("supplied");
        let before = head_sha(&git_exe, &dir);
        let supplied = vec![SuppliedTest {
            path: "tests/new_case.rs".to_string(),
            content: "#[test] fn fails_first() { panic!(); }\n".to_string(),
        }];
        let staged = stage_supplied_tests(&git_exe, &dir, &supplied).unwrap();
        assert_eq!(staged, vec!["tests/new_case.rs"]);
        let after = head_sha(&git_exe, &dir);
        assert_ne!(
            before, after,
            "supplied test must be committed before snapshot"
        );

        // Now modifying the newly committed supplied test fails the gate.
        fs::write(dir.join("tests/new_case.rs"), "#[test] fn weakened() {}\n").unwrap();
        let v = check_protected_paths(&git_exe, &dir, &after, &staged).unwrap();
        assert!(v
            .iter()
            .any(|x| x.path == "tests/new_case.rs" && x.category == "acceptance_test"));
        let _ = fs::remove_dir_all(&dir);
    }

    fn mk_result(exit_code: Option<i32>, stdout: &str, stderr: &str) -> RunResult {
        RunResult {
            exit_code,
            timed_out: false,
            duration_secs: 1,
            duration_ms: 1000,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    fn mk_accept(supplied: Vec<SuppliedTest>, cases: Vec<&str>) -> AcceptSpec {
        AcceptSpec {
            cmd: "cargo test".to_string(),
            test_files: vec![],
            supplied_tests: supplied,
            cases: cases.into_iter().map(str::to_string).collect(),
        }
    }

    #[test]
    fn lint_fix_and_supplied_test_must_fail_before_and_pass_after() {
        let lint_accept = mk_accept(vec![], vec![]);
        assert!(requires_pre_worker_failure("lint_fix", &lint_accept));
        assert!(
            evaluate_pre_worker("lint_fix", &lint_accept, &mk_result(Some(1), "", "warning"))
                .is_ok()
        );
        assert!(
            evaluate_pre_worker("lint_fix", &lint_accept, &mk_result(Some(0), "", "")).is_err()
        );

        // Compiler/linter passing output (no test runner markers) must pass post-worker.
        let lint_post = evaluate_post_worker(
            "lint_fix",
            &lint_accept,
            &mk_result(Some(0), "", "Finished `dev` profile"),
        );
        assert!(lint_post.passed);
        assert!(!lint_post.zero_tests);

        // Supplied failing test also requires pre-worker failure.
        let supplied_accept = mk_accept(
            vec![SuppliedTest {
                path: "tests/repro.rs".to_string(),
                content: "#[test] fn repro() { panic!(); }\n".to_string(),
            }],
            vec![],
        );
        assert!(requires_pre_worker_failure(
            "pattern_edit",
            &supplied_accept
        ));
        assert!(evaluate_pre_worker(
            "pattern_edit",
            &supplied_accept,
            &mk_result(Some(0), "", "")
        )
        .is_err());
        assert!(evaluate_pre_worker(
            "pattern_edit",
            &supplied_accept,
            &mk_result(Some(101), "", "FAILED")
        )
        .is_ok());
        let post_ok = evaluate_post_worker(
            "pattern_edit",
            &supplied_accept,
            &mk_result(
                Some(0),
                "running 1 test\ntest repro ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;",
                "",
            ),
        );
        assert!(post_ok.passed);
        assert_eq!(post_ok.tests_passed, Some(1));
        assert_eq!(post_ok.tests_total, Some(1));
    }

    #[test]
    fn boilerplate_and_pattern_edit_accept_passing_and_reject_failing() {
        let accept = mk_accept(vec![], vec![]);
        for task_type in ["boilerplate", "pattern_edit"] {
            assert!(!requires_pre_worker_failure(task_type, &accept));
            assert!(evaluate_pre_worker(task_type, &accept, &mk_result(Some(0), "", "")).is_ok());

            let pass = evaluate_post_worker(
                task_type,
                &accept,
                &mk_result(
                    Some(0),
                    "running 14 tests\ntest result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;",
                    "",
                ),
            );
            assert!(pass.passed);
            assert_eq!(pass.tests_passed, Some(14));
            assert_eq!(pass.tests_total, Some(14));

            let fail =
                evaluate_post_worker(task_type, &accept, &mk_result(Some(101), "", "test failed"));
            assert!(!fail.passed);
            assert!(fail.reason.unwrap().contains("exit 101"));
        }
    }

    #[test]
    fn tests_from_cases_requires_every_case_to_appear_and_run() {
        let accept = mk_accept(vec![], vec!["case_empty", "case_invalid"]);
        let all_ran = "running 2 tests\ntest case_empty ... ok\ntest case_invalid ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;";
        assert!(
            evaluate_post_worker(
                "tests_from_cases",
                &accept,
                &mk_result(Some(0), all_ran, "")
            )
            .passed
        );

        let missing_one = "running 1 test\ntest case_empty ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;";
        let res = evaluate_post_worker(
            "tests_from_cases",
            &accept,
            &mk_result(Some(0), missing_one, ""),
        );
        assert!(!res.passed);
        assert_eq!(res.missing_cases, vec!["case_invalid"]);

        let ignored_one = "running 2 tests\ntest case_empty ... ok\ntest case_invalid ... ignored\ntest result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out;";
        let res = evaluate_post_worker(
            "tests_from_cases",
            &accept,
            &mk_result(Some(0), ignored_one, ""),
        );
        assert!(!res.passed);
        assert_eq!(res.missing_cases, vec!["case_invalid"]);
    }

    #[test]
    fn zero_test_filter_counts_as_failure_across_runners() {
        let accept = mk_accept(vec![], vec![]);

        // Cargo filter matched nothing.
        let r = evaluate_post_worker(
            "pattern_edit",
            &accept,
            &mk_result(
                Some(0),
                "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 44 filtered out;",
                "",
            ),
        );
        assert!(!r.passed);
        assert!(r.zero_tests);

        // Multi-binary cargo test: unit suite ran 2, doc-tests ran 0 -> MUST pass.
        let multi = "running 2 tests\ntest a ... ok\ntest b ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored;\nrunning 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored;";
        let r = evaluate_post_worker("pattern_edit", &accept, &mk_result(Some(0), multi, ""));
        assert!(r.passed);
        assert_eq!(r.tests_passed, Some(2));
        assert_eq!(r.tests_total, Some(2));

        // Other runners.
        assert!(detect_zero_tests(
            "collected 0 items\nno tests ran in 0.01s",
            ""
        ));
        assert!(detect_zero_tests("", "Ran 0 tests in 0.000s\n\nOK"));
        assert!(detect_zero_tests("? pkg [no tests to run]", ""));
        assert!(detect_zero_tests("# tests 0\n# pass 0\n", ""));
        assert!(detect_zero_tests(
            "No test files found, exiting with code 0",
            ""
        ));
    }

    #[test]
    fn arch_new_dependencies_pass_and_fail_fixtures() {
        let allow = AllowSpec::default();
        let clean_diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,1 @@\n-fn x() {}\n+fn x() { let _ = 1; }\n";
        assert_eq!(
            check_architecture(&allow, &[], clean_diff, true).new_dependencies,
            ArchStatus::Pass
        );

        let cargo_diff = "--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -1,2 +1,3 @@\n [dependencies]\n serde = \"1\"\n+serde_yaml = \"0.9\"\n";
        assert!(check_architecture(&allow, &[], cargo_diff, true)
            .new_dependencies
            .is_flagged());

        let allowed = AllowSpec {
            new_dependency: true,
            ..AllowSpec::default()
        };
        assert_eq!(
            check_architecture(&allowed, &[], cargo_diff, true).new_dependencies,
            ArchStatus::Allowed
        );
    }

    #[test]
    fn arch_new_files_or_modules_pass_and_fail_fixtures() {
        let allow = AllowSpec::default();
        let clean_diff = "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -1,1 +1,1 @@\n-fn p() {}\n+fn p() { let _ = 0; }\n";
        assert_eq!(
            check_architecture(&allow, &[], clean_diff, true).new_files_or_modules,
            ArchStatus::Pass
        );

        assert!(
            check_architecture(&allow, &["src/new_helper.rs".to_string()], "", true)
                .new_files_or_modules
                .is_flagged()
        );

        let mod_diff =
            "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,1 +1,2 @@\n mod config;\n+mod sneaky;\n";
        assert!(check_architecture(&allow, &[], mod_diff, true)
            .new_files_or_modules
            .is_flagged());

        let allowed = AllowSpec {
            new_files: true,
            ..AllowSpec::default()
        };
        assert_eq!(
            check_architecture(&allowed, &["src/new_helper.rs".to_string()], mod_diff, true)
                .new_files_or_modules,
            ArchStatus::Allowed
        );
    }

    #[test]
    fn arch_public_api_or_schema_pass_and_fail_fixtures() {
        let allow = AllowSpec::default();
        let private_diff = "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -1,1 +1,1 @@\n-fn helper() {}\n+fn helper() { let _ = 1; }\n";
        let ok = check_architecture(&allow, &[], private_diff, true);
        assert_eq!(ok.public_api_or_schema, ArchStatus::Pass);
        assert_eq!(ok.public_api_note(), "no public API change");

        let pub_diff = "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -1,1 +1,1 @@\n-pub fn parse(s: &str) {}\n+pub fn parse(s: &str, strict: bool) {}\n";
        let flagged = check_architecture(&allow, &[], pub_diff, true);
        assert!(flagged.public_api_or_schema.is_flagged());
        assert_eq!(flagged.public_api_note(), "public API changed");

        let schema_diff = "--- a/schema.sql\n+++ b/schema.sql\n@@ -1,1 +1,2 @@\n CREATE TABLE users (id INT);\n+ALTER TABLE users ADD COLUMN role TEXT;\n";
        assert!(check_architecture(&allow, &[], schema_diff, true)
            .public_api_or_schema
            .is_flagged());

        let allowed = AllowSpec {
            public_api_change: true,
            ..AllowSpec::default()
        };
        assert_eq!(
            check_architecture(&allowed, &[], pub_diff, true).public_api_or_schema,
            ArchStatus::Allowed
        );
    }

    #[test]
    fn arch_module_links_and_codegraph_unverified_fixtures() {
        let allow = AllowSpec::default();
        let clean_diff =
            "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -1,1 +1,1 @@\n-let x = 1;\n+let x = 2;\n";

        // Passing fixture when codegraph is available.
        let with_cg = check_architecture(&allow, &[], clean_diff, true);
        assert_eq!(with_cg.module_links, ArchStatus::Pass);
        assert!(!with_cg.requires_frontier_review);

        // Step 0.3 fallback: when codegraph is unavailable, mark unverified and require review.
        let without_cg = check_architecture(&allow, &[], clean_diff, false);
        assert!(without_cg.module_links.is_unverified());
        assert!(without_cg.requires_frontier_review);
        assert_eq!(without_cg.unverified_names(), vec!["module_links"]);

        // Failing fixture: explicit new cross-module import.
        let link_diff = "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -1,1 +1,2 @@\n+use crate::eval::compute;\n fn parse() {}\n";
        let flagged = check_architecture(&allow, &[], link_diff, false);
        assert!(flagged.module_links.is_flagged());
        assert!(flagged.requires_frontier_review);
    }

    #[test]
    fn validate_card_paths_and_accept_cmd_reject_bad_cards() {
        let (dir, _git_exe) = make_temp_repo("validate-early");
        let base_card =
            |bounds: Vec<&str>, test_files: Vec<&str>, cmd: &str, new_files: bool| TaskCard {
                task_type: "pattern_edit".to_string(),
                goal: "Update parser".to_string(),
                symbols: vec![],
                decisions: vec![],
                write_bounds: bounds.into_iter().map(str::to_string).collect(),
                accept: AcceptSpec {
                    cmd: cmd.to_string(),
                    test_files: test_files.into_iter().map(str::to_string).collect(),
                    supplied_tests: vec![],
                    cases: vec![],
                },
                allow: AllowSpec {
                    new_files,
                    ..AllowSpec::default()
                },
            };

        // Missing write_bounds path rejected when new_files=false, allowed when true.
        let missing_wb = base_card(vec!["src/missing.rs"], vec![], "echo ok", false);
        assert!(validate_card_paths(&dir, &missing_wb)
            .unwrap_err()
            .contains("does not exist"));
        let allow_new = base_card(vec!["src/missing.rs"], vec![], "echo ok", true);
        assert!(validate_card_paths(&dir, &allow_new).is_ok());

        // Missing accept.test_files rejected.
        let missing_tf = base_card(
            vec!["src/parser.rs"],
            vec!["tests/nope.rs"],
            "echo ok",
            false,
        );
        assert!(validate_card_paths(&dir, &missing_tf)
            .unwrap_err()
            .contains("accept.test_files"));

        // Valid paths pass.
        let ok_card = base_card(
            vec!["src/parser.rs"],
            vec!["tests/parser_test.rs"],
            "echo ok",
            false,
        );
        assert!(validate_card_paths(&dir, &ok_card).is_ok());

        // Unbalanced quotes and nonexistent executable rejected.
        assert!(validate_accept_cmd(&dir, "echo \"unclosed")
            .unwrap_err()
            .contains("unbalanced quotes"));
        assert!(
            validate_accept_cmd(&dir, "definitely_missing_test_runner_xyz --all")
                .unwrap_err()
                .contains("not found")
        );
        assert!(validate_accept_cmd(&dir, "echo ok").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn supplied_tests_fail_first_precheck_runs_in_sandbox_and_cleans_up() {
        let (dir, git_exe) = make_temp_repo("precheck-wt");
        let head_before = head_sha(&git_exe, &dir);

        // Already-passing supplied test must be refused.
        let passing_card = TaskCard {
            task_type: "pattern_edit".to_string(),
            goal: "Fix bug".to_string(),
            symbols: vec![],
            decisions: vec![],
            write_bounds: vec!["src/parser.rs".to_string()],
            accept: AcceptSpec {
                cmd: "exit 0".to_string(),
                test_files: vec![],
                supplied_tests: vec![SuppliedTest {
                    path: "tests/repro.rs".to_string(),
                    content: "ok\n".to_string(),
                }],
                cases: vec![],
            },
            allow: AllowSpec::default(),
        };
        let err = check_supplied_tests_fail_first_sandboxed(
            &git_exe,
            &dir,
            &passing_card,
            Duration::from_secs(15),
            &[],
        )
        .unwrap_err();
        assert!(err.contains("already passed"), "unexpected err: {err}");

        // Failing supplied test passes the precheck.
        let mut failing_card = passing_card;
        failing_card.accept.cmd = "exit 1".to_string();
        assert!(check_supplied_tests_fail_first_sandboxed(
            &git_exe,
            &dir,
            &failing_card,
            Duration::from_secs(15),
            &[],
        )
        .is_ok());

        // Repo HEAD is untouched and no leftover supplied test file exists.
        assert_eq!(head_sha(&git_exe, &dir), head_before);
        assert!(!dir.join("tests/repro.rs").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
