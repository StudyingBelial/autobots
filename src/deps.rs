use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

// --- resolved binaries ---

#[derive(Debug, Clone)]
pub struct Toolchain {
    pub git: PathBuf,
    pub node: PathBuf,
    pub pi: PathBuf,
}

#[derive(Debug, Clone)]
pub enum PiInvocation {
    NodeLauncher { node: PathBuf, launcher: PathBuf },
    Direct(PathBuf),
}

pub fn find_executable(names: &[&str], fallbacks: &[PathBuf]) -> Option<PathBuf> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    for fb in fallbacks {
        if fb.is_file() {
            return Some(fb.clone());
        }
    }
    None
}

fn locate_git() -> Option<PathBuf> {
    let mut fallbacks = vec![PathBuf::from(r"C:\Program Files\Git\cmd\git.exe")];
    if let Ok(local) = env::var("LOCALAPPDATA") {
        fallbacks.push(Path::new(&local).join(r"Programs\Git\cmd\git.exe"));
    }
    find_executable(&["git.exe", "git"], &fallbacks)
}

fn locate_node() -> Option<PathBuf> {
    let mut fallbacks = vec![PathBuf::from(r"C:\Program Files\nodejs\node.exe")];
    if let Ok(local) = env::var("LOCALAPPDATA") {
        fallbacks.push(Path::new(&local).join(r"pi-node\current\node.exe"));
    }
    find_executable(&["node.exe", "node"], &fallbacks)
}

fn locate_npm() -> Option<PathBuf> {
    let mut fallbacks = vec![
        PathBuf::from(r"C:\Program Files\nodejs\npm.cmd"),
        PathBuf::from(r"C:\Program Files\nodejs\npm.exe"),
    ];
    if let Ok(local) = env::var("LOCALAPPDATA") {
        fallbacks.push(Path::new(&local).join(r"pi-node\current\npm.cmd"));
    }
    find_executable(&["npm.cmd", "npm.exe", "npm"], &fallbacks)
}

fn locate_pi() -> Option<PathBuf> {
    let mut fallbacks = Vec::new();
    if let Ok(profile) = env::var("USERPROFILE") {
        fallbacks.push(Path::new(&profile).join(r".pi\agent\bin\pi.cmd"));
        fallbacks.push(Path::new(&profile).join(r".pi\agent\bin\pi.exe"));
    }
    if let Ok(appdata) = env::var("APPDATA") {
        fallbacks.push(Path::new(&appdata).join(r"npm\pi.cmd"));
    }
    find_executable(&["pi.cmd", "pi.exe", "pi"], &fallbacks)
}

pub fn resolve_pi_invocation(tc: &Toolchain) -> PiInvocation {
    if let Some(parent) = tc.pi.parent() {
        let launcher = parent.join("pi-launcher.js");
        if launcher.is_file() {
            return PiInvocation::NodeLauncher {
                node: tc.node.clone(),
                launcher,
            };
        }
    }
    PiInvocation::Direct(tc.pi.clone())
}

// --- check and install ---

fn run_install_cmd(program: &str, args: &[&str]) -> bool {
    println!("Installing via: {program} {}", args.join(" "));
    Command::new(program)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn try_install_winget(id: &str) -> bool {
    if find_executable(&["winget.exe"], &[]).is_none() {
        eprintln!("winget.exe not found; install {id} manually.");
        return false;
    }
    run_install_cmd(
        "winget",
        &[
            "install",
            "--id",
            id,
            "-e",
            "--source",
            "winget",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
    )
}

fn try_install_pi(npm: &Path) -> bool {
    println!("Installing Pi coding agent via npm...");
    let ok = Command::new(npm)
        .args(["install", "-g", "@earendil-works/pi-coding-agent"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        return true;
    }
    println!("Retrying Pi install via official PowerShell installer...");
    run_install_cmd(
        "powershell.exe",
        &[
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "irm https://pi.dev/install.ps1 | iex",
        ],
    )
}

fn print_version(label: &str, exe: &Path, args: &[&str]) {
    let ver = Command::new(exe)
        .args(args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if ver.is_empty() {
        println!("  [OK] {label:<4} -> {}", exe.display());
    } else {
        println!("  [OK] {label:<4} -> {} ({ver})", exe.display());
    }
}

pub fn ensure_dependencies(install_missing: bool) -> Result<Toolchain, String> {
    ensure_dependencies_ex(install_missing, false)
}

pub fn ensure_dependencies_ex(install_missing: bool, quiet: bool) -> Result<Toolchain, String> {
    if !quiet {
        println!("=== DEPENDENCY CHECK ===");
    }

    let mut git = locate_git();
    if git.is_none() {
        if !quiet {
            println!("  [MISSING] git");
        }
        if install_missing {
            let _ = try_install_winget("Git.Git");
            git = locate_git();
        }
    }

    let mut node = locate_node();
    if node.is_none() {
        if !quiet {
            println!("  [MISSING] node");
        }
        if install_missing {
            let _ = try_install_winget("OpenJS.NodeJS.LTS");
            node = locate_node();
        }
    }

    let mut npm = locate_npm();
    if npm.is_none() && node.is_some() {
        npm = node
            .as_ref()
            .and_then(|n| n.parent())
            .map(|p| p.join("npm.cmd"))
            .filter(|p| p.is_file());
    }
    if npm.is_none() && !quiet {
        println!("  [MISSING] npm");
    }

    let mut pi = locate_pi();
    if pi.is_none() {
        if !quiet {
            println!("  [MISSING] pi");
        }
        if install_missing {
            if let Some(ref npm_path) = npm {
                let _ = try_install_pi(npm_path);
                pi = locate_pi();
            } else if !quiet {
                eprintln!("Cannot install pi before npm/node is available.");
            }
        }
    }

    let mut missing = Vec::new();
    if let Some(ref p) = git {
        if !quiet {
            print_version("git", p, &["--version"]);
        }
    } else {
        missing.push("git");
    }
    if let Some(ref p) = node {
        if !quiet {
            print_version("node", p, &["--version"]);
        }
    } else {
        missing.push("node");
    }
    if let Some(ref p) = npm {
        if !quiet {
            print_version("npm", p, &["--version"]);
        }
    } else {
        missing.push("npm");
    }
    if let Some(ref p) = pi {
        if !quiet {
            print_version("pi", p, &["--version"]);
        }
    } else {
        missing.push("pi");
    }

    if !missing.is_empty() {
        return Err(format!(
            "Missing required dependencies: {}. Run `automationjob check-deps --install` or `automationjob setup`.",
            missing.join(", ")
        ));
    }

    Ok(Toolchain {
        git: git.unwrap(),
        node: node.unwrap(),
        pi: pi.unwrap(),
    })
}

pub fn run_check(install: bool) -> Result<(), String> {
    let _ = ensure_dependencies(install)?;
    println!("All dependencies verified.");
    Ok(())
}
