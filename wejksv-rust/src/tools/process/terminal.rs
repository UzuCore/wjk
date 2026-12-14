//! Windows pseudoconsole with overlapped host pipes, literal argv, and
//! dynamic API lookup so unsupported Windows versions can still run pipe jobs.
use super::{ProcessJobObject, blocked_env_name};
use anyhow::{Context, Result, bail};
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::ExitStatus,
    ptr,
    sync::OnceLock,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Console::{COORD, HPCON},
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread,
            STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
            WaitForSingleObject,
        },
    },
};

type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type Resize = unsafe extern "system" fn(HPCON, COORD) -> i32;
type Close = unsafe extern "system" fn(HPCON);
#[derive(Clone, Copy)]
struct Api {
    create: Create,
    resize: Resize,
    close: Close,
}
fn api() -> Result<Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let module = GetModuleHandleW(wide(OsStr::new("kernel32.dll")).as_ptr());
        if module.is_null() {
            return None;
        }
        let create = GetProcAddress(module, c"CreatePseudoConsole".as_ptr().cast())?;
        let resize = GetProcAddress(module, c"ResizePseudoConsole".as_ptr().cast())?;
        let close = GetProcAddress(module, c"ClosePseudoConsole".as_ptr().cast())?;
        Some(Api {
            create: std::mem::transmute::<_, Create>(create),
            resize: std::mem::transmute::<_, Resize>(resize),
            close: std::mem::transmute::<_, Close>(close),
        })
    })
    .context("Windows ConPTY is unavailable; requires Windows 10 version 1809 or later")
}

pub(super) fn available() -> bool {
    api().is_ok()
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

// Legacy .NET Framework console applications can reject a verbatim DOS
// executable/current-directory path while resolving their configuration.
// Only remove the prefix for ordinary short drive paths that resolve to the
// exact same canonical path. Keep UNC, long and special paths unchanged.
fn launch_path(path: &Path) -> PathBuf {
    if let Some(normal) = path.to_str().and_then(|value| value.strip_prefix(r"\\?\"))
        && normal.as_bytes().get(1) == Some(&b':')
        && normal.as_bytes().get(2) == Some(&b'\\')
        && normal.encode_utf16().count() < 260
        && Path::new(normal)
            .canonicalize()
            .is_ok_and(|resolved| resolved == path)
    {
        return PathBuf::from(normal);
    }
    path.to_path_buf()
}

fn quote_arg(value: &OsStr, out: &mut Vec<u16>) {
    let slash = b'\\' as u16;
    let quote = b'"' as u16;
    out.push(quote);
    let mut slashes = 0;
    for ch in value.encode_wide() {
        if ch == slash {
            slashes += 1;
            continue;
        }
        if ch == quote {
            out.extend(std::iter::repeat_n(slash, slashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(slash, slashes));
        }
        slashes = 0;
        out.push(ch);
    }
    out.extend(std::iter::repeat_n(slash, slashes * 2));
    out.push(quote);
}

fn command_line(program: &Path, arguments: &[String]) -> Result<Vec<u16>> {
    let mut out = Vec::new();
    quote_arg(program.as_os_str(), &mut out);
    for arg in arguments {
        if arg.contains('\0') {
            bail!("terminal argument contains NUL");
        }
        out.push(b' ' as u16);
        quote_arg(OsStr::new(arg), &mut out);
    }
    out.push(0);
    if out.len() > 32767 {
        bail!("terminal command line exceeds Windows length limit");
    }
    Ok(out)
}

fn environment() -> Vec<u16> {
    let mut vars = std::env::vars_os()
        .filter(|(key, _)| !blocked_env_name(&key.to_string_lossy()))
        .collect::<Vec<(OsString, OsString)>>();
    vars.sort_by_key(|(key, _)| key.to_string_lossy().to_uppercase());
    let mut out = Vec::new();
    for (key, value) in vars {
        out.extend(key.encode_wide());
        out.push(b'=' as u16);
        out.extend(value.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

pub(super) struct Pipes {
    pub input: NamedPipeServer,
    pub output: NamedPipeServer,
    child_input: File,
    child_output: File,
}
impl Pipes {
    pub async fn connect() -> Result<Self> {
        // Random first-instance local pipes. Host ends are overlapped and
        // cancellable; the ends passed to ConPTY are synchronous as required.
        let id = uuid::Uuid::new_v4().simple().to_string();
        let input_name = format!(r"\\.\pipe\webjk-pty-{id}-in");
        let output_name = format!(r"\\.\pipe\webjk-pty-{id}-out");
        let input = ServerOptions::new()
            .access_inbound(false)
            .access_outbound(true)
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&input_name)?;
        let child_input = OpenOptions::new().read(true).open(&input_name)?;
        input.connect().await?;
        let output = ServerOptions::new()
            .access_inbound(true)
            .access_outbound(false)
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&output_name)?;
        let child_output = OpenOptions::new().write(true).open(&output_name)?;
        output.connect().await?;
        Ok(Self {
            input,
            output,
            child_input,
            child_output,
        })
    }
    pub fn split(self) -> (NamedPipeServer, NamedPipeServer, File, File) {
        (self.input, self.output, self.child_input, self.child_output)
    }
}

struct Console {
    handle: HPCON,
    api: Api,
}
impl Drop for Console {
    fn drop(&mut self) {
        let handle = self.handle;
        let close = self.api.close;
        // ClosePseudoConsole can block until output is drained on older
        // Windows. Keep it off the Tokio runtime worker and process lock.
        if std::thread::Builder::new()
            .name("webjk-conpty-close".into())
            .spawn(move || unsafe { close(handle) })
            .is_err()
        {
            unsafe { close(handle) };
        }
    }
}
struct Attributes {
    _storage: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}
impl Attributes {
    fn new(console: HPCON) -> Result<Self> {
        let mut bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes);
        }
        if bytes == 0 || bytes > 64 * 1024 {
            bail!("invalid ConPTY startup attribute allocation");
        }
        let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let attributes = Self {
            _storage: storage,
            list,
        };
        if unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console as *const c_void,
                std::mem::size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(attributes)
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.list);
        }
    }
}

pub(super) struct Child {
    process: OwnedHandle,
    pub pid: u32,
    console: Option<Console>,
}
impl Child {
    pub fn spawn(
        program: &Path,
        arguments: &[String],
        cwd: &Path,
        columns: u16,
        rows: u16,
        child_input: File,
        child_output: File,
    ) -> Result<(Self, ProcessJobObject)> {
        let api = api()?;
        let program = launch_path(program);
        let cwd = launch_path(cwd);
        let mut command = command_line(&program, arguments)?;
        let app = wide(program.as_os_str());
        let cwd = wide(cwd.as_os_str());
        let environment = environment();
        let mut handle = 0;
        let hr = unsafe {
            (api.create)(
                COORD {
                    X: columns as i16,
                    Y: rows as i16,
                },
                child_input.as_raw_handle() as _,
                child_output.as_raw_handle() as _,
                0,
                &mut handle,
            )
        };
        if hr < 0 {
            bail!("CreatePseudoConsole failed: HRESULT 0x{:08x}", hr as u32);
        }
        let console = Console { handle, api };
        drop(child_input);
        drop(child_output);
        let attributes = Attributes::new(handle)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        // Null standard handles let Windows initialize the pseudoconsole
        // instead of duplicating the server's redirected stdio.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attributes.list;
        let mut process = PROCESS_INFORMATION::default();
        if unsafe {
            CreateProcessW(
                app.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let process_handle = unsafe { OwnedHandle::from_raw_handle(process.hProcess as _) };
        let primary_thread = unsafe { OwnedHandle::from_raw_handle(process.hThread as _) };
        let job = match ProcessJobObject::attach_handle(process.hProcess) {
            Ok(job) => job,
            Err(error) => {
                unsafe {
                    TerminateProcess(process.hProcess, 1);
                }
                return Err(error).context("could not isolate suspended ConPTY child");
            }
        };
        if unsafe { ResumeThread(primary_thread.as_raw_handle() as _) } != 1 {
            job.terminate();
            unsafe {
                TerminateProcess(process.hProcess, 1);
            }
            bail!("could not resume suspended ConPTY child exactly once");
        }
        Ok((
            Self {
                process: process_handle,
                pid: process.dwProcessId,
                console: Some(console),
            },
            job,
        ))
    }
    pub fn try_wait(&self) -> std::io::Result<Option<ExitStatus>> {
        match unsafe { WaitForSingleObject(self.process.as_raw_handle() as _, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.process.as_raw_handle() as _, &mut code) } == 0
                {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(Some(ExitStatus::from_raw(code)))
                }
            }
            _ => Err(std::io::Error::last_os_error()),
        }
    }
    pub fn terminate(&self) -> std::io::Result<()> {
        if self.try_wait()?.is_none()
            && unsafe { TerminateProcess(self.process.as_raw_handle() as _, 1) } == 0
            && self.try_wait()?.is_none()
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    pub fn close_console(&mut self) {
        self.console.take();
    }
    pub fn resize(&self, columns: u16, rows: u16) -> Result<()> {
        let console = self
            .console
            .as_ref()
            .context("terminal has already closed")?;
        let hr = unsafe {
            (console.api.resize)(
                console.handle,
                COORD {
                    X: columns as i16,
                    Y: rows as i16,
                },
            )
        };
        if hr < 0 {
            bail!("ResizePseudoConsole failed: HRESULT 0x{:08x}", hr as u32);
        }
        Ok(())
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.terminate();
        self.close_console();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_only_equivalent_short_drive_paths() -> Result<()> {
        let executable = std::env::current_exe()?.canonicalize()?;
        let plain = launch_path(&executable);
        assert_eq!(plain.canonicalize()?, executable);
        let special = Path::new(r"\\?\UNC\server\share\app.exe");
        assert_eq!(launch_path(special), special);
        Ok(())
    }
    #[test]
    fn quotes_windows_terminal_arguments() {
        let args = vec![
            "".into(),
            "a b".into(),
            "a\"b".into(),
            "C:\\path with space\\".into(),
        ];
        let result = command_line(Path::new("C:\\tool.exe"), &args).unwrap();
        let text = String::from_utf16_lossy(&result[..result.len() - 1]);
        assert_eq!(
            text,
            r#""C:\tool.exe" "" "a b" "a\"b" "C:\path with space\\""#
        );
    }

    #[test]
    fn probe_child() -> Result<()> {
        if !std::env::args().any(|arg| arg == "tools::process::terminal::tests::probe_child") {
            return Ok(());
        }
        use std::io::{Write, stdin, stdout};
        use windows_sys::Win32::System::Console::{
            CONSOLE_SCREEN_BUFFER_INFO, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
            GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            SetConsoleMode,
        };
        let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        let mut mode = 0;
        assert_ne!(unsafe { GetConsoleMode(input, &mut mode) }, 0);
        assert_ne!(unsafe { GetConsoleMode(output, &mut mode) }, 0);
        assert_ne!(
            unsafe { SetConsoleMode(output, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) },
            0
        );
        println!("PTY_READY");
        stdout().flush()?;
        let mut value = String::new();
        stdin().read_line(&mut value)?;
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        assert_ne!(unsafe { GetConsoleScreenBufferInfo(output, &mut info) }, 0);
        println!(
            "PTY_SIZE={}x{}",
            info.srWindow.Right - info.srWindow.Left + 1,
            info.srWindow.Bottom - info.srWindow.Top + 1
        );
        println!("PTY_INPUT={}", value.trim_end());
        println!("\x1b[31mPTY_ANSI\x1b[0m");
        stdout().flush()?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_terminal_input_resize_output_and_owner_scope() -> Result<()> {
        use super::super::{Launch, Processes};
        use std::time::{Duration, Instant};
        if !available() {
            return Ok(());
        }
        let root = std::env::temp_dir().join(format!("webjk-conpty-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let processes = Processes::new(root.join("output"));
        let executable = std::env::current_exe()?;
        let arguments = vec![
            "--exact".into(),
            "tools::process::terminal::tests::probe_child".into(),
            "--nocapture".into(),
        ];
        let started = processes
            .start_terminal(
                "owner",
                Launch::Direct {
                    program: executable.to_str().unwrap(),
                    arguments: &arguments,
                },
                &root,
                Some(20),
                80,
                24,
            )
            .await?;
        let id = started["process_id"].as_str().unwrap();
        assert_eq!(started["terminal"], true);
        assert_eq!(started["process_isolation"], "job_object");
        assert!(
            processes
                .resize_terminal("wrong-owner", id, 100, 37)
                .await
                .is_err()
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let row = processes
                .status(Some("owner"), id, 10000, Some(0), 0)
                .await?;
            if row["output"].as_str().unwrap_or("").contains("PTY_READY") {
                break;
            }
            assert!(Instant::now() < deadline, "{row}");
            assert_eq!(row["status"], "running", "{row}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let resized = processes.resize_terminal("owner", id, 100, 37).await?;
        assert_eq!(resized["columns"], 100);
        assert_eq!(resized["rows"], 37);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let input = processes
            .send_input("owner", id, "probe 한글\r", false)
            .await?;
        assert_eq!(input["stdin_write_complete"], true, "{input}");
        let final_row = processes
            .wait_status(Some("owner"), id, 10000, Some(0), 10, true)
            .await?;
        assert_eq!(final_row["status"], "completed", "{final_row}");
        let output = final_row["output"].as_str().unwrap_or("");
        assert!(output.contains("PTY_SIZE=100x37"), "{output:?}");
        assert!(output.contains("PTY_INPUT=probe 한글"), "{output:?}");
        assert!(
            output.contains("PTY_ANSI") && output.contains('\u{1b}'),
            "{output:?}"
        );
        drop(processes);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
