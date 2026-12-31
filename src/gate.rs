use crate::git;
use crate::sandbox::RunResult;
use crate::task_card::{AcceptSpec, SuppliedTest};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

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

pub fn classify_protected_path(rel_path: &str, accept_test_files: &[String]) -> Option<&'static str> {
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

    // Gate & automationjob config.
    if norm.starts_with(".automationjob/")
        || norm == ".automationjob"
        || norm.starts_with(".codegraph/")
        || norm == ".codegraph"
        || matches!(file_name, "gate.json" | "gate.toml" | "task_card.json")
    {
        return Some("gate_config");
    }

    // CI files.
    if norm.starts_with(".github/workflows/")
        || norm.starts_with(".github/actions/")
        || norm.starts_with(".circleci/")
        || norm.starts_with(".buildkite/")
        || matches!(
            file_name,
            ".gitlab-ci.yml" | "azure-pipelines.yml" | "jenkinsfile" | ".travis.yml" | "appveyor.yml"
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
    let _ = git::commit_worktree_changes(
        git_exe,
        wt_dir,
        "automationjob: stage supplied acceptance tests",
    )?;
    Ok(staged)
}

// --- diff comparison against base commit ---

pub fn check_protected_paths(
    git_exe: &Path,
    wt_dir: &Path,
    base_sha: &str,
    accept_test_files: &[String],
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
            if let Some(cat) = classify_protected_path(&old_path, accept_test_files) {
                let key = format!("R:{old_path}:{cat}");
                if seen.insert(key) {
                    violations.push(ProtectedViolation {
                        path: old_path,
                        change: "renamed_from".to_string(),
                        category: cat,
                    });
                }
            }
            if let Some(cat) = classify_protected_path(&new_path, accept_test_files) {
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
            if let Some(cat) = classify_protected_path(&new_path, accept_test_files) {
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
            if let Some(cat) = classify_protected_path(&path, accept_test_files) {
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
            if let Some(cat) = classify_protected_path(&path, accept_test_files) {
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
    let digits: String = s.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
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
                    let n = before.split_whitespace().last().and_then(parse_leading_u64).unwrap_or(0);
                    rust_passed += n;
                } else if let Some(before) = p.strip_suffix(" failed") {
                    let n = before.split_whitespace().last().and_then(parse_leading_u64).unwrap_or(0);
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
    let lines: Vec<String> = combined.lines().map(|l| l.trim().to_ascii_lowercase()).collect();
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
        let missing = verify_required_cases(
            &accept.cases,
            &post_result.stdout,
            &post_result.stderr,
        );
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
        let dir = std::env::temp_dir().join(format!("automationjob-gate-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let git_exe = PathBuf::from("git");
        assert!(git::git_cmd(&git_exe, &dir, &["init", "-b", "main"]).unwrap().success);
        let _ = git::git_cmd(&git_exe, &dir, &["config", "user.name", "Test"]);
        let _ = git::git_cmd(&git_exe, &dir, &["config", "user.email", "test@local"]);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::create_dir_all(dir.join(".github/workflows")).unwrap();
        fs::write(dir.join("src/parser.rs"), "pub fn parse() {}\n").unwrap();
        fs::write(dir.join("tests/parser_test.rs"), "#[test] fn ok() {}\n").unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(dir.join("Cargo.lock"), "# lock\n").unwrap();
        fs::write(dir.join("build.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join(".github/workflows/ci.yml"), "name: ci\n").unwrap();
        fs::write(dir.join("gate.json"), "{}\n").unwrap();
        assert!(git::git_cmd(&git_exe, &dir, &["add", "-A"]).unwrap().success);
        assert!(git::git_cmd(&git_exe, &dir, &["commit", "-m", "base"]).unwrap().success);
        (dir, git_exe)
    }

    fn head_sha(git_exe: &Path, dir: &Path) -> String {
        git::git_cmd(git_exe, dir, &["rev-parse", "HEAD"]).unwrap().stdout.trim().to_string()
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
        assert!(check_protected_paths(&git_exe, &dir, &base, &tests).unwrap().is_empty());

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
                v.iter().any(|x| x.path == rel && x.category == expected_cat),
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
        assert!(v.iter().any(|x| x.path == "tests/parser_test.rs" && x.change == "deleted"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renaming_protected_file_fails_gate() {
        let (dir, git_exe) = make_temp_repo("rename");
        let base = head_sha(&git_exe, &dir);
        let tests = vec!["tests/parser_test.rs".to_string()];

        assert!(git::git_cmd(&git_exe, &dir, &["mv", "Cargo.lock", "Cargo.lock.bak"]).unwrap().success);
        let v = check_protected_paths(&git_exe, &dir, &base, &tests).unwrap();
        assert!(v.iter().any(|x| x.path == "Cargo.lock" && x.category == "lockfile"));

        // Renaming an innocent file onto a protected path also fails.
        assert!(git::git_cmd(&git_exe, &dir, &["mv", "Cargo.lock.bak", "Cargo.lock"]).unwrap().success);
        fs::write(dir.join("notes.txt"), "hi\n").unwrap();
        assert!(git::git_cmd(&git_exe, &dir, &["add", "notes.txt"]).unwrap().success);
        assert!(git::git_cmd(&git_exe, &dir, &["mv", "notes.txt", "Makefile"]).unwrap().success);
        let v = check_protected_paths(&git_exe, &dir, &base, &tests).unwrap();
        assert!(v.iter().any(|x| x.path == "Makefile" && x.category == "build_script"));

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
        assert_ne!(before, after, "supplied test must be committed before snapshot");

        // Now modifying the newly committed supplied test fails the gate.
        fs::write(dir.join("tests/new_case.rs"), "#[test] fn weakened() {}\n").unwrap();
        let v = check_protected_paths(&git_exe, &dir, &after, &staged).unwrap();
        assert!(v.iter().any(|x| x.path == "tests/new_case.rs" && x.category == "acceptance_test"));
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
        assert!(evaluate_pre_worker("lint_fix", &lint_accept, &mk_result(Some(1), "", "warning")).is_ok());
        assert!(evaluate_pre_worker("lint_fix", &lint_accept, &mk_result(Some(0), "", "")).is_err());

        // Compiler/linter passing output (no test runner markers) must pass post-worker.
        let lint_post = evaluate_post_worker("lint_fix", &lint_accept, &mk_result(Some(0), "", "Finished `dev` profile"));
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
        assert!(requires_pre_worker_failure("pattern_edit", &supplied_accept));
        assert!(evaluate_pre_worker("pattern_edit", &supplied_accept, &mk_result(Some(0), "", "")).is_err());
        assert!(evaluate_pre_worker("pattern_edit", &supplied_accept, &mk_result(Some(101), "", "FAILED")).is_ok());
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

            let fail = evaluate_post_worker(task_type, &accept, &mk_result(Some(101), "", "test failed"));
            assert!(!fail.passed);
            assert!(fail.reason.unwrap().contains("exit 101"));
        }
    }

    #[test]
    fn tests_from_cases_requires_every_case_to_appear_and_run() {
        let accept = mk_accept(vec![], vec!["case_empty", "case_invalid"]);
        let all_ran = "running 2 tests\ntest case_empty ... ok\ntest case_invalid ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;";
        assert!(evaluate_post_worker("tests_from_cases", &accept, &mk_result(Some(0), all_ran, "")).passed);

        let missing_one = "running 1 test\ntest case_empty ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;";
        let res = evaluate_post_worker("tests_from_cases", &accept, &mk_result(Some(0), missing_one, ""));
        assert!(!res.passed);
        assert_eq!(res.missing_cases, vec!["case_invalid"]);

        let ignored_one = "running 2 tests\ntest case_empty ... ok\ntest case_invalid ... ignored\ntest result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out;";
        let res = evaluate_post_worker("tests_from_cases", &accept, &mk_result(Some(0), ignored_one, ""));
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
        assert!(detect_zero_tests("collected 0 items\nno tests ran in 0.01s", ""));
        assert!(detect_zero_tests("", "Ran 0 tests in 0.000s\n\nOK"));
        assert!(detect_zero_tests("? pkg [no tests to run]", ""));
        assert!(detect_zero_tests("# tests 0\n# pass 0\n", ""));
        assert!(detect_zero_tests("No test files found, exiting with code 0", ""));
    }
}
