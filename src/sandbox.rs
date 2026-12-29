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
    timeout: Duration,
) -> Result<RunResult, String> {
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

    let at_file = format!("@{}", strip_win_prefix(instructions_path).display());
    cmd.args(["--mode", "json", "--print", "--", &at_file]);
    cmd.arg("Follow the attached instructions strictly and stay inside the allowed write bounds.");

    spawn_and_capture(cmd, timeout, Some(events_path), Some(stderr_path))
}
