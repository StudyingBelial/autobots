use crate::deps::PiInvocation;
use crate::git::strip_win_prefix;
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

// --- win32 job object ---

struct JobGuard {
    handle: HANDLE,
}

impl JobGuard {
    fn new() -> Option<Self> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }

    fn assign(&self, child: &Child) -> bool {
        unsafe {
            let proc_handle = child.as_raw_handle() as HANDLE;
            AssignProcessToJobObject(self.handle, proc_handle) != 0
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                CloseHandle(self.handle);
            }
        }
    }
}

// --- process execution ---

#[derive(Debug, Clone)]
pub struct RunResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_secs: u64,
    pub stdout: String,
    pub stderr: String,
}

impl RunResult {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

fn spawn_and_capture(
    mut cmd: Command,
    timeout: Duration,
    stdout_path: Option<&Path>,
    stderr_path: Option<&Path>,
) -> Result<RunResult, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let start = Instant::now();
    let job = JobGuard::new();
    let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn process: {e}"))?;
    if let Some(ref j) = job {
        let _ = j.assign(&child);
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    drop(job);
                    break child.wait().ok();
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(_) => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };

    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes).to_string();
    let stderr = String::from_utf8_lossy(&stderr_bytes).to_string();

    if let Some(p) = stdout_path {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = File::create(p).and_then(|mut f| std::io::Write::write_all(&mut f, &stdout_bytes));
    }
    if let Some(p) = stderr_path {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = File::create(p).and_then(|mut f| std::io::Write::write_all(&mut f, &stderr_bytes));
    }

    Ok(RunResult {
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        duration_secs: start.elapsed().as_secs(),
        stdout,
        stderr,
    })
}

pub fn run_powershell_cmd(
    command_str: &str,
    cwd: &Path,
    timeout: Duration,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Result<RunResult, String> {
    let mut cmd = Command::new("powershell.exe");
    cmd.current_dir(cwd)
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", command_str]);
    spawn_and_capture(cmd, timeout, Some(stdout_path), Some(stderr_path))
}

pub fn has_session_files(session_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(session_dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        p.is_file()
            && p.extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("jsonl"))
                .unwrap_or(false)
            && p.metadata().map(|m| m.len() > 0).unwrap_or(false)
    })
}

fn build_pi_command(
    invocation: &PiInvocation,
    worktree_dir: &Path,
    session_dir: &Path,
    provider: &str,
    model: &str,
    agents_md: Option<&Path>,
    tools: &[String],
    exclude_tools: &[String],
    extensions: &[String],
    skills: &[String],
    instructions_path: &Path,
    feedback_path: Option<&Path>,
    continue_session: bool,
) -> Command {
    let mut cmd = match invocation {
        PiInvocation::NodeLauncher { node, launcher } => {
            let mut c = Command::new(node);
            c.arg(strip_win_prefix(launcher));
            c
        }
        PiInvocation::Direct(pi) => Command::new(pi),
    };

    cmd.current_dir(strip_win_prefix(worktree_dir));
    cmd.args(["--provider", provider, "--model", model]);
    cmd.arg("--session-dir").arg(strip_win_prefix(session_dir));
    if continue_session {
        cmd.arg("--continue");
    }

    if let Some(md) = agents_md {
        cmd.arg("--append-system-prompt").arg(strip_win_prefix(md));
    }
    if !tools.is_empty() {
        cmd.arg("--tools").arg(tools.join(","));
    }
    if !exclude_tools.is_empty() {
        cmd.arg("--exclude-tools").arg(exclude_tools.join(","));
    }
    for ext in extensions {
        let trimmed = ext.trim();
        if !trimmed.is_empty() {
            cmd.arg("--extension").arg(trimmed);
        }
    }
    for skill in skills {
        let trimmed = skill.trim();
        if !trimmed.is_empty() {
            cmd.arg("--skill").arg(trimmed);
        }
    }

    cmd.args(["--mode", "json", "--print", "--"]);
    if let Some(fb) = feedback_path {
        if !continue_session {
            let at_instructions = format!("@{}", strip_win_prefix(instructions_path).display());
            cmd.arg(&at_instructions);
        }
        let at_feedback = format!("@{}", strip_win_prefix(fb).display());
        cmd.arg(&at_feedback);
        cmd.arg("Address all issues in the feedback file strictly, stay inside the allowed write bounds, and end with STATUS: PASS, STATUS: FAIL, or STATUS: BLOCKED.");
    } else {
        let at_file = format!("@{}", strip_win_prefix(instructions_path).display());
        cmd.arg(&at_file);
        cmd.arg("Follow the attached instructions strictly and stay inside the allowed write bounds.");
    }

    cmd
}

#[allow(clippy::too_many_arguments)]
pub fn run_pi_task(
    invocation: &PiInvocation,
    worktree_dir: &Path,
    session_dir: &Path,
    events_path: &Path,
    stderr_path: &Path,
    provider: &str,
    model: &str,
    agents_md: Option<&Path>,
    tools: &[String],
    exclude_tools: &[String],
    extensions: &[String],
    skills: &[String],
    instructions_path: &Path,
    feedback_path: Option<&Path>,
    continue_session: bool,
    timeout: Duration,
) -> Result<RunResult, String> {
    let cmd = build_pi_command(
        invocation,
        worktree_dir,
        session_dir,
        provider,
        model,
        agents_md,
        tools,
        exclude_tools,
        extensions,
        skills,
        instructions_path,
        feedback_path,
        continue_session,
    );
    spawn_and_capture(cmd, timeout, Some(events_path), Some(stderr_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn build_pi_command_uses_continue_and_feedback_properly() {
        let inv = PiInvocation::Direct(std::path::PathBuf::from("pi"));
        let wt = Path::new(r"C:\wt");
        let sess = Path::new(r"C:\sess");
        let instr = Path::new(r"C:\job\t1\instructions.txt");
        let fb = Path::new(r"C:\logs\feedback.txt");

        let first = build_pi_command(
            &inv, wt, sess, "local", "m1", None, &[], &[], &[], &[], instr, None, false,
        );
        let first_args: Vec<String> = first
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!first_args.iter().any(|a| a == "--continue"));
        assert!(first_args.iter().any(|a| a == r"@C:\job\t1\instructions.txt"));

        let cont = build_pi_command(
            &inv, wt, sess, "local", "m1", None, &[], &[], &[], &[], instr, Some(fb), true,
        );
        let cont_args: Vec<String> = cont
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(cont_args.iter().any(|a| a == "--continue"));
        assert!(!cont_args.iter().any(|a| a == r"@C:\job\t1\instructions.txt"));
        assert!(cont_args.iter().any(|a| a == r"@C:\logs\feedback.txt"));

        let fresh_retry = build_pi_command(
            &inv, wt, sess, "local", "m1", None, &[], &[], &[], &[], instr, Some(fb), false,
        );
        let fresh_args: Vec<String> = fresh_retry
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!fresh_args.iter().any(|a| a == "--continue"));
        assert!(fresh_args.iter().any(|a| a == r"@C:\job\t1\instructions.txt"));
        assert!(fresh_args.iter().any(|a| a == r"@C:\logs\feedback.txt"));
    }

    #[test]
    fn has_session_files_detects_non_empty_jsonl() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("automationjob-sess-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        assert!(!has_session_files(&dir));

        fs::write(dir.join("empty.jsonl"), "").unwrap();
        assert!(!has_session_files(&dir));

        fs::write(dir.join("s1.jsonl"), "{\"type\":\"session\"}\n").unwrap();
        assert!(has_session_files(&dir));

        let _ = fs::remove_dir_all(&dir);
    }
}
