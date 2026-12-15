//! Explicitly enabled Win32 desktop operations. Window tokens identify a
//! live HWND and its process creation time; they are not a sandbox.
use super::Paths;
use crate::tool_error::{ToolErrorKind, user};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub fn call(
    a: &Value,
    enabled: bool,
    paths: &Paths,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    let enabled = cfg!(windows) && enabled;
    let action = a["action"].as_str().unwrap_or("status");
    if action == "status" {
        return Ok(
            json!({"enabled":enabled,"platform":"windows","interactive_desktop_required":true,
                "capabilities":{"uia_tree":cfg!(windows),"window_capture_bmp":cfg!(windows),
                "monitors":cfg!(windows),"wait":cfg!(windows),"scroll":cfg!(windows),"drag":cfg!(windows)}}),
        );
    }
    if !enabled {
        return Err(user(
            ToolErrorKind::InvalidInput,
            "desktop control is disabled; enable it in WebJK extension settings or set WEBJK_ENABLE_DESKTOP_CONTROL=1 before starting the server",
        ));
    }
    #[cfg(windows)]
    return native::call(action, a, paths, check);
    #[cfg(not(windows))]
    bail!("desktop control requires Windows")
}

/// Read-only helper entry point. A misbehaving UIA provider or PrintWindow
/// target can block inside Windows; the server invokes this in a killable
/// child with a strict output/time budget. The helper cannot publish files.
pub fn maybe_run_helper() -> bool {
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new("--desktop-probe")) {
            return false;
        }
        let result = (|| -> Result<()> {
            use std::io::Write;
            let raw = args.next().context("missing helper request")?;
            if args.next().is_some() || raw.len() > 2048 {
                bail!("invalid helper request");
            }
            let a: Value = serde_json::from_str(raw.to_str().context("invalid helper request")?)?;
            let bytes = probe::child(&a)?;
            std::io::stdout().lock().write_all(&bytes)?;
            Ok(())
        })();
        if result.is_err() {
            std::process::exit(2);
        }
        return true;
    }
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
#[path = "desktop/probe.rs"]
mod probe;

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
        Graphics::Gdi::{
            ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
        },
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    };
    static LANE: OnceLock<parking_lot::Mutex<()>> = OnceLock::new();
    pub(super) struct DpiGuard(DPI_AWARENESS_CONTEXT);
    impl DpiGuard {
        pub(super) fn enter() -> Self {
            Self(unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            })
        }
        fn physical(&self) -> bool {
            !self.0.is_null()
        }
    }
    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if self.physical() {
                unsafe {
                    SetThreadDpiAwarenessContext(self.0);
                }
            }
        }
    }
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
    fn parse_target(a: &Value) -> Result<(HWND, u32, u64)> {
        let value = a["window_token"]
            .as_str()
            .filter(|s| s.len() <= 80)
            .context("window_token from list or inspect is required")?;
        let mut parts = value.split(':');
        let hwnd = usize::from_str_radix(parts.next().context("missing HWND")?, 16)? as HWND;
        let pid = parts.next().context("missing PID")?.parse::<u32>()?;
        let started = u64::from_str_radix(parts.next().context("missing creation time")?, 16)?;
        if parts.next().is_some() || hwnd.is_null() || pid == 0 || started == 0 {
            return Err(invalid("invalid window token"));
        }
        Ok((hwnd, pid, started))
    }
    pub(super) fn target(a: &Value) -> Result<HWND> {
        let (hwnd, pid, started) = parse_target(a)?;
        if identity(hwnd)? != (pid, started) {
            return Err(invalid("window identity changed; list again"));
        }
        Ok(hwnd)
    }
    pub(super) fn rect(hwnd: HWND, client: bool) -> Result<RECT> {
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
        let mut origin = POINT::default();
        let origin = if unsafe { ClientToScreen(hwnd, &mut origin) } != 0 {
            json!({"x":origin.x,"y":origin.y})
        } else {
            Value::Null
        };
        if identity(hwnd)? != (pid, started) {
            bail!("window changed during inspection");
        }
        Ok(
            json!({"window_token":token(hwnd,pid,started),"pid":pid,"title":String::from_utf16_lossy(&title[..n.min(title.len())]),
            "class":String::from_utf16_lossy(&class[..c.min(class.len())]),"rect":rect_json(r),"client_rect":rect_json(client),
            "visible":unsafe{IsWindowVisible(hwnd)}!=0,"minimized":unsafe{IsIconic(hwnd)}!=0,
            "maximized":unsafe{IsZoomed(hwnd)}!=0,"dpi":unsafe{GetDpiForWindow(hwnd)},
            "client_origin":origin,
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
        for key in [
            VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_LBUTTON, VK_RBUTTON, VK_MBUTTON,
        ] {
            if unsafe { GetAsyncKeyState(key as i32) } < 0 {
                return Err(invalid(
                    "modifier key or mouse button is currently held; input refused",
                ));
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
            // If Windows accepted part of a mouse gesture, release any button
            // that we may have injected before reporting uncertain results.
            let mut held = 0u32;
            for input in &inputs[..written.min(inputs.len())] {
                if input.r#type == INPUT_MOUSE {
                    let flags = unsafe { input.Anonymous.mi.dwFlags };
                    for (down, up) in [
                        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                        (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                    ] {
                        if flags & down != 0 {
                            held |= up;
                        }
                        if flags & up != 0 {
                            held &= !up;
                        }
                    }
                }
            }
            if held != 0 {
                let release = mouse(held);
                unsafe {
                    SendInput(1, &release, size_of::<INPUT>() as i32);
                }
            }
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
    fn point(hwnd: HWND, a: &Value, x: &str, y: &str) -> Result<POINT> {
        let client = rect(hwnd, true)?;
        let mut p = POINT {
            x: integer(a, x, 0, i64::from(client.right.saturating_sub(1)))?,
            y: integer(a, y, 0, i64::from(client.bottom.saturating_sub(1)))?,
        };
        if unsafe { ClientToScreen(hwnd, &mut p) } == 0 {
            bail!("client coordinate conversion failed");
        }
        hit(hwnd, p)?;
        Ok(p)
    }
    fn hit(hwnd: HWND, p: POINT) -> Result<()> {
        let hit = unsafe { WindowFromPoint(p) };
        if hit.is_null() || unsafe { GetAncestor(hit, GA_ROOT) } != hwnd {
            bail!("point is obscured or outside target");
        }
        Ok(())
    }
    fn place(hwnd: HWND, a: &Value, p: POINT) -> Result<()> {
        foreground(hwnd, a)?;
        hit(hwnd, p)?;
        if unsafe { SetCursorPos(p.x, p.y) } == 0 {
            bail!("cursor move rejected");
        }
        foreground(hwnd, a)?;
        hit(hwnd, p)?;
        let mut actual = POINT::default();
        if unsafe { GetCursorPos(&mut actual) } == 0 || actual.x != p.x || actual.y != p.y {
            bail!("cursor changed; no click sent");
        }
        Ok(())
    }
    fn absolute_mouse(p: POINT) -> Result<INPUT> {
        let (x, y, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let normalized = |v: i32, origin: i32, size: i32| -> Result<i32> {
            let offset = i64::from(v) - i64::from(origin);
            if size <= 0 || offset < 0 || offset >= i64::from(size) {
                bail!("point outside virtual desktop");
            }
            Ok(((offset * 65536 + 32768) / i64::from(size)).clamp(0, 65535) as i32)
        };
        let mut event = mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
        event.Anonymous.mi.dx = normalized(p.x, x, w)?;
        event.Anonymous.mi.dy = normalized(p.y, y, h)?;
        Ok(event)
    }
    unsafe extern "system" fn monitor(
        h: HMONITOR,
        _: HDC,
        _: *mut RECT,
        param: LPARAM,
    ) -> windows_sys::core::BOOL {
        let rows = unsafe { &mut *(param as *mut Vec<Value>) };
        if rows.len() >= 64 {
            return 0;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(h, &mut info.monitorInfo) } != 0 {
            let end = info
                .szDevice
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(info.szDevice.len());
            rows.push(json!({"device":String::from_utf16_lossy(&info.szDevice[..end]),
                "rect":rect_json(info.monitorInfo.rcMonitor),"work_area":rect_json(info.monitorInfo.rcWork),
                "primary":info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0}));
        }
        1
    }
    fn monitors(physical: bool) -> Result<Value> {
        let mut rows = Vec::new();
        let ok = unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(monitor),
                (&mut rows as *mut Vec<Value>) as LPARAM,
            )
        };
        if ok == 0 && rows.len() < 64 {
            bail!("monitor enumeration failed");
        }
        Ok(
            json!({"monitors":rows,"truncated":rows.len()>=64,"coordinate_space":if physical {"physical_pixels"} else {"caller_dpi_context"}}),
        )
    }
    fn wait_window(a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
        let condition = a["condition"].as_str().context("condition required")?;
        if !matches!(
            condition,
            "visible"
                | "foreground"
                | "minimized"
                | "restored"
                | "maximized"
                | "title_contains"
                | "closed"
        ) {
            bail!("unknown window wait condition");
        }
        let (hwnd, pid, started) = parse_target(a)?;
        if condition != "closed" {
            target(a)?;
        }
        let needle = if condition == "title_contains" {
            Some(
                a["title_contains"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                    .context("title_contains required")?,
            )
        } else {
            None
        };
        let timeout = a["timeout_ms"].as_u64().unwrap_or(3000).clamp(100, 10000);
        let start = std::time::Instant::now();
        loop {
            check()?;
            if unsafe { IsWindow(hwnd) } == 0 {
                return Ok(
                    json!({"matched":condition=="closed","closed":true,"elapsed_ms":start.elapsed().as_millis()}),
                );
            }
            // A window may disappear between IsWindow, GetAncestor and
            // GetWindowThreadProcessId. For a close wait, a confirmed
            // missing/reused HWND is success, while transient identity
            // failure is retried rather than treated as proof of closure.
            if condition == "closed" {
                match identity(hwnd) {
                    Ok(actual) if actual != (pid, started) => {
                        return Ok(
                            json!({"matched":true,"closed":true,"elapsed_ms":start.elapsed().as_millis()}),
                        );
                    }
                    Err(_) if unsafe { IsWindow(hwnd) } == 0 => {
                        return Ok(
                            json!({"matched":true,"closed":true,"elapsed_ms":start.elapsed().as_millis()}),
                        );
                    }
                    _ => {}
                }
                if start.elapsed().as_millis() >= u128::from(timeout) {
                    return Ok(
                        json!({"matched":false,"timed_out":true,"closed":false,"elapsed_ms":start.elapsed().as_millis()}),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(75));
                continue;
            }
            let current = match target(a).and_then(|_| row(hwnd)) {
                Ok(row) => row,
                Err(_) if unsafe { IsWindow(hwnd) } == 0 => {
                    return Ok(
                        json!({"matched":false,"closed":true,"elapsed_ms":start.elapsed().as_millis()}),
                    );
                }
                Err(e) => return Err(e),
            };
            let matched = match condition {
                "visible" => current["visible"] == true && current["minimized"] == false,
                "foreground" => current["foreground"] == true,
                "minimized" => current["minimized"] == true,
                "restored" => {
                    current["visible"] == true
                        && current["minimized"] == false
                        && current["maximized"] == false
                }
                "maximized" => current["maximized"] == true,
                "title_contains" => current["title"]
                    .as_str()
                    .is_some_and(|s| s.contains(needle.unwrap_or(""))),
                _ => false,
            };
            if matched || start.elapsed().as_millis() >= u128::from(timeout) {
                return Ok(
                    json!({"matched":matched,"timed_out":!matched,"elapsed_ms":start.elapsed().as_millis(),"window":current}),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(75));
        }
    }
    pub(super) fn call(
        action: &str,
        a: &Value,
        paths: &Paths,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let dpi = DpiGuard::enter();
        check()?;
        if action == "monitors" {
            return monitors(dpi.physical());
        }
        if action == "active" {
            let hwnd = unsafe { GetForegroundWindow() };
            return Ok(json!({"window": if hwnd.is_null() { Value::Null } else { row(hwnd)? }}));
        }
        if action == "wait" {
            return wait_window(a, check);
        }
        let lane = LANE.get_or_init(Default::default);
        let _lane = loop {
            check()?;
            if let Some(guard) = lane.try_lock_for(std::time::Duration::from_millis(75)) {
                break guard;
            }
        };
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
        if action == "uia_tree" {
            let bytes = probe::run(a, action, check)?;
            return Ok(serde_json::from_slice(&bytes)?);
        }
        if action == "capture" {
            let output = super::super::visual_output::Target::prepare(paths, a, "bmp")?;
            let bytes = probe::run(a, action, check)?;
            let (w, h) = super::super::visual_output::bmp_dimensions(&bytes)?;
            let mut result = output.publish(paths, &bytes, "bmp", w, h, check)?;
            result["window_token"] = a["window_token"].clone();
            result["capture_method"] = json!("PrintWindow_client");
            return Ok(result);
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
            "minimize" | "restore" | "maximize" => {
                let command = match action {
                    "minimize" => SW_MINIMIZE,
                    "maximize" => SW_MAXIMIZE,
                    _ => SW_RESTORE,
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
            "click" | "mouse_move" | "scroll" | "drag" => {
                foreground(hwnd, a)?;
                let p = point(hwnd, a, "x", "y")?;
                let mut events = Vec::new();
                match action {
                    "click" => {
                        let (down, up) = match a["button"].as_str().unwrap_or("left") {
                            "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                            _ => bail!("invalid mouse button"),
                        };
                        let clicks = a["click_count"].as_u64().unwrap_or(1);
                        if !(1..=2).contains(&clicks) {
                            bail!("click_count must be 1 or 2");
                        }
                        for _ in 0..clicks {
                            events.push(mouse(down));
                            events.push(mouse(up));
                        }
                    }
                    "scroll" => {
                        let delta = integer(a, "notches", -10, 10)?;
                        if delta == 0 {
                            bail!("scroll notches must be nonzero");
                        }
                        let flag = match a["axis"].as_str().unwrap_or("vertical") {
                            "vertical" => MOUSEEVENTF_WHEEL,
                            "horizontal" => MOUSEEVENTF_HWHEEL,
                            _ => bail!("unknown scroll axis"),
                        };
                        let mut event = mouse(flag);
                        event.Anonymous.mi.mouseData = (delta * 120) as u32;
                        events.push(event);
                    }
                    "drag" => {
                        if !dpi.physical() {
                            bail!("drag requires physical per-monitor coordinate context");
                        }
                        let end = point(hwnd, a, "end_x", "end_y")?;
                        events.push(mouse(MOUSEEVENTF_LEFTDOWN));
                        for step in 1..=16 {
                            let at = POINT {
                                x: p.x + (end.x - p.x) * step / 16,
                                y: p.y + (end.y - p.y) * step / 16,
                            };
                            hit(hwnd, at)?;
                            events.push(absolute_mouse(at)?);
                        }
                        events.push(mouse(MOUSEEVENTF_LEFTUP));
                    }
                    _ => {}
                }
                check()?;
                place(hwnd, a, p)?;
                check()?;
                if !events.is_empty() {
                    count = Some(send(&events)?);
                }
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
