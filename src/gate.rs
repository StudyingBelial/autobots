use crate::git;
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
}
