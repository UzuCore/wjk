use super::native::{DpiGuard, rect, target};
use crate::tools::visual_output::{MAX_IMAGE_BYTES, MAX_PIXELS};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    io::Read,
    mem::size_of,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND as UiaHwnd,
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
        UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    },
};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
    },
    Storage::Xps::PrintWindow,
    UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
};

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn run(a: &Value, action: &str, check: &dyn Fn() -> Result<()>) -> Result<Vec<u8>> {
    check()?;
    let request = json!({"action":action,"window_token":a["window_token"],
        "max_nodes":a["max_nodes"],"max_depth":a["max_depth"]});
    let timeout = a["timeout_ms"].as_u64().unwrap_or(5000).clamp(250, 10000);
    let limit = if action == "capture" {
        MAX_IMAGE_BYTES
    } else {
        150_000
    };
    let mut child = Guard(
        Command::new(std::env::current_exe()?)
            .arg("--desktop-probe")
            .arg(request.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()?,
    );
    let stdout = child.0.stdout.take().context("helper stdout unavailable")?;
    let reader = std::thread::spawn(move || -> Result<Vec<u8>> {
        let mut data = Vec::new();
        stdout.take((limit + 1) as u64).read_to_end(&mut data)?;
        if data.len() > limit {
            bail!("desktop helper exceeded output budget");
        }
        Ok(data)
    });
    let start = Instant::now();
    let status = loop {
        if let Err(error) = check() {
            drop(child);
            let _ = reader.join();
            return Err(error);
        }
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if start.elapsed().as_millis() >= u128::from(timeout) {
            drop(child);
            let _ = reader.join();
            bail!("desktop probe timed out; helper stopped");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let data = reader
        .join()
        .map_err(|_| anyhow::anyhow!("desktop probe reader failed"))??;
    check()?;
    if !status.success() || data.is_empty() {
        bail!("desktop target could not be inspected/captured");
    }
    target(a)?;
    Ok(data)
}

pub(super) fn child(a: &Value) -> Result<Vec<u8>> {
    let _dpi = DpiGuard::enter();
    let hwnd = target(a)?;
    let bytes = match a["action"].as_str() {
        Some("uia_tree") => serde_json::to_vec(&uia(hwnd, a)?)?,
        Some("capture") => capture(hwnd)?,
        _ => bail!("unknown probe"),
    };
    if target(a)? != hwnd {
        bail!("target changed during probe");
    }
    Ok(bytes)
}

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Tree {
    rows: Vec<Value>,
    max_nodes: usize,
    max_depth: usize,
    truncated: bool,
}
fn cut(value: String, limit: usize) -> String {
    value.chars().take(limit).collect()
}

impl Tree {
    unsafe fn walk(
        &mut self,
        walker: &IUIAutomationTreeWalker,
        element: &IUIAutomationElement,
        parent: Option<usize>,
        depth: usize,
    ) -> Result<()> {
        if self.rows.len() >= self.max_nodes || depth > self.max_depth {
            self.truncated = true;
            return Ok(());
        }
        let kind = unsafe { element.CurrentControlType() }.ok();
        let password = unsafe { element.CurrentIsPassword() }
            .map(|v| v.as_bool())
            .unwrap_or(true);
        let omit_name = password
            || kind.is_none_or(|v| v == UIA_EditControlTypeId || v == UIA_DocumentControlTypeId);
        let name = if omit_name {
            String::new()
        } else {
            cut(
                unsafe { element.CurrentName() }
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                192,
            )
        };
        let bounds=unsafe { element.CurrentBoundingRectangle() }.ok().map(|r|
            json!({"x":r.left,"y":r.top,"width":r.right.saturating_sub(r.left),"height":r.bottom.saturating_sub(r.top)}));
        let index = self.rows.len();
        self.rows.push(json!({"index":index,"parent":parent,"depth":depth,"control_type":kind.map(|v|v.0),
            "name":name,"name_omitted":omit_name,"password":password,
            "automation_id":if password { String::new() } else { cut(unsafe { element.CurrentAutomationId() }.map(|v|v.to_string()).unwrap_or_default(),128) },
            "class":cut(unsafe { element.CurrentClassName() }.map(|v|v.to_string()).unwrap_or_default(),96),
            "enabled":unsafe { element.CurrentIsEnabled() }.ok().map(|v|v.as_bool()),
            "offscreen":unsafe { element.CurrentIsOffscreen() }.ok().map(|v|v.as_bool()),
            "bounds":bounds}));
        // Never read ValuePattern or TextPattern, and do not descend into
        // password/edit subtrees that could expose input contents.
        if password || kind.is_some_and(|v| v == UIA_EditControlTypeId) {
            return Ok(());
        }
        let mut child = unsafe { walker.GetFirstChildElement(element) }.ok();
        while let Some(node) = child {
            if self.rows.len() >= self.max_nodes || depth >= self.max_depth {
                self.truncated = true;
                break;
            }
            unsafe {
                self.walk(walker, &node, Some(index), depth + 1)?;
            }
            child = unsafe { walker.GetNextSiblingElement(&node) }.ok();
        }
        Ok(())
    }
}

fn uia(hwnd: HWND, a: &Value) -> Result<Value> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    let _com = Com;
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    let root = unsafe { automation.ElementFromHandle(UiaHwnd(hwnd))? };
    let walker = unsafe { automation.ControlViewWalker()? };
    let mut tree = Tree {
        rows: Vec::new(),
        max_nodes: a["max_nodes"].as_u64().unwrap_or(64).clamp(1, 128) as usize,
        max_depth: a["max_depth"].as_u64().unwrap_or(6).clamp(1, 10) as usize,
        truncated: false,
    };
    unsafe {
        tree.walk(&walker, &root, None, 0)?;
    }
    Ok(
        json!({"window_token":a["window_token"],"nodes":tree.rows,"truncated":tree.truncated,
        "view":"UIAutomation_ControlView","indices_snapshot_only":true,"values_omitted":true}),
    )
}

struct Bitmap {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_null() && self.previous as isize != -1 {
                SelectObject(self.dc, self.previous);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

fn capture(hwnd: HWND) -> Result<Vec<u8>> {
    if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 {
        bail!("target must be visible and restored for capture");
    }
    let r = rect(hwnd, true)?;
    let (w, h) = (
        r.right.saturating_sub(r.left),
        r.bottom.saturating_sub(r.top),
    );
    if w <= 0 || h <= 0 || w as u64 * h as u64 > MAX_PIXELS {
        bail!("client capture exceeds pixel limit");
    }
    let size = (w as usize) * (h as usize) * 4;
    let dc = unsafe { CreateCompatibleDC(null_mut()) };
    if dc.is_null() {
        bail!("capture DC unavailable");
    }
    let mut owned = Bitmap {
        dc,
        bitmap: null_mut(),
        previous: null_mut(),
    };
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = w;
    info.bmiHeader.biHeight = -h;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    info.bmiHeader.biSizeImage = size as u32;
    let mut bits = null_mut();
    owned.bitmap = unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if owned.bitmap.is_null() || bits.is_null() {
        bail!("capture bitmap unavailable");
    }
    owned.previous = unsafe { SelectObject(dc, owned.bitmap) };
    if owned.previous.is_null() || owned.previous as isize == -1 {
        bail!("capture bitmap selection failed");
    }
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), size) };
    pixels.fill(0);
    // Only ask the selected window to render its client area. Never capture
    // the desktop as a fallback. Some GPU/protected windows return blank.
    if unsafe { PrintWindow(hwnd, dc, 1 | 2) } == 0 {
        bail!("window does not support PrintWindow capture");
    }
    unsafe {
        windows_sys::Win32::Graphics::Gdi::GdiFlush();
    }
    if pixels
        .chunks_exact(4)
        .all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0)
    {
        bail!("window returned a blank capture; no desktop fallback");
    }
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let mut out = Vec::with_capacity(size + 54);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((size + 54) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&(-h).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(pixels);
    Ok(out)
}
