use crate::deps::PiInvocation;
use crate::git::strip_win_prefix;
use crate::redact;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, SetHandleInformation, GENERIC_READ, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, TRUE,
};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, GetTokenInformation, TokenElevation,
    WinBuiltinAdministratorsSid, DISABLE_MAX_PRIVILEGE, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
    TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

const ACTIVE_PROCESS_LIMIT: u32 = 128;
const WAIT_OBJECT_0: u32 = 0;
const STILL_ACTIVE: u32 = 259;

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
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            info.BasicLimitInformation.ActiveProcessLimit = ACTIVE_PROCESS_LIMIT;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                // Fall back to kill-on-close only if host restricts nested job limits.
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                info.BasicLimitInformation.ActiveProcessLimit = 0;
                let ok2 = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok2 == 0 {
                    CloseHandle(handle);
                    return None;
                }
            }
            Some(Self { handle })
        }
    }

    fn assign_handle(&self, proc_handle: HANDLE) -> bool {
        unsafe { AssignProcessToJobObject(self.handle, proc_handle) != 0 }
    }

    fn assign(&self, child: &Child) -> bool {
        self.assign_handle(child.as_raw_handle() as HANDLE)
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

// --- restricted token (drop admin when elevated) ---

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                CloseHandle(self.0);
            }
        }
    }
}

fn is_current_process_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let _guard = HandleGuard(token);
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        ok != 0 && elev.TokenIsElevated != 0
    }
}

fn create_non_admin_restricted_token() -> Option<HandleGuard> {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
        if OpenProcessToken(GetCurrentProcess(), access, &mut token) == 0 {
            return None;
        }
        let _orig = HandleGuard(token);

        let mut admin_sid = [0u8; 68];
        let mut sid_size = admin_sid.len() as u32;
        let have_sid = CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            admin_sid.as_mut_ptr() as *mut _,
            &mut sid_size,
        ) != 0;

        let mut deny_sids = SID_AND_ATTRIBUTES {
            Sid: admin_sid.as_mut_ptr() as *mut _,
            Attributes: 0,
        };
        let mut restricted: HANDLE = std::ptr::null_mut();
        let ok = CreateRestrictedToken(
            token,
            DISABLE_MAX_PRIVILEGE,
            if have_sid { 1 } else { 0 },
            if have_sid {
                &mut deny_sids
            } else {
                std::ptr::null_mut()
            },
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            &mut restricted,
        );
        if ok == 0 || restricted.is_null() {
            return None;
        }
        Some(HandleGuard(restricted))
    }
}

// --- env sanitization and quoting ---

fn build_sanitized_env(task_temp_dir: Option<&Path>) -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    for (k, v) in std::env::vars() {
        if redact::is_secret_env_name(&k) {
            continue;
        }
        env_map.insert(k, v);
    }
    if let Some(tmp) = task_temp_dir {
        let _ = fs::create_dir_all(tmp);
        let tmp_str = strip_win_prefix(tmp).to_string_lossy().to_string();
        env_map.insert("TEMP".to_string(), tmp_str.clone());
        env_map.insert("TMP".to_string(), tmp_str.clone());
        env_map.insert("TMPDIR".to_string(), tmp_str);
    }
    env_map
}

fn apply_sanitized_env(cmd: &mut Command, task_temp_dir: Option<&Path>) {
    cmd.env_clear();
    for (k, v) in build_sanitized_env(task_temp_dir) {
        cmd.env(k, v);
    }
}

fn to_wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'))
    {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            out.extend(std::iter::repeat('\\').take(backslashes * 2 + 1));
            out.push('"');
            backslashes = 0;
        } else {
            out.extend(std::iter::repeat('\\').take(backslashes));
            out.push(ch);
            backslashes = 0;
        }
    }
    out.extend(std::iter::repeat('\\').take(backslashes * 2));
    out.push('"');
    out
}

fn build_command_line(program: &str, args: &[String]) -> Vec<u16> {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_windows_arg(program));
    for a in args {
        parts.push(quote_windows_arg(a));
    }
    let joined = parts.join(" ");
    to_wide_null(OsStr::new(&joined))
}

fn build_utf16_env_block(env_map: &BTreeMap<String, String>) -> Vec<u16> {
    let mut pairs: Vec<(String, String)> = env_map
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.to_ascii_uppercase().cmp(&b.0.to_ascii_uppercase()));
    let mut block = Vec::new();
    for (k, v) in pairs {
        block.extend(OsStr::new(&format!("{k}={v}")).encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

fn create_pipe_pair() -> Result<(File, HANDLE), String> {
    unsafe {
        let mut read_h: HANDLE = std::ptr::null_mut();
        let mut write_h: HANDLE = std::ptr::null_mut();
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: TRUE,
        };
        if CreatePipe(&mut read_h, &mut write_h, &sa, 0) == 0 {
            return Err("Failed to create pipe for restricted process.".to_string());
        }
        SetHandleInformation(read_h, HANDLE_FLAG_INHERIT, 0);
        let read_file = File::from_raw_handle(read_h as _);
        Ok((read_file, write_h))
    }
}

// --- process execution ---

#[derive(Debug, Clone)]
pub struct RunResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_secs: u64,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
}

impl RunResult {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

pub type LineCallback = Arc<dyn Fn(&str) + Send + Sync>;

fn flush_line(
    raw_line: &[u8],
    has_newline: bool,
    file: &mut Option<File>,
    on_line: &Option<LineCallback>,
    extra_secrets: &[String],
    all_bytes: &mut Vec<u8>,
) {
    let text = String::from_utf8_lossy(raw_line);
    let redacted = redact::redact_secrets(&text, extra_secrets);
    if let Some(ref mut f) = file {
        let _ = f.write_all(redacted.as_bytes());
        if has_newline {
            let _ = f.write_all(b"\n");
        }
        let _ = f.flush();
    }
    if let Some(ref cb) = on_line {
        cb(redacted.trim_end_matches('\r'));
    }
    all_bytes.extend_from_slice(redacted.as_bytes());
    if has_newline {
        all_bytes.push(b'\n');
    }
}

fn stream_pipe<R: Read>(
    pipe: Option<R>,
    log_path: Option<PathBuf>,
    on_line: Option<LineCallback>,
    extra_secrets: Vec<String>,
) -> Vec<u8> {
    const MAX_LINE_BUF: usize = 65_536;
    let mut all_bytes = Vec::new();
    let mut file = log_path.and_then(|p| {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        File::create(&p).ok()
    });

    if let Some(mut r) = pipe {
        let mut chunk = [0u8; 4096];
        let mut line_buf: Vec<u8> = Vec::new();
        loop {
            match r.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    for &b in &chunk[..n] {
                        if b == b'\n' {
                            flush_line(
                                &line_buf,
                                true,
                                &mut file,
                                &on_line,
                                &extra_secrets,
                                &mut all_bytes,
                            );
                            line_buf.clear();
                        } else {
                            line_buf.push(b);
                            if line_buf.len() >= MAX_LINE_BUF {
                                flush_line(
                                    &line_buf,
                                    false,
                                    &mut file,
                                    &on_line,
                                    &extra_secrets,
                                    &mut all_bytes,
                                );
                                line_buf.clear();
                            }
                        }
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if !line_buf.is_empty() {
            flush_line(
                &line_buf,
                false,
                &mut file,
                &on_line,
                &extra_secrets,
                &mut all_bytes,
            );
        }
    }

    all_bytes
}

struct SpawnSpec {
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    task_temp_dir: Option<PathBuf>,
    env_overrides: BTreeMap<String, String>,
    abort_flag: Option<Arc<AtomicBool>>,
}

fn create_nul_stdin_handle() -> Option<HandleGuard> {
    unsafe {
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: TRUE,
        };
        let nul = to_wide_null(OsStr::new("NUL"));
        let h = CreateFileW(
            nul.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &sa,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(HandleGuard(h))
        }
    }
}

fn spawn_restricted_and_capture(
    spec: &SpawnSpec,
    restricted_token: HANDLE,
    timeout: Duration,
    stdout_path: Option<&Path>,
    stderr_path: Option<&Path>,
    on_stdout_line: Option<LineCallback>,
    on_stderr_line: Option<LineCallback>,
    extra_secrets: &[String],
) -> Result<RunResult, String> {
    let mut env_map = build_sanitized_env(spec.task_temp_dir.as_deref());
    for (k, v) in &spec.env_overrides {
        env_map.insert(k.clone(), v.clone());
    }
    let env_block = build_utf16_env_block(&env_map);
    let mut cmd_line = build_command_line(&spec.program, &spec.args);
    let cwd_w = to_wide_null(strip_win_prefix(&spec.cwd).as_os_str());

    let (out_read, out_write) = create_pipe_pair()?;
    let (err_read, err_write) = match create_pipe_pair() {
        Ok(pair) => pair,
        Err(e) => {
            unsafe { CloseHandle(out_write) };
            return Err(e);
        }
    };
    let stdin_guard = create_nul_stdin_handle();

    let start = Instant::now();
    let job = JobGuard::new();

    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdOutput = out_write;
    si.hStdError = err_write;
    si.hStdInput = stdin_guard
        .as_ref()
        .map(|g| g.0)
        .unwrap_or(INVALID_HANDLE_VALUE);

    let ok = unsafe {
        CreateProcessAsUserW(
            restricted_token,
            std::ptr::null(),
            cmd_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            TRUE,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            env_block.as_ptr() as *const _,
            cwd_w.as_ptr(),
            &si,
            &mut pi,
        )
    };

    // Parent must close write ends immediately so reader threads see EOF.
    unsafe {
        CloseHandle(out_write);
        CloseHandle(err_write);
    }

    if ok == 0 {
        return Err("CreateProcessAsUserW failed for restricted token.".to_string());
    }

    let proc_guard = HandleGuard(pi.hProcess);
    let thread_guard = HandleGuard(pi.hThread);
    if let Some(ref j) = job {
        let _ = j.assign_handle(proc_guard.0);
    }
    unsafe { ResumeThread(thread_guard.0) };

    let out_log = stdout_path.map(Path::to_path_buf);
    let err_log = stderr_path.map(Path::to_path_buf);
    let sec_out = extra_secrets.to_vec();
    let sec_err = extra_secrets.to_vec();
    let out_handle =
        thread::spawn(move || stream_pipe(Some(out_read), out_log, on_stdout_line, sec_out));
    let err_handle =
        thread::spawn(move || stream_pipe(Some(err_read), err_log, on_stderr_line, sec_err));

    let mut timed_out = false;
    loop {
        let wait = unsafe { WaitForSingleObject(proc_guard.0, 100) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        let aborted = spec
            .abort_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed));
        if aborted || start.elapsed() >= timeout {
            timed_out = !aborted;
            unsafe { TerminateProcess(proc_guard.0, 1) };
            drop(job);
            unsafe { WaitForSingleObject(proc_guard.0, 5_000) };
            break;
        }
    }

    let mut code: u32 = STILL_ACTIVE;
    let exit_code = if unsafe { GetExitCodeProcess(proc_guard.0, &mut code) } != 0 {
        Some(code as i32)
    } else {
        None
    };
    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    let elapsed = start.elapsed();

    Ok(RunResult {
        exit_code,
        timed_out,
        duration_secs: elapsed.as_secs(),
        duration_ms: elapsed.as_millis() as u64,
        stdout: String::from_utf8_lossy(&stdout_bytes).to_string(),
        stderr: String::from_utf8_lossy(&stderr_bytes).to_string(),
    })
}

fn spawn_and_capture(
    spec: &SpawnSpec,
    timeout: Duration,
    stdout_path: Option<&Path>,
    stderr_path: Option<&Path>,
    on_stdout_line: Option<LineCallback>,
    on_stderr_line: Option<LineCallback>,
    extra_secrets: &[String],
) -> Result<RunResult, String> {
    if is_current_process_elevated() {
        match create_non_admin_restricted_token() {
            Some(tok) => {
                match spawn_restricted_and_capture(
                    spec,
                    tok.0,
                    timeout,
                    stdout_path,
                    stderr_path,
                    on_stdout_line.clone(),
                    on_stderr_line.clone(),
                    extra_secrets,
                ) {
                    Ok(res)
                        if res.exit_code == Some(0xC000_0142_u32 as i32)
                            && res.stdout.trim().is_empty()
                            && res.stderr.trim().is_empty() =>
                    {
                        eprintln!(
                            "WARNING: Running elevated and restricted-token spawn hit STATUS_DLL_INIT_FAILED (0xC0000142); falling back to elevated parent token."
                        );
                    }
                    Ok(res) => return Ok(res),
                    Err(e) => {
                        eprintln!(
                            "WARNING: Running elevated and restricted-token spawn failed ({e}); falling back to elevated parent token."
                        );
                    }
                }
            }
            None => {
                eprintln!(
                    "WARNING: Running elevated and failed to create non-admin restricted token; falling back to elevated parent token."
                );
            }
        }
    }

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(strip_win_prefix(&spec.cwd))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_sanitized_env(&mut cmd, spec.task_temp_dir.as_deref());
    for (k, v) in &spec.env_overrides {
        cmd.env(k, v);
    }

    let start = Instant::now();
    let job = JobGuard::new();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn process: {e}"))?;
    if let Some(ref j) = job {
        let _ = j.assign(&child);
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_log = stdout_path.map(Path::to_path_buf);
    let err_log = stderr_path.map(Path::to_path_buf);
    let sec_out = extra_secrets.to_vec();
    let sec_err = extra_secrets.to_vec();

    let out_handle =
        thread::spawn(move || stream_pipe(stdout_pipe, out_log, on_stdout_line, sec_out));
    let err_handle =
        thread::spawn(move || stream_pipe(stderr_pipe, err_log, on_stderr_line, sec_err));

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                let aborted = spec
                    .abort_flag
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::Relaxed));
                if aborted || start.elapsed() >= timeout {
                    timed_out = !aborted;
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
    let elapsed = start.elapsed();

    Ok(RunResult {
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        duration_secs: elapsed.as_secs(),
        duration_ms: elapsed.as_millis() as u64,
        stdout,
        stderr,
    })
}

fn make_console_line_printer(prefix: &'static str, use_stderr: bool) -> LineCallback {
    let lock = Arc::new(Mutex::new(()));
    Arc::new(move |line: &str| {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let _guard = lock.lock().ok();
        if use_stderr {
            let mut err = io::stderr();
            let _ = writeln!(err, "{prefix}{trimmed}");
            let _ = err.flush();
        } else {
            let mut out = io::stdout();
            let _ = writeln!(out, "{prefix}{trimmed}");
            let _ = out.flush();
        }
    })
}

pub fn run_powershell_cmd(
    command_str: &str,
    cwd: &Path,
    timeout: Duration,
    stdout_path: &Path,
    stderr_path: &Path,
    stream_to_console: bool,
    task_temp_dir: Option<&Path>,
    extra_secrets: &[String],
) -> Result<RunResult, String> {
    let spec = SpawnSpec {
        program: "powershell.exe".to_string(),
        args: vec![
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-Command".to_string(),
            command_str.to_string(),
        ],
        cwd: cwd.to_path_buf(),
        task_temp_dir: task_temp_dir.map(Path::to_path_buf),
        env_overrides: BTreeMap::new(),
        abort_flag: None,
    };
    let on_out = stream_to_console.then(|| make_console_line_printer("  | ", false));
    let on_err = stream_to_console.then(|| make_console_line_printer("  ! ", true));
    spawn_and_capture(
        &spec,
        timeout,
        Some(stdout_path),
        Some(stderr_path),
        on_out,
        on_err,
        extra_secrets,
    )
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

fn build_pi_spec(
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
    task_temp_dir: Option<&Path>,
) -> SpawnSpec {
    let (program, mut args) = match invocation {
        PiInvocation::NodeLauncher { node, launcher } => (
            node.to_string_lossy().to_string(),
            vec![strip_win_prefix(launcher).to_string_lossy().to_string()],
        ),
        PiInvocation::Direct(pi) => (pi.to_string_lossy().to_string(), Vec::new()),
    };

    args.extend([
        "--provider".to_string(),
        provider.to_string(),
        "--model".to_string(),
        model.to_string(),
        "--session-dir".to_string(),
        strip_win_prefix(session_dir).to_string_lossy().to_string(),
    ]);
    if continue_session {
        args.push("--continue".to_string());
    }
    if let Some(md) = agents_md {
        args.push("--append-system-prompt".to_string());
        args.push(strip_win_prefix(md).to_string_lossy().to_string());
    }
    if !tools.is_empty() {
        args.push("--tools".to_string());
        args.push(tools.join(","));
    }
    if !exclude_tools.is_empty() {
        args.push("--exclude-tools".to_string());
        args.push(exclude_tools.join(","));
    }
    for ext in extensions {
        let trimmed = ext.trim();
        if !trimmed.is_empty() {
            args.push("--extension".to_string());
            args.push(trimmed.to_string());
        }
    }
    for skill in skills {
        let trimmed = skill.trim();
        if !trimmed.is_empty() {
            args.push("--skill".to_string());
            args.push(trimmed.to_string());
        }
    }

    args.extend([
        "--mode".to_string(),
        "json".to_string(),
        "--print".to_string(),
        "--".to_string(),
    ]);
    if let Some(fb) = feedback_path {
        if !continue_session {
            args.push(format!(
                "@{}",
                strip_win_prefix(instructions_path).display()
            ));
        }
        args.push(format!("@{}", strip_win_prefix(fb).display()));
        args.push("Address all issues in the feedback file strictly, stay inside the allowed write bounds, and end with STATUS: PASS, STATUS: FAIL, or STATUS: BLOCKED.".to_string());
    } else {
        args.push(format!(
            "@{}",
            strip_win_prefix(instructions_path).display()
        ));
        args.push(
            "Follow the attached instructions strictly and stay inside the allowed write bounds."
                .to_string(),
        );
    }

    SpawnSpec {
        program,
        args,
        cwd: worktree_dir.to_path_buf(),
        task_temp_dir: task_temp_dir.map(Path::to_path_buf),
        env_overrides: BTreeMap::new(),
        abort_flag: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_pi_oneshot(
    invocation: &PiInvocation,
    cwd: &Path,
    provider: &str,
    model: &str,
    system_prompt: &str,
    prompt: &str,
    env_overrides: BTreeMap<String, String>,
    timeout: Duration,
    events_path: Option<&Path>,
    stderr_path: Option<&Path>,
    extra_secrets: &[String],
) -> Result<RunResult, String> {
    let (program, mut args) = match invocation {
        PiInvocation::NodeLauncher { node, launcher } => (
            node.to_string_lossy().to_string(),
            vec![strip_win_prefix(launcher).to_string_lossy().to_string()],
        ),
        PiInvocation::Direct(pi) => (pi.to_string_lossy().to_string(), Vec::new()),
    };
    args.extend([
        "--provider".to_string(),
        provider.to_string(),
        "--model".to_string(),
        model.to_string(),
        "--mode".to_string(),
        "json".to_string(),
        "--print".to_string(),
        "--no-session".to_string(),
        "--no-tools".to_string(),
        "--no-context-files".to_string(),
        "--no-extensions".to_string(),
        "--no-skills".to_string(),
        "--no-mcp".to_string(),
        "--no-prompt-templates".to_string(),
        "--no-themes".to_string(),
        "--no-approve".to_string(),
        "--offline".to_string(),
        "--system-prompt".to_string(),
        system_prompt.to_string(),
        "--".to_string(),
        prompt.to_string(),
    ]);
    let spec = SpawnSpec {
        program,
        args,
        cwd: cwd.to_path_buf(),
        task_temp_dir: None,
        env_overrides,
        abort_flag: None,
    };
    spawn_and_capture(
        &spec,
        timeout,
        events_path,
        stderr_path,
        None,
        None,
        extra_secrets,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_pi_task_controlled(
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
    on_stdout_line: Option<LineCallback>,
    stream_stderr_to_console: bool,
    task_temp_dir: Option<&Path>,
    extra_secrets: &[String],
    env_overrides: BTreeMap<String, String>,
    abort_flag: Option<Arc<AtomicBool>>,
) -> Result<RunResult, String> {
    let mut spec = build_pi_spec(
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
        task_temp_dir,
    );
    spec.env_overrides = env_overrides;
    spec.abort_flag = abort_flag;
    let on_err = stream_stderr_to_console.then(|| make_console_line_printer("  [stderr] ", true));
    spawn_and_capture(
        &spec,
        timeout,
        Some(events_path),
        Some(stderr_path),
        on_stdout_line,
        on_err,
        extra_secrets,
    )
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
    on_stdout_line: Option<LineCallback>,
    stream_stderr_to_console: bool,
    task_temp_dir: Option<&Path>,
    extra_secrets: &[String],
) -> Result<RunResult, String> {
    let spec = build_pi_spec(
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
        task_temp_dir,
    );
    let on_err = stream_stderr_to_console.then(|| make_console_line_printer("  [stderr] ", true));
    spawn_and_capture(
        &spec,
        timeout,
        Some(events_path),
        Some(stderr_path),
        on_stdout_line,
        on_err,
        extra_secrets,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn build_pi_spec_uses_continue_and_feedback_properly() {
        let inv = PiInvocation::Direct(PathBuf::from("pi"));
        let wt = Path::new(r"C:\wt");
        let sess = Path::new(r"C:\sess");
        let instr = Path::new(r"C:\job\t1\instructions.txt");
        let fb = Path::new(r"C:\logs\feedback.txt");

        let first = build_pi_spec(
            &inv,
            wt,
            sess,
            "local",
            "m1",
            None,
            &[],
            &[],
            &[],
            &[],
            instr,
            None,
            false,
            None,
        );
        assert!(!first.args.iter().any(|a| a == "--continue"));
        assert!(first
            .args
            .iter()
            .any(|a| a == r"@C:\job\t1\instructions.txt"));

        let cont = build_pi_spec(
            &inv,
            wt,
            sess,
            "local",
            "m1",
            None,
            &[],
            &[],
            &[],
            &[],
            instr,
            Some(fb),
            true,
            None,
        );
        assert!(cont.args.iter().any(|a| a == "--continue"));
        assert!(!cont
            .args
            .iter()
            .any(|a| a == r"@C:\job\t1\instructions.txt"));
        assert!(cont.args.iter().any(|a| a == r"@C:\logs\feedback.txt"));

        let fresh_retry = build_pi_spec(
            &inv,
            wt,
            sess,
            "local",
            "m1",
            None,
            &[],
            &[],
            &[],
            &[],
            instr,
            Some(fb),
            false,
            None,
        );
        assert!(!fresh_retry.args.iter().any(|a| a == "--continue"));
        assert!(fresh_retry
            .args
            .iter()
            .any(|a| a == r"@C:\job\t1\instructions.txt"));
        assert!(fresh_retry
            .args
            .iter()
            .any(|a| a == r"@C:\logs\feedback.txt"));
    }

    #[test]
    fn has_session_files_detects_non_empty_jsonl() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-sess-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        assert!(!has_session_files(&dir));

        fs::write(dir.join("empty.jsonl"), "").unwrap();
        assert!(!has_session_files(&dir));

        fs::write(dir.join("s1.jsonl"), "{\"type\":\"session\"}\n").unwrap();
        assert!(has_session_files(&dir));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_pipe_flushes_file_emits_lines_and_redacts_secrets() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("autobots-stream-{nanos}"));
        let log_path = dir.join("out.log");
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_cb = Arc::clone(&seen);
        let cb: LineCallback = Arc::new(move |line: &str| {
            seen_cb.lock().unwrap().push(line.to_string());
        });

        let data = b"alpha\r\nkey=sk-1234567890abcdefghij\ngamma".to_vec();
        let bytes = stream_pipe(
            Some(io::Cursor::new(data)),
            Some(log_path.clone()),
            Some(cb),
            Vec::new(),
        );
        let out_str = String::from_utf8_lossy(&bytes);
        assert!(out_str.contains("[REDACTED]"));
        assert!(!out_str.contains("sk-1234567890abcdefghij"));
        let disk = fs::read_to_string(&log_path).unwrap();
        assert!(disk.contains("[REDACTED]"));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "alpha".to_string(),
                "key=[REDACTED]".to_string(),
                "gamma".to_string()
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn quote_windows_arg_handles_spaces_and_quotes() {
        assert_eq!(quote_windows_arg("simple"), "simple");
        assert_eq!(
            quote_windows_arg(r"C:\my dir\a.exe"),
            r#""C:\my dir\a.exe""#
        );
        assert_eq!(quote_windows_arg(r#"a "b" c"#), r#""a \"b\" c""#);
    }

    #[test]
    fn sanitized_env_strips_secrets_and_isolates_temp() {
        let prev = std::env::var_os("AUTOBOTS_TEST_API_KEY");
        std::env::set_var("AUTOBOTS_TEST_API_KEY", "secret-val-123");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("autobots-env-{nanos}"));
        let map = build_sanitized_env(Some(&tmp));
        if let Some(p) = prev {
            std::env::set_var("AUTOBOTS_TEST_API_KEY", p);
        } else {
            std::env::remove_var("AUTOBOTS_TEST_API_KEY");
        }
        assert!(!map.contains_key("AUTOBOTS_TEST_API_KEY"));
        assert_eq!(
            map.get("TEMP").map(String::as_str),
            Some(tmp.to_string_lossy().as_ref())
        );
        assert_eq!(map.get("TEMP"), map.get("TMP"));
        assert!(tmp.is_dir());
        let _ = fs::remove_dir_all(&tmp);
    }
}
