//! Explicitly enabled Win32 desktop operations. Window tokens identify a
//! live HWND and its process creation time; they are not a sandbox.
use crate::tool_error::{ToolErrorKind, user};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub fn enabled() -> bool {
    cfg!(windows) && std::env::var("WEBJK_ENABLE_DESKTOP_CONTROL").as_deref() == Ok("1")
}
pub fn call(a: &Value) -> Result<Value> {
    let action = a["action"].as_str().unwrap_or("status");
    if action == "status" {
        return Ok(
            json!({"enabled":enabled(),"platform":"windows","interactive_desktop_required":true}),
        );
    }
    if !enabled() {
        return Err(user(
            ToolErrorKind::InvalidInput,
            "desktop control is disabled; set WEBJK_ENABLE_DESKTOP_CONTROL=1 explicitly before starting the server",
        ));
    }
    #[cfg(windows)]
    return native::call(action, a);
    #[cfg(not(windows))]
    bail!("desktop control requires Windows")
}
#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        mem::size_of,
        os::windows::io::{FromRawHandle, OwnedHandle},
        sync::OnceLock,
    };
    use windows_sys::Win32::{
        Foundation::{FILETIME, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };
    static LANE: OnceLock<parking_lot::Mutex<()>> = OnceLock::new();
    fn invalid(msg: &str) -> anyhow::Error {
        user(ToolErrorKind::InvalidInput, msg)
    }
    fn identity(hwnd: HWND) -> Result<(u32, u64)> {
        if hwnd.is_null()
            || unsafe { IsWindow(hwnd) } == 0
            || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
        {
            return Err(invalid("window is no longer a top-level window"));
        }
        let mut pid = 0;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 || pid == 0 {
            bail!("window process unavailable");
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            bail!("window process identity unavailable");
        }
        let _owned = unsafe { OwnedHandle::from_raw_handle(handle as _) };
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
        {
            bail!("window process creation time unavailable");
        }
        let started =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        let mut again = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut again) };
        if again != pid {
            bail!("window identity changed");
        }
        Ok((pid, started))
    }
    fn token(hwnd: HWND, pid: u32, started: u64) -> String {
        format!("{:x}:{pid}:{started:x}", hwnd as usize)
    }
    fn target(a: &Value) -> Result<HWND> {
        let value = a["window_token"]
            .as_str()
            .filter(|s| s.len() <= 80)
            .context("window_token from list or inspect is required")?;
        let mut parts = value.split(':');
        let hwnd = usize::from_str_radix(parts.next().context("missing HWND")?, 16)? as HWND;
        let pid = parts.next().context("missing PID")?.parse::<u32>()?;
        let started = u64::from_str_radix(parts.next().context("missing creation time")?, 16)?;
        if parts.next().is_some() || identity(hwnd)? != (pid, started) {
            return Err(invalid("window identity changed; list again"));
        }
        Ok(hwnd)
    }
    fn rect(hwnd: HWND, client: bool) -> Result<RECT> {
        let mut r = RECT::default();
        let ok = unsafe {
            if client {
                GetClientRect(hwnd, &mut r)
            } else {
                GetWindowRect(hwnd, &mut r)
            }
        };
        if ok == 0 {
            bail!("window rectangle unavailable");
        }
        Ok(r)
    }
    fn rect_json(r: RECT) -> Value {
        json!({"x":r.left,"y":r.top,"width":r.right.saturating_sub(r.left),"height":r.bottom.saturating_sub(r.top)})
    }
    fn row(hwnd: HWND) -> Result<Value> {
        let (pid, started) = identity(hwnd)?;
        let mut title = [0u16; 512];
        let mut class = [0u16; 128];
        let n =
            unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) }.max(0) as usize;
        let c =
            unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
        let r = rect(hwnd, false)?;
        let client = rect(hwnd, true)?;
        if identity(hwnd)? != (pid, started) {
            bail!("window changed during inspection");
        }
        Ok(
            json!({"window_token":token(hwnd,pid,started),"pid":pid,"title":String::from_utf16_lossy(&title[..n.min(title.len())]),
            "class":String::from_utf16_lossy(&class[..c.min(class.len())]),"rect":rect_json(r),"client_rect":rect_json(client),
            "visible":unsafe{IsWindowVisible(hwnd)}!=0,"minimized":unsafe{IsIconic(hwnd)}!=0,
            "foreground":unsafe{GetForegroundWindow()}==hwnd}),
        )
    }
    struct List {
        rows: Vec<Value>,
        pid: Option<u32>,
        max: usize,
        seen: usize,
        truncated: bool,
    }
    unsafe extern "system" fn enumerate(hwnd: HWND, param: LPARAM) -> windows_sys::core::BOOL {
        let data = unsafe { &mut *(param as *mut List) };
        data.seen += 1;
        if data.seen > 4096 || data.rows.len() >= data.max {
            data.truncated = true;
            return 0;
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        if let Some(pid) = data.pid {
            let mut value = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut value) };
            if value != pid {
                return 1;
            }
        }
        if let Ok(value) = row(hwnd) {
            data.rows.push(value);
        }
        1
    }
    fn integer(a: &Value, key: &str, min: i64, max: i64) -> Result<i32> {
        a[key]
            .as_i64()
            .filter(|v| *v >= min && *v <= max)
            .map(|v| v as i32)
            .ok_or_else(|| invalid(&format!("{key} outside allowed range")))
    }
    fn foreground(hwnd: HWND, a: &Value) -> Result<()> {
        if target(a)? != hwnd
            || unsafe { GetForegroundWindow() } != hwnd
            || unsafe { IsWindowVisible(hwnd) } == 0
            || unsafe { IsIconic(hwnd) } != 0
        {
            return Err(invalid(
                "target must still be visible, restored and foreground; focus it explicitly first",
            ));
        }
        for key in [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN] {
            if unsafe { GetAsyncKeyState(key as i32) } < 0 {
                return Err(invalid("modifier key is currently held; input refused"));
            }
        }
        Ok(())
    }
    fn send(inputs: &[INPUT]) -> Result<usize> {
        let written = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        } as usize;
        if written != inputs.len() {
            bail!(
                "Windows accepted {written}/{} input events; do not replay blindly",
                inputs.len()
            );
        }
        Ok(written)
    }
    fn mouse(flag: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flag,
                    ..Default::default()
                },
            },
        }
    }
    fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    pub(super) fn call(action: &str, a: &Value) -> Result<Value> {
        let _lane = LANE.get_or_init(Default::default).lock();
        if action == "list" {
            let max = a
                .get("max_windows")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 128) as usize;
            let pid = a
                .get("pid")
                .filter(|v| !v.is_null())
                .map(|v| {
                    v.as_u64()
                        .filter(|v| *v > 0 && *v <= u32::MAX as u64)
                        .map(|v| v as u32)
                        .context("invalid pid")
                })
                .transpose()?;
            let mut data = List {
                rows: Vec::new(),
                pid,
                max,
                seen: 0,
                truncated: false,
            };
            let result =
                unsafe { EnumWindows(Some(enumerate), (&mut data as *mut List) as LPARAM) };
            if result == 0 && !data.truncated {
                bail!("window enumeration unavailable in this desktop");
            }
            return Ok(
                json!({"enabled":true,"windows":data.rows,"truncated":data.truncated,"visited":data.seen}),
            );
        }
        let hwnd = target(a)?;
        if action == "inspect" {
            return row(hwnd);
        }
        if a["confirm"].as_bool() != Some(true) {
            return Err(invalid(
                "desktop mutations require confirm=true and an exact window_token",
            ));
        }
        let mut count = None;
        match action {
            "focus" => {
                if unsafe { SetForegroundWindow(hwnd) } == 0
                    && unsafe { GetForegroundWindow() } != hwnd
                {
                    bail!("Windows foreground activation denied; no input sent");
                }
            }
            "minimize" | "restore" => {
                let command = if action == "minimize" {
                    SW_MINIMIZE
                } else {
                    SW_RESTORE
                };
                if unsafe { ShowWindowAsync(hwnd, command) } == 0 {
                    bail!("window show request rejected");
                }
            }
            "move_resize" => {
                let x = integer(a, "x", -32768, 32767)?;
                let y = integer(a, "y", -32768, 32767)?;
                let w = integer(a, "width", 64, 16384)?;
                let h = integer(a, "height", 64, 16384)?;
                if unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                    )
                } == 0
                {
                    bail!("window move/resize request rejected");
                }
            }
            "click" => {
                foreground(hwnd, a)?;
                let client = rect(hwnd, true)?;
                let mut p = POINT {
                    x: integer(a, "x", 0, i64::from(client.right.saturating_sub(1)))?,
                    y: integer(a, "y", 0, i64::from(client.bottom.saturating_sub(1)))?,
                };
                if unsafe { ClientToScreen(hwnd, &mut p) } == 0 {
                    bail!("client coordinate conversion failed");
                }
                let hit = unsafe { WindowFromPoint(p) };
                if hit.is_null() || unsafe { GetAncestor(hit, GA_ROOT) } != hwnd {
                    bail!("click location is obscured or outside target");
                }
                if unsafe { SetCursorPos(p.x, p.y) } == 0 {
                    bail!("cursor move rejected");
                }
                foreground(hwnd, a)?;
                let hit = unsafe { WindowFromPoint(p) };
                if hit.is_null() || unsafe { GetAncestor(hit, GA_ROOT) } != hwnd {
                    bail!("click target changed; no click sent");
                }
                let mut actual = POINT::default();
                if unsafe { GetCursorPos(&mut actual) } == 0 || actual.x != p.x || actual.y != p.y {
                    bail!("cursor changed; no click sent");
                }
                count = Some(send(&[
                    mouse(MOUSEEVENTF_LEFTDOWN),
                    mouse(MOUSEEVENTF_LEFTUP),
                ])?);
            }
            "type" => {
                let text = a["text"]
                    .as_str()
                    .filter(|s| {
                        !s.is_empty()
                            && s.encode_utf16().count() <= 2048
                            && !s.chars().any(char::is_control)
                    })
                    .context("text must be 1..2048 UTF-16 units without control characters")?;
                foreground(hwnd, a)?;
                let mut events = Vec::with_capacity(text.encode_utf16().count() * 2);
                for u in text.encode_utf16() {
                    events.push(key(0, u, KEYEVENTF_UNICODE));
                    events.push(key(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
                foreground(hwnd, a)?;
                count = Some(send(&events)?);
            }
            "key" => {
                let vk = match a["key"].as_str().unwrap_or("") {
                    "Enter" => VK_RETURN,
                    "Escape" => VK_ESCAPE,
                    "Tab" => VK_TAB,
                    "Backspace" => VK_BACK,
                    "Left" => VK_LEFT,
                    "Right" => VK_RIGHT,
                    "Up" => VK_UP,
                    "Down" => VK_DOWN,
                    _ => {
                        return Err(invalid(
                            "key must be Enter, Escape, Tab, Backspace or an arrow",
                        ));
                    }
                };
                foreground(hwnd, a)?;
                count = Some(send(&[key(vk, 0, 0), key(vk, 0, KEYEVENTF_KEYUP)])?);
            }
            _ => return Err(invalid("unknown desktop action")),
        }
        Ok(
            json!({"enabled":true,"action":action,"accepted":true,"input_events":count,
            "window":row(hwnd).ok(),"verify_with_inspect":true,"not_replay_safe":true}),
        )
    }
}
