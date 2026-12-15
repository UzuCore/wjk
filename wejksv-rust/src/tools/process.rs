//! Child-process supervision, output capture, and environment filtering.
#[cfg(windows)]
mod terminal;
use super::MAX_TOOL_OUTPUT;
use crate::state::now;
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::fmt::Write as _;
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
};
use uuid::Uuid;

const PROCESS_TAIL_LIMIT: usize = 200_000;
const MAX_BACKGROUND_JOBS: usize = 32;
const MAX_FINISHED_JOBS: usize = 128;
const FINISHED_TTL_SECONDS: u64 = 24 * 3600;
const MAX_WAIT_SECONDS: u64 = 20;
const MAX_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;
const OUTPUT_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

pub fn process_isolation_mode() -> &'static str {
    if cfg!(windows) {
        "job_object_before_resume"
    } else {
        "process_tree"
    }
}

#[cfg(test)]
pub(super) fn bounded(value: &str, max: usize) -> (String, bool, usize) {
    bounded_edges(value, value, value.chars().count(), max)
}
fn bounded_edges(head: &str, tail: &str, total: usize, max: usize) -> (String, bool, usize) {
    if total <= max {
        return (head.chars().take(total).collect(), false, 0);
    }
    let mut omitted = total;
    let mut marker = String::new();
    let (mut head_chars, mut tail_chars) = (0, 0);
    for _ in 0..4 {
        marker = format!("\n...[webjk: output truncated; omitted {omitted} chars]...\n");
        if marker.chars().count() >= max {
            return (marker.chars().take(max).collect(), true, total);
        }
        let budget = max - marker.chars().count();
        head_chars = budget * 2 / 3;
        tail_chars = budget - head_chars;
        let updated = total - head_chars - tail_chars;
        if updated == omitted {
            break;
        }
        omitted = updated;
    }
    let beginning: String = head.chars().take(head_chars).collect();
    let ending: String = tail
        .chars()
        .rev()
        .take(tail_chars)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (format!("{beginning}{marker}{ending}"), true, omitted)
}
pub(super) struct LimitedOutput {
    pub(super) code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) truncated: bool,
    pub(super) timed_out: bool,
}

pub(super) async fn command_limited(
    program: &str,
    args: &[&str],
    max: usize,
    timeout: u64,
) -> Result<LimitedOutput> {
    let mut command = Command::new(program);
    if program == "git" {
        // These internal Git reads must not inherit another worktree/index
        // selection or run a configured fsmonitor executable.
        command.args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ]);
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                command.env_remove(key);
            }
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0");
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags_no_window();
    sanitize_env(&mut command);
    let (mut child, job) = spawn_managed(&mut command)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    let mut stdout = child
        .stdout
        .take()
        .context("command stdout pipe was not created")?;
    let stderr = Arc::new(Mutex::new(Capture::new(0, 20_000)));
    let stderr_task = spawn_capture(child.stderr.take(), stderr.clone(), "");
    let mut text = String::new();
    let mut chars = 0usize;
    let mut truncated = false;
    let read = async {
        let mut buffer = [0u8; 8192];
        let mut decoder = Utf8StreamDecoder::default();
        loop {
            let count = stdout.read(&mut buffer).await?;
            if count == 0 {
                for ch in decoder.finish().chars() {
                    if chars >= max {
                        truncated = true;
                        return Ok::<(), std::io::Error>(());
                    }
                    text.push(ch);
                    chars += 1;
                }
                break;
            }
            for ch in decoder.push(&buffer[..count]).chars() {
                if chars >= max {
                    truncated = true;
                    return Ok::<(), std::io::Error>(());
                }
                text.push(ch);
                chars += 1;
            }
        }
        Ok::<(), std::io::Error>(())
    };
    let mut timed_out = match tokio::time::timeout_at(deadline, read).await {
        Ok(value) => {
            value?;
            false
        }
        Err(_) => true,
    };
    let status = finish_limited_child(
        &mut child,
        job.as_ref(),
        deadline,
        truncated,
        &mut timed_out,
    )
    .await?;
    drain_capture(stderr_task, Duration::from_secs(2)).await;
    let stderr = stderr.lock().tail(20_000);
    Ok(LimitedOutput {
        code: status.code().unwrap_or(-1),
        stdout: text,
        stderr,
        truncated,
        timed_out,
    })
}

pub(super) async fn git_piece(
    repo: &str,
    args: &[&str],
    remaining: &mut usize,
    any: &mut bool,
) -> Result<String> {
    if *remaining == 0 {
        *any = true;
        return Ok(String::new());
    }
    let mut full = vec!["-C", repo];
    full.extend_from_slice(args);
    let result = command_limited("git", &full, *remaining, 30).await?;
    if result.timed_out {
        bail!("git {} timed out", args.join(" "));
    }
    if result.code != 0 && !result.truncated {
        bail!(
            "{}",
            if result.stderr.trim().is_empty() {
                format!("git {} failed", args.join(" "))
            } else {
                result.stderr.trim().to_string()
            }
        );
    }
    let used = result.stdout.chars().count();
    *remaining = (*remaining).saturating_sub(used);
    *any |= result.truncated;
    Ok(result.stdout)
}

pub(super) trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}
impl NoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            self.creation_flags(0x08000000);
        }
        self
    }
}

#[derive(Default)]
pub(super) struct Utf8StreamDecoder {
    pending: Vec<u8>,
}
impl Utf8StreamDecoder {
    pub(super) fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut output = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    output.push_str(text);
                    self.pending.clear();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if valid > 0 {
                        output.push_str(unsafe {
                            std::str::from_utf8_unchecked(&self.pending[..valid])
                        });
                        self.pending.drain(..valid);
                    }
                    match error.error_len() {
                        Some(length) => {
                            output.push('\u{fffd}');
                            self.pending.drain(..length);
                        }
                        None => break,
                    }
                }
            }
        }
        output
    }

    pub(super) fn finish(&mut self) -> String {
        let output = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        output
    }
}

pub(super) struct Capture {
    head: String,
    head_chars: usize,
    tail: VecDeque<char>,
    total: usize,
    head_limit: usize,
    tail_limit: usize,
    spill_path: Option<PathBuf>,
    spill_threshold: usize,
    spill_file: Option<fs::File>,
    complete: String,
    spill_failed: bool,
    spill_bytes: usize,
    spill_capped: bool,
    spill_closed: bool,
    changed: Option<Arc<tokio::sync::Notify>>,
}
impl Capture {
    pub(super) fn new(head_limit: usize, tail_limit: usize) -> Self {
        Self {
            head: String::new(),
            head_chars: 0,
            tail: VecDeque::new(),
            total: 0,
            head_limit,
            tail_limit,
            spill_path: None,
            spill_threshold: usize::MAX,
            spill_file: None,
            complete: String::new(),
            spill_failed: false,
            spill_bytes: 0,
            spill_capped: false,
            spill_closed: false,
            changed: None,
        }
    }
    fn with_spill(mut self, path: PathBuf, threshold: usize) -> Self {
        self.spill_path = Some(path);
        self.spill_threshold = threshold.max(1);
        self
    }
    fn with_notification(mut self, changed: Arc<tokio::sync::Notify>) -> Self {
        self.changed = Some(changed);
        self
    }
    pub(super) fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let text_chars = if text.is_ascii() {
            text.len()
        } else {
            text.chars().count()
        };
        if let Some(path) = self.spill_path.as_ref()
            && !self.spill_failed
        {
            if let Some(file) = self.spill_file.as_mut() {
                if !self.spill_capped {
                    let mut size = text
                        .len()
                        .min(MAX_ARTIFACT_BYTES.saturating_sub(self.spill_bytes));
                    while !text.is_char_boundary(size) {
                        size -= 1;
                    }
                    if file.write_all(&text.as_bytes()[..size]).is_err() {
                        self.spill_failed = true;
                    } else {
                        self.spill_bytes += size;
                        self.spill_capped = size != text.len();
                    }
                }
            } else {
                self.complete.push_str(text);
                if self.total.saturating_add(text_chars) > self.spill_threshold {
                    let opened = path
                        .parent()
                        .map(fs::create_dir_all)
                        .transpose()
                        .and_then(|_| {
                            fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(path)
                        });
                    match opened {
                        Ok(mut file) => {
                            if file.write_all(self.complete.as_bytes()).is_ok() {
                                self.spill_bytes = self.complete.len();
                                self.complete = String::new();
                                self.spill_file = Some(file);
                            } else {
                                self.spill_failed = true;
                            }
                        }
                        Err(_) => self.spill_failed = true,
                    }
                }
            }
        }
        // Only walk the retained tail, not every character of discarded
        // output. ASCII chunks use the byte length; Unicode remains scalar-safe.
        self.total = self.total.saturating_add(text_chars);
        let head_count = self
            .head_limit
            .saturating_sub(self.head_chars)
            .min(text_chars);
        if head_count > 0 {
            self.head.extend(text.chars().take(head_count));
            self.head_chars += head_count;
        }
        if self.tail_limit > 0 {
            if text_chars >= self.tail_limit {
                self.tail.clear();
                self.tail
                    .extend(text.chars().skip(text_chars - self.tail_limit));
            } else {
                let discard = self
                    .tail
                    .len()
                    .saturating_add(text_chars)
                    .saturating_sub(self.tail_limit);
                self.tail.drain(..discard);
                self.tail.extend(text.chars());
            }
        }
        if let Some(changed) = &self.changed {
            changed.notify_waiters();
        }
    }
    fn render(&self, max: usize) -> (String, bool, usize) {
        let tail = self.tail.iter().collect::<String>();
        bounded_edges(&self.head, &tail, self.total, max)
    }
    pub(super) fn tail(&self, max: usize) -> String {
        self.tail
            .iter()
            .rev()
            .take(max)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
    pub(super) fn since(&self, cursor: Option<usize>, max: usize) -> (String, usize, usize, bool) {
        let tail_start = self.total.saturating_sub(self.tail.len());
        let requested = cursor.unwrap_or(0);
        let dropped = tail_start.saturating_sub(requested);
        let start = requested.max(tail_start).min(self.total);
        let available = self.total.saturating_sub(start);
        let take = available.min(max);
        let output = self
            .tail
            .iter()
            .skip(start.saturating_sub(tail_start))
            .take(take)
            .collect::<String>();
        let next = start + take;
        (
            compress_repeated_lines(&output),
            next,
            dropped,
            next < self.total,
        )
    }
    fn artifact_path(&mut self, force: bool) -> Option<String> {
        if self.spill_failed {
            return None;
        }
        if self.spill_closed {
            return (self.spill_bytes != 0)
                .then(|| self.spill_path.as_ref().map(|p| p.display().to_string()))
                .flatten();
        }
        if force && self.spill_file.is_none() && !self.complete.is_empty() {
            let path = self.spill_path.as_ref()?;
            if path.parent().map(fs::create_dir_all).transpose().is_err() {
                self.spill_failed = true;
                return None;
            }
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .and_then(|mut file| file.write_all(self.complete.as_bytes()).map(|_| file))
            {
                Ok(file) => {
                    self.spill_bytes = self.complete.len();
                    self.complete = String::new();
                    self.spill_file = Some(file);
                }
                Err(_) => {
                    self.spill_failed = true;
                    return None;
                }
            }
        }
        if let Some(file) = self.spill_file.as_mut() {
            if file.flush().is_err() {
                self.spill_failed = true;
                return None;
            }
            return self
                .spill_path
                .as_ref()
                .map(|path| path.display().to_string());
        }
        None
    }
    fn finish_spill(&mut self) {
        if let Some(mut file) = self.spill_file.take() {
            if file.flush().is_err() {
                self.spill_failed = true;
            }
        }
        self.spill_closed = true;
        // The retained tail already contains all small job output.
        // No more capture writes are possible once both readers drain.
        self.complete = String::new();
    }
}

pub(super) fn compress_repeated_lines(value: &str) -> String {
    fn append_run(output: &mut String, line: &str, count: usize) {
        if count <= 1 {
            output.push_str(line);
            return;
        }
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        output.push_str(body);
        let _ = write!(output, " [webjk: ×{count}]");
        output.push_str(ending);
    }
    let mut output = String::with_capacity(value.len());
    let mut previous: Option<&str> = None;
    let mut count = 0usize;
    for line in value.split_inclusive('\n') {
        if previous == Some(line) {
            count += 1;
        } else {
            if let Some(previous) = previous {
                append_run(&mut output, previous, count);
            }
            previous = Some(line);
            count = 1;
        }
    }
    if let Some(previous) = previous {
        append_run(&mut output, previous, count);
    }
    output
}

#[cfg(windows)]
pub(super) struct ProcessJobObject {
    handle: OwnedHandle,
}

#[cfg(windows)]
impl ProcessJobObject {
    fn attach(child: &Child) -> Result<Self> {
        let process = child
            .raw_handle()
            .context("child process handle unavailable")?;
        Self::attach_handle(process as _)
    }
    fn attach_handle(process: windows_sys::Win32::Foundation::HANDLE) -> Result<Self> {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw_job.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw_job as _) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle() as _,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // The child handle is owned by Tokio, so the PID cannot be substituted.
        let assigned = unsafe { AssignProcessToJobObject(handle.as_raw_handle() as _, process) };
        if assigned == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self { handle })
    }

    fn terminate(&self) -> bool {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe { TerminateJobObject(self.handle.as_raw_handle() as _, 1) != 0 }
    }
}

#[cfg(not(windows))]
pub(super) struct ProcessJobObject;

#[cfg(not(windows))]
impl ProcessJobObject {
    fn terminate(&self) -> bool {
        false
    }
}

// Stable Rust does not expose PROC_THREAD_ATTRIBUTE_JOB_LIST or the primary
// thread handle. Launch suspended, attach the owned process handle, then
// resume its single primary thread. No command runs if setup fails.
pub(super) fn spawn_managed(command: &mut Command) -> Result<(Child, Option<ProcessJobObject>)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let result = (|| {
            let job =
                ProcessJobObject::attach(&child).context("could not isolate suspended child")?;
            resume_primary_thread(child.id().context("child process id unavailable")?)?;
            Ok(job)
        })();
        match result {
            Ok(job) => Ok((child, Some(job))),
            Err(error) => {
                // kill_on_drop remains enabled even if the immediate kill fails.
                let _ = child.start_kill();
                Err(error)
            }
        }
    }
    #[cfg(not(windows))]
    {
        Ok((command.kill_on_drop(true).spawn()?, None))
    }
}

#[cfg(windows)]
fn resume_primary_thread(pid: u32) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            Threading::{
                GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
                THREAD_SUSPEND_RESUME,
            },
        },
    };
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error().into());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw as _) };
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut ok = unsafe { Thread32First(snapshot.as_raw_handle() as _, &mut entry) };
    let mut thread_id = None;
    while ok != 0 {
        if entry.dwSize < std::mem::size_of::<THREADENTRY32>() as u32 {
            bail!("incomplete thread snapshot");
        }
        if entry.th32OwnerProcessID == pid && thread_id.replace(entry.th32ThreadID).is_some() {
            bail!("suspended child has more than one thread");
        }
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        ok = unsafe { Thread32Next(snapshot.as_raw_handle() as _, &mut entry) };
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error.into());
    }
    let id = thread_id.context("suspended child primary thread missing")?;
    let raw = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            id,
        )
    };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let thread = unsafe { OwnedHandle::from_raw_handle(raw as _) };
    if unsafe { GetProcessIdOfThread(thread.as_raw_handle() as _) } != pid {
        bail!("suspended child primary thread changed");
    }
    if unsafe { ResumeThread(thread.as_raw_handle() as _) } != 1 {
        bail!("could not resume suspended child exactly once");
    }
    Ok(())
}

enum ManagedChild {
    Pipe(Child),
    #[cfg(windows)]
    Terminal(terminal::Child),
}
impl ManagedChild {
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            Self::Pipe(child) => child.try_wait(),
            #[cfg(windows)]
            Self::Terminal(child) => child.try_wait(),
        }
    }
    fn close_terminal(&mut self) {
        #[cfg(windows)]
        if let Self::Terminal(child) = self {
            child.close_console();
        }
    }
    async fn stop(&mut self, job: Option<&ProcessJobObject>) -> Result<std::process::ExitStatus> {
        match self {
            Self::Pipe(child) => stop_child(child, job).await,
            #[cfg(windows)]
            Self::Terminal(child) => {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
                if !job.is_some_and(ProcessJobObject::terminate) {
                    child.terminate()?;
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some(status) = child.try_wait()? {
                        return Ok(status);
                    }
                    if Instant::now() >= deadline {
                        bail!("terminal did not exit after termination");
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    }
}
enum ManagedInput {
    Pipe(ChildStdin),
    #[cfg(windows)]
    Terminal(tokio::net::windows::named_pipe::NamedPipeServer),
}
impl ManagedInput {
    async fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Pipe(pipe) => pipe.write(bytes).await,
            #[cfg(windows)]
            Self::Terminal(pipe) => pipe.write(bytes).await,
        }
    }
    async fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Pipe(pipe) => pipe.flush().await,
            #[cfg(windows)]
            Self::Terminal(pipe) => pipe.flush().await,
        }
    }
}

struct ProcessJob {
    id: String,
    owner: String,
    pid: u32,
    command: String,
    cwd: String,
    started_at: u64,
    deadline: Option<Instant>,
    timed_out: AtomicBool,
    direct: bool,
    child: tokio::sync::Mutex<ManagedChild>,
    stdin: tokio::sync::Mutex<Option<ManagedInput>>,
    terminal_size: Mutex<Option<(u16, u16)>>,
    stdin_open: AtomicBool,
    capture_tasks:
        tokio::sync::Mutex<Option<(tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>)>>,
    output: Arc<Mutex<Capture>>,
    ended_at: Mutex<Option<u64>>,
    stopped: Mutex<bool>,
    changed: Arc<tokio::sync::Notify>,
    job_object: Option<ProcessJobObject>,
}
impl Drop for ProcessJob {
    fn drop(&mut self) {
        if let Some((stdout, stderr)) = self.capture_tasks.get_mut().take() {
            stdout.abort();
            stderr.abort();
        }
    }
}

pub struct Processes {
    jobs: Mutex<HashMap<String, Arc<ProcessJob>>>,
    foreground: Mutex<HashSet<String>>,
    last_output_cleanup: Mutex<Instant>,
    output_dir: PathBuf,
}
struct ForegroundOutput<'a> {
    runs: &'a Mutex<HashSet<String>>,
    id: String,
}
impl Drop for ForegroundOutput<'_> {
    fn drop(&mut self) {
        self.runs.lock().remove(&self.id);
    }
}
impl Processes {
    pub fn new(output_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&output_dir);
        let result = Self {
            jobs: Mutex::new(HashMap::new()),
            foreground: Mutex::new(HashSet::new()),
            last_output_cleanup: Mutex::new(Instant::now()),
            output_dir,
        };
        result.cleanup_output_files();
        result
    }
    fn artifact(&self, id: &str, stream: &str) -> PathBuf {
        self.output_dir.join(format!("{id}-{stream}.log"))
    }
    fn cleanup_output_files(&self) {
        let Ok(entries) = fs::read_dir(&self.output_dir) else {
            return;
        };
        let mut files = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let name = name.to_str()?;
                let (id, stream) = name.split_once('-')?;
                if id.len() != 32
                    || !id.bytes().all(|b| b.is_ascii_hexdigit())
                    || !matches!(stream, "stdout.log" | "stderr.log" | "combined.log")
                {
                    return None;
                }
                let metadata = fs::symlink_metadata(entry.path()).ok()?;
                metadata.is_file().then(|| {
                    (
                        id.to_owned(),
                        entry.path(),
                        metadata.modified().unwrap_or(std::time::UNIX_EPOCH),
                    )
                })
            })
            .collect::<Vec<_>>();
        // Snapshot protection after enumerating existing filenames: an
        // artifact is registered before any writer creates it. The UUID
        // names are never reused. Don't hold these locks over disk I/O.
        let mut protected = self.foreground.lock().clone();
        protected.extend(self.jobs.lock().keys().cloned());
        files.sort_by_key(|(_, _, modified)| std::cmp::Reverse(*modified));
        let cutoff = std::time::SystemTime::now()
            .checked_sub(Duration::from_secs(7 * 86_400))
            .unwrap_or(std::time::UNIX_EPOCH);
        for (index, (_, path, modified)) in files
            .into_iter()
            .filter(|(id, _, _)| !protected.contains(id))
            .enumerate()
        {
            if index >= 128 || modified < cutoff {
                let _ = fs::remove_file(path);
            }
        }
    }
    fn maintain_output_files(&self) {
        let mut last = self.last_output_cleanup.lock();
        if last.elapsed() < OUTPUT_CLEANUP_INTERVAL {
            return;
        }
        *last = Instant::now();
        drop(last);
        self.cleanup_output_files();
    }
    pub async fn run(&self, command: &str, cwd: &Path, timeout: u64, max: usize) -> Result<Value> {
        self.run_launch(Launch::PowerShell(command), cwd, timeout, max)
            .await
    }
    pub(crate) async fn run_launch(
        &self,
        launch: Launch<'_>,
        cwd: &Path,
        timeout: u64,
        max: usize,
    ) -> Result<Value> {
        if !cwd.is_dir() {
            bail!("{} is not a directory", cwd.display())
        }
        let output_limit = max.clamp(1000, MAX_TOOL_OUTPUT);
        let started = Instant::now();
        let (mut cmd, command, direct) = launch.build(cwd)?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, job_object) = spawn_managed(&mut cmd)?;
        let process_isolation = if job_object.is_some() {
            "job_object"
        } else {
            "process_tree_fallback"
        };
        let run_id = Uuid::new_v4().simple().to_string();
        self.foreground.lock().insert(run_id.clone());
        let _output_guard = ForegroundOutput {
            runs: &self.foreground,
            id: run_id.clone(),
        };
        let stdout = Arc::new(Mutex::new(
            Capture::new(output_limit, output_limit)
                .with_spill(self.artifact(&run_id, "stdout"), output_limit),
        ));
        let stderr = Arc::new(Mutex::new(
            Capture::new(output_limit, output_limit)
                .with_spill(self.artifact(&run_id, "stderr"), output_limit),
        ));
        let stdout_task = spawn_capture(child.stdout.take(), stdout.clone(), "");
        let stderr_task = spawn_capture(child.stderr.take(), stderr.clone(), "");
        let wait =
            tokio::time::timeout(Duration::from_secs(timeout.clamp(1, 3600)), child.wait()).await;
        let (timed_out, return_code) = match wait {
            Ok(status) => (false, status?.code()),
            Err(_) => {
                stop_child(&mut child, job_object.as_ref()).await?;
                (true, None)
            }
        };
        if let Some(job) = &job_object {
            job.terminate();
        }
        tokio::join!(
            drain_capture(stdout_task, Duration::from_secs(5)),
            drain_capture(stderr_task, Duration::from_secs(5))
        );
        let mut out = stdout.lock();
        let mut err = stderr.lock();
        let stdout_chars = out.total;
        let stderr_chars = err.total;
        let mut stdout_budget = stdout_chars.min(if stderr_chars > 0 {
            output_limit / 2
        } else {
            output_limit
        });
        let mut stderr_budget = stderr_chars.min(output_limit - stdout_budget);
        let mut remaining = output_limit - stdout_budget - stderr_budget;
        let extra = remaining.min(stdout_chars - stdout_budget);
        stdout_budget += extra;
        remaining -= extra;
        stderr_budget += remaining.min(stderr_chars - stderr_budget);
        let (raw_stdout, stdout_truncated, stdout_omitted) = out.render(stdout_budget);
        let (raw_stderr, stderr_truncated, stderr_omitted) = err.render(stderr_budget);
        let raw_returned_chars = raw_stdout.chars().count() + raw_stderr.chars().count();
        let returned_stdout = compress_repeated_lines(&raw_stdout);
        let returned_stderr = compress_repeated_lines(&raw_stderr);
        let output_compressed =
            returned_stdout.chars().count() + returned_stderr.chars().count() < raw_returned_chars;
        let stdout_artifact_path = out.artifact_path(stdout_truncated);
        let stderr_artifact_path = err.artifact_path(stderr_truncated);
        let mut result = json!({"cwd":cwd.display().to_string(),"command":command,"return_code":return_code,"timed_out":timed_out,"duration_ms":started.elapsed().as_millis(),"process_isolation":process_isolation,"stdout":returned_stdout,"stderr":returned_stderr,"stdout_chars":stdout_chars,"stderr_chars":stderr_chars,"returned_output_chars":returned_stdout.chars().count()+returned_stderr.chars().count(),"stdout_truncated":stdout_truncated,"stderr_truncated":stderr_truncated,"stdout_omitted_chars":stdout_omitted,"stderr_omitted_chars":stderr_omitted,"output_truncated":stdout_truncated||stderr_truncated,"output_compressed":output_compressed,"stdout_artifact_path":stdout_artifact_path,"stderr_artifact_path":stderr_artifact_path});
        if out.spill_capped {
            result["stdout_artifact_truncated"] = json!(true);
        }
        if err.spill_capped {
            result["stderr_artifact_truncated"] = json!(true);
        }
        if direct {
            result["execution_mode"] = json!("direct");
        }
        Ok(result)
    }
    #[cfg(test)]
    pub fn start(&self, owner: &str, command: &str, cwd: &Path) -> Result<Value> {
        self.start_with_input(owner, command, cwd, false)
    }
    #[cfg(test)]
    pub fn start_with_input(
        &self,
        owner: &str,
        command: &str,
        cwd: &Path,
        enable_stdin: bool,
    ) -> Result<Value> {
        self.start_launch(owner, Launch::PowerShell(command), cwd, enable_stdin, None)
    }
    pub(crate) fn start_launch(
        &self,
        owner: &str,
        launch: Launch<'_>,
        cwd: &Path,
        enable_stdin: bool,
        max_runtime_seconds: Option<u64>,
    ) -> Result<Value> {
        if !cwd.is_dir() {
            bail!("{} is not a directory", cwd.display())
        }
        self.cleanup_stale();
        // Serialize reservation and registration. Running jobs are never
        // evicted to make room for a new one.
        let mut jobs = self.jobs.lock();
        if jobs
            .values()
            .filter(|job| job.ended_at.lock().is_none())
            .count()
            >= MAX_BACKGROUND_JOBS
        {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "background process capacity reached; wait for or stop an existing process",
            ));
        }
        let (mut cmd, command, direct) = launch.build(cwd)?;
        cmd.stdin(if enable_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let (mut child, job_object) = spawn_managed(&mut cmd)?;
        let stdin = child.stdin.take();
        let pid = child.id().unwrap_or(0);
        let id = Uuid::new_v4().simple().to_string();
        let changed = Arc::new(tokio::sync::Notify::new());
        let output = Arc::new(Mutex::new(
            Capture::new(0, PROCESS_TAIL_LIMIT)
                .with_spill(self.artifact(&id, "combined"), PROCESS_TAIL_LIMIT)
                .with_notification(changed.clone()),
        ));
        let stdout_task = spawn_capture(child.stdout.take(), output.clone(), "");
        let stderr_task = spawn_capture(child.stderr.take(), output.clone(), "[stderr] ");
        let job = Arc::new(ProcessJob {
            id: id.clone(),
            owner: owner.to_owned(),
            pid,
            command,
            cwd: cwd.display().to_string(),
            started_at: now(),
            deadline: max_runtime_seconds
                .map(|seconds| Instant::now() + Duration::from_secs(seconds)),
            timed_out: AtomicBool::new(false),
            direct,
            child: tokio::sync::Mutex::new(ManagedChild::Pipe(child)),
            stdin_open: AtomicBool::new(stdin.is_some()),
            stdin: tokio::sync::Mutex::new(stdin.map(ManagedInput::Pipe)),
            terminal_size: Mutex::new(None),
            capture_tasks: tokio::sync::Mutex::new(Some((stdout_task, stderr_task))),
            output,
            ended_at: Mutex::new(None),
            stopped: Mutex::new(false),
            changed,
            job_object,
        });
        jobs.insert(id.clone(), job.clone());
        Ok(job_row(&job, None))
    }
    pub(crate) async fn start_terminal(
        &self,
        owner: &str,
        launch: Launch<'_>,
        cwd: &Path,
        max_runtime_seconds: Option<u64>,
        columns: u16,
        rows: u16,
    ) -> Result<Value> {
        validate_terminal_size(columns, rows)?;
        #[cfg(not(windows))]
        {
            let _ = (owner, launch, cwd, max_runtime_seconds);
            bail!("ConPTY requires Windows")
        }
        #[cfg(windows)]
        {
            if !terminal::available() {
                bail!("ConPTY requires Windows 10 version 1809 or later");
            }
            if !cwd.is_dir() {
                bail!("{} is not a directory", cwd.display());
            }
            let (_, command, direct) = launch.build(cwd)?;
            let Launch::Direct { program, arguments } = launch else {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "terminal mode requires direct program and arguments",
                ));
            };
            let executable = if program.contains(['/', '\\', ':']) {
                cwd.join(program)
            } else {
                super::find_in_path(program).context("terminal executable not found on PATH")?
            }
            .canonicalize()?;
            let (input, output_pipe, child_input, child_output) =
                terminal::Pipes::connect().await?.split();
            self.cleanup_stale();
            let mut jobs = self.jobs.lock();
            if jobs
                .values()
                .filter(|job| job.ended_at.lock().is_none())
                .count()
                >= MAX_BACKGROUND_JOBS
            {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "background process capacity reached; wait for or stop an existing process",
                ));
            }
            let id = Uuid::new_v4().simple().to_string();
            let changed = Arc::new(tokio::sync::Notify::new());
            let output = Arc::new(Mutex::new(
                Capture::new(0, PROCESS_TAIL_LIMIT)
                    .with_spill(self.artifact(&id, "combined"), PROCESS_TAIL_LIMIT)
                    .with_notification(changed.clone()),
            ));
            let stdout_task = spawn_capture(Some(output_pipe), output.clone(), "");
            let stderr_task = tokio::spawn(async {});
            let (child, job_object) = terminal::Child::spawn(
                &executable,
                arguments,
                cwd,
                columns,
                rows,
                child_input,
                child_output,
            )?;
            let pid = child.pid;
            let job = Arc::new(ProcessJob {
                id: id.clone(),
                owner: owner.to_owned(),
                pid,
                command,
                cwd: cwd.display().to_string(),
                started_at: now(),
                deadline: max_runtime_seconds
                    .map(|seconds| Instant::now() + Duration::from_secs(seconds)),
                timed_out: AtomicBool::new(false),
                direct,
                child: tokio::sync::Mutex::new(ManagedChild::Terminal(child)),
                stdin: tokio::sync::Mutex::new(Some(ManagedInput::Terminal(input))),
                stdin_open: AtomicBool::new(true),
                terminal_size: Mutex::new(Some((columns, rows))),
                capture_tasks: tokio::sync::Mutex::new(Some((stdout_task, stderr_task))),
                output,
                ended_at: Mutex::new(None),
                stopped: Mutex::new(false),
                changed,
                job_object: Some(job_object),
            });
            jobs.insert(id, job.clone());
            Ok(job_row(&job, None))
        }
    }
    pub async fn resize_terminal(
        &self,
        owner: &str,
        id: &str,
        columns: u16,
        rows: u16,
    ) -> Result<Value> {
        validate_terminal_size(columns, rows)?;
        let job = self.lookup(Some(owner), id)?;
        {
            let mut child = job.child.lock().await;
            if poll_exit(&job, &mut child)?.is_some() {
                bail!("process has already exited");
            }
            #[cfg(windows)]
            if let ManagedChild::Terminal(terminal) = &*child {
                terminal.resize(columns, rows)?;
                *job.terminal_size.lock() = Some((columns, rows));
            } else {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "process is not a ConPTY terminal",
                ));
            }
            #[cfg(not(windows))]
            bail!("ConPTY requires Windows");
        }
        self.status(Some(owner), id, 2000, None, 0).await
    }
    fn lookup(&self, owner: Option<&str>, id: &str) -> Result<Arc<ProcessJob>> {
        self.jobs.lock().get(id).filter(|job| owner.is_none_or(|owner| job.owner == owner)).cloned()
            .ok_or_else(|| crate::tool_error::user(crate::tool_error::ToolErrorKind::NotFound,
                "unknown process_id; list your active/recent processes; IDs do not survive server restart"))
    }
    /// A separate lock keeps status and termination responsive even if the
    /// child stops reading its pipe. Cancellation closes the pipe rather than
    /// allowing a caller to unknowingly retry a partially written message.
    pub async fn send_input(
        &self,
        owner: &str,
        id: &str,
        input: &str,
        close: bool,
    ) -> Result<Value> {
        if input.len() > 64 * 1024 {
            bail!("process input exceeds 65536 UTF-8 bytes");
        }
        let job = self.lookup(Some(owner), id)?;
        {
            let mut child = job.child.lock().await;
            if poll_exit(&job, &mut child)?.is_some() {
                bail!("process has already exited");
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut slot = tokio::time::timeout_at(deadline, job.stdin.lock())
            .await
            .context("process input is busy")?;
        let Some(mut pipe) = slot.take() else {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "stdin is not enabled or has been closed",
            ));
        };
        job.stdin_open.store(false, Ordering::Release);
        let bytes = input.as_bytes();
        let mut sent = 0usize;
        let mut error = None;
        while sent < bytes.len() {
            match tokio::time::timeout_at(deadline, pipe.write(&bytes[sent..])).await {
                Ok(Ok(n)) if n > 0 => sent += n,
                Ok(Ok(_)) => {
                    error = Some("stdin pipe closed".to_owned());
                    break;
                }
                Ok(Err(e)) => {
                    error = Some(format!("stdin write failed: {e}"));
                    break;
                }
                Err(_) => {
                    error = Some("stdin write timed out; pipe closed".into());
                    break;
                }
            }
        }
        if error.is_none() {
            match tokio::time::timeout_at(deadline, pipe.flush()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error = Some(format!("stdin flush failed: {e}")),
                Err(_) => {
                    error = Some("stdin flush timed out; delivery is uncertain; pipe closed".into())
                }
            }
        }
        if error.is_none() && !close && job.ended_at.lock().is_none() {
            *slot = Some(pipe);
            job.stdin_open.store(true, Ordering::Release);
        } else {
            drop(pipe);
        }
        drop(slot);
        job.changed.notify_waiters();
        let mut result = self.status(Some(owner), id, 2000, None, 0).await?;
        result["stdin_bytes_written"] = json!(sent);
        result["stdin_write_complete"] = json!(error.is_none() && sent == bytes.len());
        if let Some(error) = error {
            result["stdin_error"] = json!(error);
        }
        Ok(result)
    }

    pub async fn status_batch(
        &self,
        owner: &str,
        requests: &[(String, Option<usize>)],
        tail: usize,
    ) -> Result<Value> {
        if requests.is_empty() || requests.len() > 32 {
            bail!("process status batch must contain 1 to 32 requests");
        }
        let budget = tail.clamp(1000, MAX_TOOL_OUTPUT);
        let mut remaining = budget;
        let mut results = Vec::with_capacity(requests.len());
        for (id, cursor) in requests {
            let cap = (remaining / (requests.len() - results.len()))
                .max(1000)
                .min(remaining.max(1000));
            let row = match self.status(Some(owner), id, cap, *cursor, 0).await {
                Ok(mut row) => {
                    let actual = row["output"].as_str().unwrap_or("").chars().count();
                    // The legacy single status floor is 1000. Do not advance a
                    // cursor if this batch cannot afford its complete chunk.
                    if actual > remaining {
                        row = json!({"process_id":id,"error":"batch output budget exhausted; retry with previous cursor","output_cursor":cursor});
                    } else {
                        remaining -= actual;
                    }
                    row
                }
                Err(e) => json!({"process_id":id,"error":e.to_string()}),
            };
            results.push(row);
        }
        Ok(json!({"results":results,"returned_chars":budget-remaining}))
    }
    pub async fn status(
        &self,
        owner: Option<&str>,
        id: &str,
        tail: usize,
        cursor: Option<usize>,
        wait_seconds: u64,
    ) -> Result<Value> {
        self.wait_status(owner, id, tail, cursor, wait_seconds, false)
            .await
    }
    pub async fn wait_status(
        &self,
        owner: Option<&str>,
        id: &str,
        tail: usize,
        cursor: Option<usize>,
        wait_seconds: u64,
        until_exit: bool,
    ) -> Result<Value> {
        self.wait_status_checked(owner, id, tail, cursor, wait_seconds, until_exit, || Ok(()))
            .await
    }
    pub(crate) async fn wait_status_checked(
        &self,
        owner: Option<&str>,
        id: &str,
        tail: usize,
        cursor: Option<usize>,
        wait_seconds: u64,
        until_exit: bool,
        check: impl Fn() -> Result<()> + Send + Sync,
    ) -> Result<Value> {
        let job = self.lookup(owner, id)?;
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(wait_seconds.min(MAX_WAIT_SECONDS));
        let code = loop {
            check()?;
            let changed = job.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let code = {
                let mut child = job.child.lock().await;
                poll_exit(&job, &mut child)?
            };
            let has_output = job.output.lock().total > cursor.unwrap_or(0);
            if code.is_some()
                || (!until_exit && has_output)
                || tokio::time::Instant::now() >= deadline
            {
                break code;
            }
            // A periodic wake also handles quiet processes without requiring
            // another client's health/status request to observe their exit.
            let next = deadline.min(tokio::time::Instant::now() + Duration::from_millis(250));
            let _ = tokio::time::timeout_at(next, changed).await;
        };
        if code.is_some() {
            drain_job(&job).await;
        }
        check()?;
        let mut row = job_row(&job, code);
        let mut output = job.output.lock();
        let (text, next_cursor, dropped, truncated) =
            output.since(cursor, tail.clamp(1000, MAX_TOOL_OUTPUT));
        let artifact_path = output.artifact_path(false);
        let object = row.as_object_mut().unwrap();
        object.insert("output".into(), json!(text));
        object.insert("output_cursor".into(), json!(cursor));
        object.insert("next_output_cursor".into(), json!(next_cursor));
        object.insert("output_dropped_chars".into(), json!(dropped));
        object.insert("output_truncated".into(), json!(truncated || dropped > 0));
        object.insert("output_artifact_path".into(), json!(artifact_path));
        if output.spill_capped {
            object.insert("output_artifact_truncated".into(), json!(true));
        }
        Ok(row)
    }
    pub async fn list(&self, owner: Option<&str>) -> Value {
        let jobs: Vec<_> = self
            .jobs
            .lock()
            .values()
            .filter(|job| owner.is_none_or(|owner| job.owner == owner))
            .cloned()
            .collect();
        let mut rows = Vec::new();
        for j in jobs {
            if let Ok(v) = self.status(owner, &j.id, 2000, None, 0).await {
                rows.push(v)
            }
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row["started_at"].as_u64().unwrap_or(0)));
        self.cleanup_stale();
        json!({"processes":rows})
    }
    pub async fn stop(&self, owner: Option<&str>, id: &str) -> Result<Value> {
        let job = self.lookup(owner, id)?;
        let mut child = job.child.lock().await;
        if poll_exit(&job, &mut child)?.is_none() {
            child.stop(job.job_object.as_ref()).await?;
            *job.stopped.lock() = true;
        }
        let code = poll_exit(&job, &mut child)?;
        drop(child);
        drain_job(&job).await;
        Ok(job_row(&job, code))
    }
    pub fn count(&self) -> usize {
        let jobs: Vec<_> = self.jobs.lock().values().cloned().collect();
        jobs.iter()
            .filter(|job| {
                match job.child.try_lock() {
                    Ok(mut child) => !matches!(poll_exit(job, &mut child), Ok(Some(_))),
                    Err(_) => true, // locked/busy must never appear idle to the updater
                }
            })
            .count()
    }
    pub async fn shutdown(&self) {
        let jobs: Vec<_> = self.jobs.lock().values().cloned().collect();
        for job in jobs {
            let mut child = job.child.lock().await;
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.stop(job.job_object.as_ref()).await;
            }
            let _ = poll_exit(&job, &mut child);
        }
    }
    pub async fn maintain(&self) {
        self.count();
        let expired: Vec<_> = self
            .jobs
            .lock()
            .values()
            .filter(|job| {
                job.ended_at.lock().is_none()
                    && job
                        .deadline
                        .is_some_and(|deadline| Instant::now() >= deadline)
            })
            .cloned()
            .collect();
        for job in expired {
            let mut child = job.child.lock().await;
            if matches!(poll_exit(&job, &mut child), Ok(None)) {
                match child.stop(job.job_object.as_ref()).await {
                    Ok(_) => {
                        job.timed_out.store(true, Ordering::Release);
                        let _ = poll_exit(&job, &mut child);
                    }
                    Err(error) => {
                        eprintln!("warning: background timeout termination failed: {error}")
                    }
                }
            }
        }
        let ended: Vec<_> = self
            .jobs
            .lock()
            .values()
            .filter(|job| job.ended_at.lock().is_some())
            .cloned()
            .collect();
        for job in ended {
            drain_job(&job).await;
        }
        self.cleanup_stale();
        self.maintain_output_files();
    }
    pub async fn revoke_owner(&self, owner: &str) {
        let ids: Vec<_> = self
            .jobs
            .lock()
            .values()
            .filter(|job| job.owner == owner && job.ended_at.lock().is_none())
            .map(|job| job.id.clone())
            .collect();
        for id in ids {
            if let Err(error) = self.stop(Some(owner), &id).await {
                eprintln!("warning: revoked background job could not be stopped: {error}");
            }
        }
    }
    fn cleanup_stale(&self) {
        self.count();
        let cutoff = now().saturating_sub(FINISHED_TTL_SECONDS);
        let mut jobs = self.jobs.lock();
        jobs.retain(|_, job| job.ended_at.lock().is_none_or(|ended| ended >= cutoff));
        let mut finished: Vec<_> = jobs
            .iter()
            .filter_map(|(id, job)| job.ended_at.lock().map(|end| (end, id.clone())))
            .collect();
        finished.sort_unstable();
        let excess = finished.len().saturating_sub(MAX_FINISHED_JOBS);
        for (_, id) in finished.into_iter().take(excess) {
            jobs.remove(&id);
        }
    }
}
fn validate_terminal_size(columns: u16, rows: u16) -> Result<()> {
    if !(1..=512).contains(&columns) || !(1..=300).contains(&rows) {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "terminal columns must be 1-512 and rows 1-300",
        ));
    }
    Ok(())
}

pub(crate) fn terminal_available() -> bool {
    #[cfg(windows)]
    {
        terminal::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn poll_exit(job: &ProcessJob, child: &mut ManagedChild) -> Result<Option<i32>> {
    let Some(status) = child.try_wait()? else {
        return Ok(None);
    };
    let mut ended = job.ended_at.lock();
    if ended.is_none() {
        *ended = Some(now());
        job.stdin_open.store(false, Ordering::Release);
        if let Ok(mut pipe) = job.stdin.try_lock() {
            pipe.take();
        }
        job.changed.notify_waiters();
        if let Some(object) = &job.job_object {
            object.terminate();
        }
        child.close_terminal();
    }
    Ok(Some(status.code().unwrap_or(-1)))
}

async fn drain_job(job: &ProcessJob) {
    let mut tasks = job.capture_tasks.lock().await;
    if let Some((stdout, stderr)) = tasks.take() {
        tokio::join!(
            drain_capture(stdout, Duration::from_secs(2)),
            drain_capture(stderr, Duration::from_secs(2))
        );
        job.output.lock().finish_spill();
    }
}

fn job_row(job: &ProcessJob, code: Option<i32>) -> Value {
    let stopped = *job.stopped.lock();
    let timed_out = job.timed_out.load(Ordering::Acquire);
    let mut row = json!({"process_id":job.id,"command":job.command,"cwd":job.cwd,"pid":job.pid,"process_isolation":if job.job_object.is_some(){"job_object"}else{"process_tree_fallback"},"status":if timed_out{"timed_out"}else if stopped{"stopped"}else if code.is_none(){"running"}else if code==Some(0){"completed"}else{"failed"},"return_code":code,"started_at":job.started_at,"ended_at":*job.ended_at.lock(),"stdin_open":code.is_none()&&job.stdin_open.load(Ordering::Acquire)});
    if job.direct {
        row["execution_mode"] = json!("direct");
    }
    if let Some((columns, rows)) = *job.terminal_size.lock() {
        row["terminal"] = json!(true);
        row["columns"] = json!(columns);
        row["rows"] = json!(rows);
        row["output_encoding"] = json!("utf-8-vt");
    }
    if job.deadline.is_some() {
        row["timed_out"] = json!(timed_out);
    }
    row
}
pub(super) fn spawn_capture<R>(
    stream: Option<R>,
    capture: Arc<Mutex<Capture>>,
    prefix: &'static str,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        if let Some(mut stream) = stream {
            let mut buf = vec![0u8; 65_536].into_boxed_slice();
            let mut decoder = Utf8StreamDecoder::default();
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) => {
                        let text = decoder.finish();
                        if !text.is_empty() {
                            let mut capture = capture.lock();
                            if !prefix.is_empty() {
                                capture.append(prefix)
                            }
                            capture.append(&text)
                        }
                        break;
                    }
                    Err(_) => break,
                    Ok(n) => {
                        let text = decoder.push(&buf[..n]);
                        if !text.is_empty() {
                            let mut capture = capture.lock();
                            if !prefix.is_empty() {
                                capture.append(prefix)
                            }
                            capture.append(&text)
                        }
                    }
                }
            }
        }
    })
}
pub(super) async fn finish_limited_child(
    child: &mut Child,
    job: Option<&ProcessJobObject>,
    deadline: tokio::time::Instant,
    truncated: bool,
    timed_out: &mut bool,
) -> Result<std::process::ExitStatus> {
    let status = if truncated || *timed_out {
        stop_child(child, job).await?
    } else {
        match tokio::time::timeout_at(deadline, child.wait()).await {
            Ok(status) => status?,
            Err(_) => {
                *timed_out = true;
                stop_child(child, job).await?
            }
        }
    };
    // Owned descendants can keep the pipes open even after the root exits.
    if let Some(job) = job {
        job.terminate();
    }
    Ok(status)
}

async fn stop_child(
    child: &mut Child,
    job: Option<&ProcessJobObject>,
) -> Result<std::process::ExitStatus> {
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    if !job.is_some_and(ProcessJobObject::terminate) {
        terminate_tree(child.id().unwrap_or(0)).await;
    }
    if child.try_wait()?.is_none() {
        // A direct kill uses the owned child handle, not a stale PID.
        if let Err(error) = child.start_kill()
            && child.try_wait()?.is_none()
        {
            return Err(error.into());
        }
    }
    Ok(tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .context("process did not exit after termination")??)
}

pub(super) async fn drain_capture(mut task: tokio::task::JoinHandle<()>, timeout: Duration) {
    if tokio::time::timeout(timeout, &mut task).await.is_err() {
        task.abort();
        let _ = task.await;
    }
}

async fn terminate_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("taskkill.exe");
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            command
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags_no_window()
                .kill_on_drop(true)
                .output(),
        )
        .await;
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .output()
            .await;
    }
}
fn validate_command(command: &str) -> Result<()> {
    if command.contains('\0') {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "command contains a NUL character",
        ));
    }
    if command.trim().is_empty() {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "command must not be empty",
        ));
    }
    Ok(())
}

pub(crate) enum Launch<'a> {
    PowerShell(&'a str),
    Direct {
        program: &'a str,
        arguments: &'a [String],
    },
}
impl Launch<'_> {
    fn build(&self, cwd: &Path) -> Result<(Command, String, bool)> {
        match self {
            Self::PowerShell(command) => {
                validate_command(command)?;
                Ok((powershell(command, cwd), (*command).to_owned(), false))
            }
            Self::Direct { program, arguments } => {
                validate_command(program)?;
                // Do not allow Windows to reinterpret a .bat/.cmd target
                // through cmd.exe when literal argv was requested.
                if !program.to_ascii_lowercase().ends_with(".exe")
                    || arguments.len() > 256
                    || arguments.iter().any(|arg| arg.contains('\0'))
                    || arguments
                        .iter()
                        .map(|arg| arg.encode_utf16().count().saturating_add(3))
                        .sum::<usize>()
                        > 30000
                {
                    bail!(
                        "direct mode requires a Windows .exe and at most 256 NUL-free arguments within the command-line length limit"
                    );
                }
                let mut cmd = Command::new(program);
                cmd.args(*arguments)
                    .current_dir(cwd)
                    .kill_on_drop(true)
                    .creation_flags_no_window();
                sanitize_env(&mut cmd);
                // Keep argv out of retained process status; the caller already
                // has its exact inputs and arguments can contain credentials.
                Ok((
                    cmd,
                    format!("{program} [direct argv: {} arguments]", arguments.len()),
                    true,
                ))
            }
        }
    }
}
fn powershell(command: &str, cwd: &Path) -> Command {
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        command,
    ])
    .current_dir(cwd)
    .kill_on_drop(true)
    .creation_flags_no_window();
    sanitize_env(&mut cmd);
    cmd
}
pub(super) fn sanitize_env(cmd: &mut Command) {
    for (k, _) in env::vars() {
        if blocked_env_name(&k) {
            cmd.env_remove(k);
        }
    }
}
pub(super) fn blocked_env_name(name: &str) -> bool {
    static SENSITIVE: OnceLock<regex::Regex> = OnceLock::new();
    let upper = name.to_ascii_uppercase();
    let injection = [
        "BASH_ENV",
        "ENV",
        "GIT_ASKPASS",
        "NODE_OPTIONS",
        "PROMPT_COMMAND",
        "PYTHONHOME",
        "PYTHONINSPECT",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "RUBYOPT",
        "SSH_ASKPASS",
    ];
    let prefixes = [
        "MCP_",
        "OPENAI_",
        "ANTHROPIC_",
        "GEMINI_",
        "GOOGLE_",
        "GITHUB_",
        "GH_",
        "AWS_",
        "AZURE_",
        "CLOUDFLARE_",
        "TELEGRAM_",
        "TAILSCALE_",
    ];
    injection.contains(&upper.as_str())||SENSITIVE.get_or_init(||regex::Regex::new(r"(^|_)(TOKEN|SECRET|PASSWORD|PASSWD|API_?KEY|AUTH|COOKIE|CREDENTIAL|PRIVATE_?KEY|ACCESS_?KEY|CLIENT_?SECRET)($|_)").unwrap()).is_match(&upper)||prefixes.iter().any(|p|upper.starts_with(p))
}
pub fn environment_self_check() -> bool {
    !blocked_env_name("WEBJK_SAFE_VALUE")
        && blocked_env_name("OPENAI_API_KEY")
        && blocked_env_name("NODE_OPTIONS")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn descendant_is_contained_before_parent_first_instruction() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-job-containment-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let target = root.join("unexpected.txt");
        let processes = Processes::new(root.join("output"));
        let script = format!(
            "Start-Sleep -Milliseconds 1200; [IO.File]::WriteAllText('{}','escaped')",
            target.display().to_string().replace("'", "''")
        );
        let encoded = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            script
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        let command = format!(
            "Start-Process powershell.exe -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand','{encoded}'; Write-Output parent-done"
        );
        let result = processes.run(&command, &root, 8, 2000).await?;
        assert_eq!(result["return_code"], 0);
        assert_eq!(result["process_isolation"], "job_object");
        assert!(result["stdout"].as_str().unwrap().contains("parent-done"));
        tokio::time::sleep(Duration::from_millis(1700)).await;
        assert!(!target.exists(), "descendant escaped the Job Object");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn child_wait_deadline_covers_exit_even_after_output_read() -> Result<()> {
        let mut cmd = powershell("Start-Sleep -Seconds 5", &env::temp_dir());
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        let (mut child, object) = spawn_managed(&mut cmd)?;
        let start = Instant::now();
        let mut timed_out = false;
        finish_limited_child(
            &mut child,
            object.as_ref(),
            tokio::time::Instant::now() + Duration::from_millis(200),
            false,
            &mut timed_out,
        )
        .await?;
        assert!(timed_out && child.try_wait()?.is_some());
        assert!(start.elapsed() < Duration::from_secs(5));
        Ok(())
    }

    #[tokio::test]
    async fn locked_job_is_busy_and_terminal_output_is_drained() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-process-count-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let processes = Processes::new(root.clone());
        let result = processes.start(
            "",
            "Start-Sleep -Milliseconds 300; [Console]::Write('last-output')",
            &root,
        )?;
        let id = result["process_id"].as_str().unwrap();
        let job = processes.jobs.lock().get(id).unwrap().clone();
        let lock = job.child.lock().await;
        assert_eq!(processes.count(), 1);
        drop(lock);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while processes.count() != 0 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let row = processes.status(Some(""), id, 1000, Some(0), 0).await?;
        assert_eq!(row["status"], "completed");
        assert!(row["output"].as_str().unwrap().contains("last-output"));
        assert!(row["ended_at"].is_number());
        drop(job);
        drop(processes);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn long_wait_returns_same_job_and_is_owner_scoped() -> Result<()> {
        let root = env::temp_dir().join(format!("wjk-long-wait-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let processes = Processes::new(root.clone());
        let started = processes.start(
            "grant-a",
            "Start-Sleep -Seconds 2; Write-Output done",
            &root,
        )?;
        let id = started["process_id"].as_str().unwrap();
        assert!(
            processes
                .status(Some("grant-b"), id, 1000, None, 0)
                .await
                .is_err()
        );
        assert!(processes.stop(Some("grant-b"), id).await.is_err());
        assert!(
            processes.list(Some("grant-b")).await["processes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let first = processes
            .wait_status(Some("grant-a"), id, 1000, Some(0), 1, true)
            .await?;
        assert_eq!(first["status"], "running");
        let final_row = processes
            .status(Some("grant-a"), id, 1000, Some(0), 5)
            .await?;
        let final_row = if final_row["status"] == "running" {
            processes
                .wait_status(Some("grant-a"), id, 1000, Some(0), 5, true)
                .await?
        } else {
            final_row
        };
        assert_eq!(final_row["process_id"], started["process_id"]);
        assert_eq!(final_row["pid"], started["pid"]);
        assert_eq!(final_row["status"], "completed");
        assert!(final_row["output"].as_str().unwrap().contains("done"));
        assert!(
            processes
                .status(
                    Some("grant-a"),
                    id,
                    1000,
                    final_row["next_output_cursor"].as_u64().map(|x| x as usize),
                    0
                )
                .await?["output"]
                .as_str()
                .unwrap()
                .is_empty()
        );
        processes.maintain().await;
        assert_eq!(processes.count(), 0);
        drop(processes);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn stdin_is_opt_in_owner_scoped_and_closes_at_eof() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-input-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let processes = Processes::new(root.clone());
        let started = processes.start_with_input("owner-a",
            "[Console]::InputEncoding=[Text.Encoding]::UTF8; [Console]::OutputEncoding=[Text.Encoding]::UTF8; [Console]::Write('ready'); $text=[Console]::In.ReadToEnd(); [Console]::Write('received:'+ $text)", &root, true)?;
        let id = started["process_id"].as_str().unwrap();
        assert_eq!(started["stdin_open"], true);
        assert!(
            processes
                .send_input("owner-b", id, "wrong", false)
                .await
                .is_err()
        );
        assert!(
            processes
                .send_input("owner-a", id, &"x".repeat(65537), false)
                .await
                .is_err()
        );
        let first = processes.send_input("owner-a", id, "한글🙂", false).await?;
        assert_eq!(first["stdin_bytes_written"], "한글🙂".len());
        assert_eq!(first["stdin_write_complete"], true);
        let second = processes.send_input("owner-a", id, "\nlast", true).await?;
        assert_eq!(second["stdin_write_complete"], true);
        assert_eq!(second["stdin_open"], false);
        let end = processes
            .wait_status(Some("owner-a"), id, 2000, None, 10, true)
            .await?;
        assert_eq!(end["status"], "completed", "{end}");
        assert!(
            end["output"]
                .as_str()
                .unwrap()
                .contains("received:한글🙂\nlast"),
            "{end}"
        );
        assert!(
            processes
                .send_input("owner-a", id, "again", false)
                .await
                .is_err()
        );
        let other = processes.start("owner-b", "Start-Sleep -Seconds 2", &root)?;
        let other_id = other["process_id"].as_str().unwrap();
        assert!(
            processes
                .send_input("owner-b", other_id, "no pipe", false)
                .await
                .is_err()
        );
        let batch = processes
            .status_batch(
                "owner-a",
                &[
                    (id.to_owned(), None),
                    (other_id.to_owned(), None),
                    ("missing".into(), None),
                ],
                3000,
            )
            .await?;
        assert_eq!(batch["results"][0]["status"], "completed");
        assert!(batch["results"][1]["error"].is_string());
        assert!(batch["results"][2]["error"].is_string());
        assert!(batch["returned_chars"].as_u64().unwrap() <= 3000);
        processes.stop(Some("owner-b"), other_id).await?;
        drop(processes);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn capture_chunks_match_previous_scalar_ring() {
        let mut output = Capture::new(9, 17);
        let mut expected = String::new();
        for part in ["ab", "한국어🙂", "z".repeat(53).as_str(), "last🙂"] {
            expected.push_str(part);
            output.append(part);
            let chars: Vec<_> = expected.chars().collect();
            assert_eq!(output.total, chars.len());
            assert_eq!(output.head, chars.iter().take(9).collect::<String>());
            assert_eq!(
                output.tail(17),
                chars[chars.len().saturating_sub(17)..]
                    .iter()
                    .collect::<String>()
            );
        }
    }

    #[test]
    fn spill_cap_preserves_unicode_boundary_and_tail() -> Result<()> {
        let root = env::temp_dir().join(format!("wjk-output-cap-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("output.log");
        let mut capture = Capture::new(0, 16).with_spill(path.clone(), 1);
        capture.append("ab");
        capture.spill_bytes = MAX_ARTIFACT_BYTES - 3;
        capture.append("🙂xyz");
        assert!(capture.spill_capped);
        capture.append("final");
        assert_eq!(capture.tail(16), "ab🙂xyzfinal");
        assert_eq!(capture.artifact_path(false).as_deref(), path.to_str());
        drop(capture);
        assert_eq!(fs::read(&path)?, b"ab");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    #[ignore = "manual release capture throughput comparison"]
    fn benchmark_capture_chunks() {
        fn old_append(out: &mut Capture, text: &str) {
            for ch in text.chars() {
                out.total += 1;
                if out.head_chars < out.head_limit {
                    out.head.push(ch);
                    out.head_chars += 1;
                }
                if out.tail_limit > 0 {
                    out.tail.push_back(ch);
                    if out.tail.len() > out.tail_limit {
                        out.tail.pop_front();
                    }
                }
            }
        }
        let text = "x".repeat(65536);
        let mut before = Vec::new();
        let mut after = Vec::new();
        for trial in 0..15 {
            for new in if trial % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            } {
                let mut capture = Capture::new(100000, 200000);
                let begin = Instant::now();
                for _ in 0..64 {
                    if new {
                        capture.append(&text);
                    } else {
                        old_append(&mut capture, &text);
                    }
                }
                let elapsed = begin.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(capture.total, 4194304);
                assert_eq!(capture.head.len(), 100000);
                assert_eq!(capture.tail.len(), 200000);
                std::hint::black_box(capture);
                if new {
                    after.push(elapsed);
                } else {
                    before.push(elapsed);
                }
            }
        }
        before.sort_by(f64::total_cmp);
        after.sort_by(f64::total_cmp);
        println!(
            "CAPTURE 4MiB baseline_p50_ms={:.3} chunked_p50_ms={:.3}",
            before[7], after[7]
        );
    }

    #[test]
    fn output_cleanup_preserves_unrelated_files() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-output-clean-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        fs::write(root.join("user-notes.log"), b"keep")?;
        for i in 0..130 {
            fs::write(root.join(format!("{i:032x}-stdout.log")), b"fixture")?;
        }
        let _processes = Processes::new(root.clone());
        assert_eq!(fs::read(root.join("user-notes.log"))?, b"keep");
        assert_eq!(fs::read_dir(&root)?.count(), 129);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn periodic_output_cleanup_preserves_in_use_artifacts() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-live-output-clean-{}", Uuid::new_v4()));
        let processes = Processes::new(root.clone());
        let active = format!("{:032x}", 0);
        let active_path = processes.artifact(&active, "stdout");
        processes.foreground.lock().insert(active.clone());
        fs::write(&active_path, b"active")?;
        for i in 1..=130 {
            fs::write(
                processes.artifact(&format!("{i:032x}"), "stdout"),
                b"fixture",
            )?;
        }
        fs::write(root.join("user-notes.log"), b"keep")?;
        *processes.last_output_cleanup.lock() = Instant::now() - OUTPUT_CLEANUP_INTERVAL;
        processes.maintain_output_files();
        assert_eq!(fs::read(&active_path)?, b"active");
        assert_eq!(fs::read(root.join("user-notes.log"))?, b"keep");
        assert_eq!(fs::read_dir(&root)?.count(), 130);
        let spill = processes.artifact(&active, "stderr");
        let mut capture = Capture::new(0, 16).with_spill(spill.clone(), 1);
        capture.append("retained output");
        capture.finish_spill();
        assert!(capture.spill_file.is_none());
        assert_eq!(
            capture.artifact_path(false),
            Some(spill.display().to_string())
        );
        assert_eq!(fs::read(&spill)?, b"retained output");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
