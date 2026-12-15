//! Explicit opt-in desktop clipboard, limited registry, local notifications,
//! and read-only process inventory. Never terminates unmanaged processes.
use super::{Paths, visual_output::Target};
use crate::{AppState, storage::sha256};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub fn call(state: &AppState, a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    let action = a["action"].as_str().context("system action required")?;
    if action == "status" {
        let mut row = json!({"enabled":state.system_control_enabled,"clipboard_text":true,
        "registry_scope":"HKCU\\Software\\WebJK\\Automation","process_inventory":true,"notifications":"local_UI","unmanaged_process_stop":false});
        #[cfg(windows)]
        if state.system_control_enabled {
            row["window_station"] = json!(native::station_name().ok());
        }
        return Ok(row);
    }
    if !state.system_control_enabled || !cfg!(windows) {
        bail!("system control is disabled; enable it explicitly in extension settings");
    }
    check()?;
    if action == "notify" {
        if a["confirm"] != true {
            bail!("notification requires confirm=true");
        }
        let title = text(a, "title", 100)?;
        let message = text(a, "text", 400)?;
        // No external network delivery. Only local UI diagnostic event.
        state
            .diagnostics
            .record("info", "user_notice", title, message);
        return Ok(json!({"queued":true,"delivery":"local_UI","display_not_guaranteed":true}));
    }
    #[cfg(windows)]
    return native::call(&state.paths, a, action, check);
    #[cfg(not(windows))]
    bail!("Windows system control unavailable")
}
fn text<'a>(a: &'a Value, k: &str, max: usize) -> Result<&'a str> {
    a[k].as_str()
        .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control))
        .with_context(|| format!("invalid {k}"))
}
fn expect(a: &Value, actual: Option<&str>) -> Result<()> {
    let value = a
        .get("expected_sha256")
        .context("expected_sha256 must be explicit: null for missing")?;
    if value.is_null() && actual.is_none()
        || value
            .as_str()
            .is_some_and(|s| actual.is_some_and(|h| s.eq_ignore_ascii_case(h)))
    {
        Ok(())
    } else {
        bail!("current value changed; inspect again")
    }
}

pub(super) fn clipboard_probe(bytes: &[u8]) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        let args: Value = serde_json::from_slice(bytes)?;
        let action = args["action"]
            .as_str()
            .context("clipboard action required")?;
        if !matches!(action, "clipboard_read" | "clipboard_write") {
            bail!("invalid clipboard action");
        }
        let station = native::station_name()?;
        if args["expected_window_station"]
            .as_str()
            .is_some_and(|v| v != station)
        {
            bail!("clipboard station changed");
        }
        let mut row = native::clipboard_call(&args, action, &|| Ok(()))?;
        row["window_station"] = json!(station);
        return Ok(serde_json::to_vec(&row)?);
    }
    #[cfg(not(windows))]
    bail!("Windows clipboard unavailable")
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        mem::size_of,
        os::windows::io::{FromRawHandle, OwnedHandle},
        ptr::{null, null_mut},
        sync::OnceLock,
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, FILETIME, GlobalFree, HGLOBAL, HWND,
            INVALID_HANDLE_VALUE,
        },
        System::{
            DataExchange::*,
            Diagnostics::ToolHelp::*,
            Memory::*,
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Registry::*,
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    };
    const CF_UNICODETEXT: u32 = 13;
    const MAX_TEXT: usize = 65536;
    static LANE: OnceLock<parking_lot::Mutex<()>> = OnceLock::new();
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    pub(super) fn station_name() -> Result<String> {
        use windows_sys::Win32::System::StationsAndDesktops::{
            GetProcessWindowStation, GetUserObjectInformationW, UOI_NAME,
        };
        let h = unsafe { GetProcessWindowStation() };
        let mut data = [0u16; 256];
        let mut size = 0;
        if h.is_null()
            || unsafe {
                GetUserObjectInformationW(
                    h,
                    UOI_NAME,
                    data.as_mut_ptr().cast(),
                    (data.len() * 2) as u32,
                    &mut size,
                )
            } == 0
        {
            bail!("window station unavailable");
        }
        let end = data
            .iter()
            .position(|v| *v == 0)
            .context("invalid station name")?;
        Ok(String::from_utf16(&data[..end])?)
    }
    fn clean_utf16(s: &[u16]) -> Result<String> {
        let end = s
            .iter()
            .position(|x| *x == 0)
            .context("unterminated Unicode text")?;
        if s[end + 1..].iter().any(|v| *v != 0) {
            bail!("ambiguous Unicode text");
        }
        Ok(String::from_utf16(&s[..end])?)
    }
    struct Clip(HWND);
    impl Drop for Clip {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
                DestroyWindow(self.0);
            }
        }
    }
    fn clipboard() -> Result<Clip> {
        let class = wide("STATIC");
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if hwnd.is_null() {
            bail!("clipboard owner window unavailable");
        }
        if unsafe { OpenClipboard(hwnd) } == 0 {
            unsafe {
                DestroyWindow(hwnd);
            };
            bail!("clipboard busy; no changes made");
        }
        Ok(Clip(hwnd))
    }
    fn clip_text() -> Result<Option<String>> {
        if unsafe { CountClipboardFormats() } == 0 {
            return Ok(None);
        }
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
            bail!("clipboard is not plain Unicode text");
        }
        let h = unsafe { GetClipboardData(CF_UNICODETEXT) } as HGLOBAL;
        if h.is_null() {
            bail!("clipboard text unavailable");
        }
        let size = unsafe { GlobalSize(h) };
        if size == 0 || size > MAX_TEXT || size % 2 != 0 {
            bail!("clipboard text exceeds limit");
        }
        let ptr = unsafe { GlobalLock(h) };
        if ptr.is_null() {
            bail!("clipboard text lock failed");
        }
        let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), size / 2) };
        // GlobalSize can include padding; copy only through the terminator.
        let result = data
            .iter()
            .position(|v| *v == 0)
            .context("unterminated Unicode text")
            .and_then(|end| Ok(String::from_utf16(&data[..end])?));
        unsafe {
            GlobalUnlock(h);
        }
        Ok(Some(result?))
    }
    fn clip_write(value: &str) -> Result<()> {
        let utf = wide(value);
        let n = utf.len() * 2;
        if n > MAX_TEXT {
            bail!("clipboard text exceeds limit");
        }
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, n) };
        if memory.is_null() {
            bail!("clipboard allocation failed");
        }
        let ptr = unsafe { GlobalLock(memory) };
        if ptr.is_null() {
            unsafe {
                GlobalFree(memory);
            };
            bail!("clipboard allocation lock failed");
        }
        unsafe {
            std::ptr::copy_nonoverlapping(utf.as_ptr(), ptr.cast::<u16>(), utf.len());
            GlobalUnlock(memory);
        }
        if unsafe { EmptyClipboard() } == 0 {
            unsafe {
                GlobalFree(memory);
            };
            bail!("clipboard empty failed");
        }
        if unsafe { SetClipboardData(CF_UNICODETEXT, memory) }.is_null() {
            unsafe {
                GlobalFree(memory);
            };
            bail!("clipboard publication failed after emptying; do not blindly retry");
        }
        Ok(())
    }
    pub(super) fn clipboard_call(
        a: &Value,
        action: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        if a["confirm"] != true {
            bail!("clipboard access requires confirm=true for the requested text");
        }
        let _clip = clipboard()?;
        let old = clip_text()?;
        let hash = old.as_ref().map(|s| sha256(s.as_bytes()));
        if action == "clipboard_read" {
            return Ok(json!({"text":old,"sha256":hash,"plain_text_only":true}));
        }
        expect(a, hash.as_deref())?;
        // Do not discard HTML, bitmap or arbitrary application formats.
        let mut f = 0;
        loop {
            f = unsafe { EnumClipboardFormats(f) };
            if f == 0 {
                break;
            }
            if !matches!(f, 1 | 7 | 13 | 16) {
                bail!("clipboard has non-text formats; original preserved");
            }
        }
        let value = a["text"]
            .as_str()
            .filter(|s| !s.contains('\0') && s.encode_utf16().count() * 2 + 2 <= MAX_TEXT)
            .context("invalid Unicode text")?;
        check()?;
        clip_write(value)?;
        Ok(
            json!({"written":true,"sha256":sha256(value.as_bytes()),"replaced_existing":old.is_some()}),
        )
    }
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    fn names(a: &Value) -> Result<(String, String)> {
        let sub = text(a, "registry_key", 96)?;
        let name = text(a, "value_name", 64)?;
        let valid = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if !sub.split('\\').all(valid) || !valid(name) {
            bail!("registry key/name must be ordinary application-scoped identifiers");
        }
        Ok((format!("Software\\WebJK\\Automation\\{sub}"), name.into()))
    }
    fn open(path: &str, create: bool) -> Result<Option<Key>> {
        let path = wide(path);
        let mut key = null_mut();
        let status = if create {
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    null(),
                    &mut key,
                    null_mut(),
                )
            }
        } else {
            unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    KEY_QUERY_VALUE,
                    &mut key,
                )
            }
        };
        if !create && status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            bail!("registry key access failed ({status})");
        }
        Ok(Some(Key(key)))
    }
    fn read(key: Option<&Key>, name: &str) -> Result<Option<Value>> {
        let Some(key) = key else {
            return Ok(None);
        };
        let name = wide(name);
        let mut kind = 0;
        let mut size = 0;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                null(),
                &mut kind,
                null_mut(),
                &mut size,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS || size > 8192 || !matches!(kind, REG_SZ | REG_DWORD) {
            bail!("unsupported registry value or size");
        }
        let mut raw = vec![0u8; size as usize];
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                null(),
                &mut kind,
                raw.as_mut_ptr(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS || size as usize > raw.len() {
            bail!("registry value changed while reading");
        }
        raw.truncate(size as usize);
        let value = match kind {
            REG_DWORD if raw.len() == 4 => {
                json!({"kind":"dword","value":u32::from_le_bytes(raw.try_into().unwrap())})
            }
            REG_SZ if !raw.is_empty() && raw.len() % 2 == 0 => {
                let utf = raw
                    .chunks_exact(2)
                    .map(|v| u16::from_le_bytes([v[0], v[1]]))
                    .collect::<Vec<_>>();
                json!({"kind":"string","value":clean_utf16(&utf)?})
            }
            _ => bail!("unsupported registry value"),
        };
        Ok(Some(value))
    }
    fn registry_hash(v: &Value) -> String {
        sha256(v.to_string().as_bytes())
    }
    fn registry(
        paths: &Paths,
        a: &Value,
        action: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        if a["confirm"] != true {
            bail!("registry access requires confirm=true");
        }
        let (path, name) = names(a)?;
        let key = open(&path, false)?;
        let old = read(key.as_ref(), &name)?;
        let hash = old.as_ref().map(registry_hash);
        if action == "registry_read" {
            return Ok(
                json!({"key":format!("HKCU\\{path}"),"name":name,"entry":old,"sha256":hash}),
            );
        }
        expect(a, hash.as_deref())?;
        let (kind, raw) = match a["value_kind"].as_str() {
            Some("string") => {
                let value = a["value"]
                    .as_str()
                    .filter(|v| v.len() <= 2048 && !v.contains('\0'))
                    .context("invalid registry string")?;
                (
                    REG_SZ,
                    wide(value)
                        .iter()
                        .flat_map(|u| u.to_le_bytes())
                        .collect::<Vec<_>>(),
                )
            }
            Some("dword") => {
                let value = a["value"]
                    .as_u64()
                    .filter(|v| *v <= u32::MAX as u64)
                    .context("invalid DWORD")?;
                (REG_DWORD, (value as u32).to_le_bytes().to_vec())
            }
            _ => bail!("registry writes support string and DWORD only"),
        };
        let target = Target::prepare(paths, a, "json")?;
        let backup = serde_json::to_vec_pretty(
            &json!({"scope":"HKCU","key":path,"value_name":name,"previous":old,"previous_sha256":hash,"not_automatic_restore":true}),
        )?;
        let backup_row = target.publish_bytes(paths, &backup, "json", 16384, check)?;
        check()?;
        if read(open(&path, false)?.as_ref(), &name)? != old {
            bail!("registry value changed after backup; no write performed");
        }
        let key = open(&path, true)?.context("registry key creation failed")?;
        if read(Some(&key), &name)? != old {
            bail!("registry value changed before write");
        }
        let value_name = wide(&name);
        check()?;
        let status = unsafe {
            RegSetValueExW(
                key.0,
                value_name.as_ptr(),
                0,
                kind,
                raw.as_ptr(),
                raw.len() as u32,
            )
        };
        if status != ERROR_SUCCESS {
            bail!("registry set failed ({status}); backup preserved");
        }
        let actual =
            read(Some(&key), &name)?.context("registry readback failed; backup preserved")?;
        let expected = json!({"kind":a["value_kind"],"value":a["value"]});
        if actual != expected {
            bail!("registry readback mismatch; backup preserved");
        }
        Ok(
            json!({"written":true,"sha256":registry_hash(&actual),"backup":backup_row,"scope":"application_only"}),
        )
    }
    fn processes(a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
        let wanted = a["pid"]
            .as_u64()
            .filter(|v| *v > 0 && *v <= u32::MAX as u64)
            .map(|v| v as u32);
        let prefix = a["name_prefix"].as_str().unwrap_or("").to_ascii_lowercase();
        if prefix.len() > 128 {
            bail!("process prefix too long");
        }
        let cap = a["max_processes"].as_u64().unwrap_or(80).clamp(1, 256) as usize;
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            bail!("process snapshot failed");
        }
        let _guard = unsafe { OwnedHandle::from_raw_handle(snapshot as _) };
        let mut e = PROCESSENTRY32W::default();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snapshot, &mut e) } != 0;
        let mut rows = Vec::new();
        let mut truncated = false;
        while ok {
            check()?;
            let end = e
                .szExeFile
                .iter()
                .position(|x| *x == 0)
                .unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..end]);
            if wanted.is_none_or(|p| p == e.th32ProcessID)
                && name.to_ascii_lowercase().starts_with(&prefix)
            {
                if rows.len() >= cap {
                    truncated = true;
                    break;
                }
                let mut row = json!({"pid":e.th32ProcessID,"parent_pid":e.th32ParentProcessID,"name":name,"threads":e.cntThreads,"working_set_bytes":null,"cpu_time_ms":null});
                let h =
                    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, e.th32ProcessID) };
                if !h.is_null() {
                    let _handle = unsafe { OwnedHandle::from_raw_handle(h as _) };
                    let mut memory = PROCESS_MEMORY_COUNTERS::default();
                    memory.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                    if unsafe { GetProcessMemoryInfo(h, &mut memory, memory.cb) } != 0 {
                        row["working_set_bytes"] = json!(memory.WorkingSetSize);
                    }
                    let (mut c, mut x, mut k, mut u) = (
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                    );
                    let ticks = |t: FILETIME| {
                        (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
                    };
                    if unsafe { GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u) } != 0 {
                        row["cpu_time_ms"] = json!((ticks(k).saturating_add(ticks(u))) / 10000);
                        row["creation_ticks"] = json!(ticks(c).to_string());
                    }
                }
                rows.push(row);
            }
            ok = unsafe { Process32NextW(snapshot, &mut e) } != 0;
        }
        rows.sort_by_key(|v| v["pid"].as_u64().unwrap_or(0));
        Ok(
            json!({"processes":rows,"truncated":truncated,"read_only":true,"unmanaged_stop":false,"command_lines_omitted":true}),
        )
    }
    pub(super) fn call(
        paths: &Paths,
        a: &Value,
        action: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        if action == "processes" {
            return processes(a, check);
        }
        let lane = LANE.get_or_init(Default::default);
        let _guard = loop {
            check()?;
            if let Some(g) = lane.try_lock_for(std::time::Duration::from_millis(75)) {
                break g;
            }
        };
        match action {
            "clipboard_read" | "clipboard_write" => {
                if a["confirm"] != true {
                    bail!("clipboard access requires confirm=true");
                }
                let payload = serde_json::to_vec(a)?;
                if payload.len() > 150000 {
                    bail!("clipboard request exceeds limit");
                }
                let bytes = super::super::document_operations::codec::run(
                    &json!({"action":"clipboard"}),
                    vec![payload],
                    check,
                )?;
                Ok(serde_json::from_slice(&bytes)?)
            }
            "registry_read" | "registry_set" => registry(paths, a, action, check),
            _ => bail!("unknown system action"),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_value_expectation() {
        assert!(expect(&json!({}), None).is_err());
        assert!(expect(&json!({"expected_sha256":null}), None).is_ok());
        assert!(expect(&json!({"expected_sha256":null}), Some("aaa")).is_err());
        assert!(expect(&json!({"expected_sha256":"AAA"}), Some("aaa")).is_ok());
    }
}
