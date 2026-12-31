use crate::config::{default_agent_profiles, AgentProfile, Config};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

// --- discovery ---

#[derive(Debug, Clone)]
pub struct AgentInfo {
    pub name: String,
    pub dir: PathBuf,
    pub has_agents_md: bool,
    pub skill_paths: Vec<PathBuf>,
    pub summary: String,
}

pub fn packaged_agents_dir() -> Option<PathBuf> {
    if let Ok(cwd) = env::current_dir() {
        let p = cwd.join("agents");
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            for ancestor in dir.ancestors().take(4) {
                let p = ancestor.join("agents");
                if p.is_dir() {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn read_summary(md_path: &Path) -> String {
    let Ok(content) = fs::read_to_string(md_path) else {
        return String::new();
    };
    for line in content.lines().take(20) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "---" {
            continue;
        }
        let cleaned = trimmed.trim_start_matches('#').trim();
        if cleaned.len() > 72 {
            return format!("{}...", &cleaned[..69]);
        }
        return cleaned.to_string();
    }
    String::new()
}

pub fn collect_skill_paths(skills_dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(skills_dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let is_md = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("md"))
                .unwrap_or(false);
            if is_md {
                found.push(path);
            }
        } else if path.is_dir() {
            let skill_md = path.join("SKILL.md");
            if skill_md.is_file() {
                found.push(skill_md);
            }
        }
    }
    found.sort();
    found
}

pub fn list_agents(agents_dir: &Path) -> Vec<AgentInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(agents_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = match dir.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        let md = dir.join("AGENTS.md");
        let has_agents_md = md.is_file();
        let summary = if has_agents_md {
            read_summary(&md)
        } else {
            String::new()
        };
        let skill_paths = collect_skill_paths(&dir.join("skills"));
        out.push(AgentInfo {
            name,
            dir,
            has_agents_md,
            skill_paths,
            summary,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("Failed to create directory {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("Failed to read directory {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "Failed to copy {} to {}: {e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

pub fn packaged_skills_dir() -> Option<PathBuf> {
    let candidates = [Path::new(".agents").join("skills"), PathBuf::from("skills")];
    if let Ok(cwd) = env::current_dir() {
        for rel in &candidates {
            let p = cwd.join(rel);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            for ancestor in dir.ancestors().take(4) {
                for rel in &candidates {
                    let p = ancestor.join(rel);
                    if p.is_dir() {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

fn copy_dir_missing(src: &Path, dst: &Path, overwrite: bool) -> Result<usize, String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("Failed to create directory {}: {e}", dst.display()))?;
    let mut copied = 0;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("Failed to read directory {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copied += copy_dir_missing(&src_path, &dst_path, overwrite)?;
        } else if overwrite || !dst_path.exists() {
            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "Failed to copy {} to {}: {e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
            copied += 1;
        }
    }
    Ok(copied)
}

pub fn sync_packaged_skills(target_dir: &Path, overwrite: bool) -> Result<usize, String> {
    let Some(src_root) = packaged_skills_dir() else {
        return Ok(0);
    };
    fs::create_dir_all(target_dir).map_err(|e| {
        format!(
            "Failed to create skills directory {}: {e}",
            target_dir.display()
        )
    })?;
    let mut synced = 0;
    let entries = fs::read_dir(&src_root).map_err(|e| {
        format!(
            "Failed to read skills directory {}: {e}",
            src_root.display()
        )
    })?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = target_dir.join(entry.file_name());
        if src_path.is_dir() {
            let count = copy_dir_missing(&src_path, &dst_path, overwrite)?;
            if count > 0 {
                println!(
                    "  Synced skills folder: {} -> {} ({} file(s))",
                    entry.file_name().to_string_lossy(),
                    dst_path.display(),
                    count
                );
                synced += count;
            }
        } else if overwrite || !dst_path.exists() {
            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "Failed to copy {} to {}: {e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
            println!(
                "  Synced skill: {} -> {}",
                entry.file_name().to_string_lossy(),
                dst_path.display()
            );
            synced += 1;
        }
    }
    Ok(synced)
}

pub fn list_agents_multi(base_dir: &Path, extra_dirs: &[String]) -> Vec<AgentInfo> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for agent in list_agents(base_dir) {
        seen.insert(agent.name.to_ascii_lowercase());
        out.push(agent);
    }

    for raw in extra_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let dir = Path::new(trimmed);
        if !dir.is_dir() {
            continue;
        }
        for agent in list_agents(dir) {
            if seen.insert(agent.name.to_ascii_lowercase()) {
                out.push(agent);
            }
        }
    }

    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn sync_packaged_agents(target_dir: &Path, overwrite: bool) -> Result<usize, String> {
    sync_packaged_agents_ex(target_dir, overwrite, false)
}

pub fn sync_packaged_agents_ex(
    target_dir: &Path,
    overwrite: bool,
    quiet: bool,
) -> Result<usize, String> {
    let Some(src_root) = packaged_agents_dir() else {
        return Ok(0);
    };
    fs::create_dir_all(target_dir).map_err(|e| {
        format!(
            "Failed to create agents directory {}: {e}",
            target_dir.display()
        )
    })?;
    let mut synced = 0;
    for agent in list_agents(&src_root) {
        let dest = target_dir.join(&agent.name);
        if dest.exists() && !overwrite {
            continue;
        }
        copy_dir_recursive(&agent.dir, &dest)?;
        if !quiet {
            println!("  Synced agent: {} -> {}", agent.name, dest.display());
        } else {
            eprintln!("  Synced agent: {} -> {}", agent.name, dest.display());
        }
        synced += 1;
    }
    Ok(synced)
}

pub fn resolve_profile(cfg: &Config, agent: &AgentInfo) -> AgentProfile {
    let mut profile = cfg
        .agent_profiles
        .get(&agent.name)
        .cloned()
        .or_else(|| default_agent_profiles().remove(&agent.name))
        .unwrap_or_default();

    for skill in &agent.skill_paths {
        let s = skill.to_string_lossy().to_string();
        if !profile
            .skills
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&s))
        {
            profile.skills.push(s);
        }
    }

    profile
}

pub fn format_agent_line(idx: usize, info: &AgentInfo) -> String {
    let mut tags = Vec::new();
    tags.push(if info.has_agents_md {
        "AGENTS.md"
    } else {
        "no AGENTS.md"
    });
    if !info.skill_paths.is_empty() {
        tags.push("skills");
    }
    if info.summary.is_empty() {
        format!("{}) {} [{}]", idx + 1, info.name, tags.join(", "))
    } else {
        format!(
            "{}) {} [{}] - {}",
            idx + 1,
            info.name,
            tags.join(", "),
            info.summary
        )
    }
}
