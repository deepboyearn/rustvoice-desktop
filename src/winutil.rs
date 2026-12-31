//! Small Win32 helpers shared by the inserter, tray, overlay and app.

#![cfg(target_os = "windows")]

use std::ffi::c_void;
use windows_sys::Win32::Foundation::{
    GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetMonitorInfoW, MonitorFromPoint, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_SET_VALUE,
    REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_V,
    KEYBD_EVENT_FLAGS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
    HICON, ICONINFO,
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Work area (monitor rect minus taskbar) of the monitor under the mouse cursor,
/// in physical pixels: (left, top, right, bottom).
pub fn active_monitor_work_area() -> (i32, i32, i32, i32) {
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
            let r: RECT = info.rcWork;
            return (r.left, r.top, r.right, r.bottom);
        }
    }
    (0, 0, 1920, 1040)
}

// ---------------------------------------------------------------------------
// Single instance
// ---------------------------------------------------------------------------
pub struct InstanceLock(HANDLE);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Returns Some(lock) when this is the only S2T instance, None otherwise.
pub fn acquire_single_instance() -> Option<InstanceLock> {
    let name = wide("Local\\S2T_VoiceDictation_SingleInstance");
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            return Some(InstanceLock(handle));
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            windows_sys::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(InstanceLock(handle))
    }
}

// ---------------------------------------------------------------------------
// Startup registry entry (HKCU\Software\Microsoft\Windows\CurrentVersion\Run)
// ---------------------------------------------------------------------------
pub fn set_launch_at_startup(enabled: bool, command: &str) -> Result<(), String> {
    let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value = wide("S2T");
    unsafe {
        let mut key = std::ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key);
        if rc != 0 {
            return Err(format!("RegOpenKeyExW failed ({rc})"));
        }
        let result = if enabled {
            let data = wide(command);
            let bytes = (data.len() * 2) as u32;
            let rc = RegSetValueExW(
                key,
                value.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                bytes,
            );
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed ({rc})"))
            }
        } else {
            let rc = RegDeleteValueW(key, value.as_ptr());
            if rc == 0 || rc == 2 {
                Ok(())
            } else {
                Err(format!("RegDeleteValueW failed ({rc})"))
            }
        };
        RegCloseKey(key);
        result
    }
}

pub fn startup_command() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("s2t.exe"));
    format!("\"{}\"", exe.display())
}

// ---------------------------------------------------------------------------
// Elevation check (UIPI): target app runs as admin while we do not
// ---------------------------------------------------------------------------
fn token_elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut size: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        windows_sys::Win32::Foundation::CloseHandle(token);
        if ok != 0 {
            Some(elevation.TokenIsElevated != 0)
        } else {
            None
        }
    }
}

pub fn foreground_is_elevated() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return false;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let fg_elevated = token_elevated(process);
        windows_sys::Win32::Foundation::CloseHandle(process);
        let Some(true) = fg_elevated else {
            return false;
        };
        let own = token_elevated(GetCurrentProcess());
        !matches!(own, Some(true))
    }
}

// ---------------------------------------------------------------------------
// Clipboard helpers
// ---------------------------------------------------------------------------
fn global_bytes(handle: HGLOBAL) -> Option<Vec<u8>> {
    unsafe {
        let size = GlobalSize(handle);
        if size == 0 {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let data = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle);
        Some(data)
    }
}

fn alloc_global(data: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len().max(1));
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle) as *mut u8;
        if ptr.is_null() {
            GlobalFree(handle);
            return None;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        GlobalUnlock(handle);
        Some(handle)
    }
}

fn open_clipboard_retry() -> bool {
    for _ in 0..20 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

/// Formats whose data is a GDI/other handle rather than an HGLOBAL block.
fn is_global_format(fmt: u32) -> bool {
    // Bitmap, metafile, palette, drop handle, owner-display, GDIOBJ and private GDI formats hold handles, not HGLOBAL blocks.
    !matches!(fmt, 2 | 3 | 9 | 14 | 0x80..=0x8F | 0x0300..=0x03FF)
}

/// Snapshot every HGLOBAL clipboard format -> (format, bytes).
pub fn clipboard_snapshot() -> Option<Vec<(u32, Vec<u8>)>> {
    if !open_clipboard_retry() {
        return None;
    }
    let mut result = Vec::new();
    unsafe {
        let mut fmt = EnumClipboardFormats(0);
        while fmt != 0 {
            if is_global_format(fmt) {
                let handle = GetClipboardData(fmt) as HGLOBAL;
                if !handle.is_null() {
                    if let Some(bytes) = global_bytes(handle) {
                        result.push((fmt, bytes));
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }
        CloseClipboard();
    }
    Some(result)
}

pub fn clipboard_get_text() -> Option<String> {
    if !open_clipboard_retry() {
        return None;
    }
    let text = unsafe {
        let handle = GetClipboardData(13 /* CF_UNICODETEXT */) as HGLOBAL;
        if handle.is_null() {
            None
        } else {
            let size = GlobalSize(handle);
            let ptr = GlobalLock(handle) as *const u16;
            let mut out = None;
            if !ptr.is_null() {
                let units = std::slice::from_raw_parts(ptr, size / 2);
                let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                out = Some(String::from_utf16_lossy(&units[..end]));
                GlobalUnlock(handle);
            }
            out
        }
    };
    unsafe { CloseClipboard() };
    text
}

pub fn clipboard_set_text(text: &str) -> bool {
    let with_null: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let raw = unsafe { std::slice::from_raw_parts(with_null.as_ptr() as *const u8, with_null.len() * 2) };
    if !open_clipboard_retry() {
        return false;
    }
    unsafe {
        EmptyClipboard();
        let handle = match alloc_global(raw) {
            Some(h) => h,
            None => {
                CloseClipboard();
                return false;
            }
        };
        let ok = !SetClipboardData(13, handle as HANDLE).is_null();
        if !ok {
            GlobalFree(handle);
        }
        CloseClipboard();
        ok
    }
}

pub fn clipboard_restore(snapshot: &[(u32, Vec<u8>)]) -> bool {
    if !open_clipboard_retry() {
        return false;
    }
    let mut ok = false;
    unsafe {
        EmptyClipboard();
        for (fmt, data) in snapshot {
            if let Some(handle) = alloc_global(data) {
                if SetClipboardData(*fmt, handle as HANDLE).is_null() {
                    GlobalFree(handle);
                } else {
                    ok = true;
                }
            }
        }
        CloseClipboard();
    }
    ok
}

pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

// ---------------------------------------------------------------------------
// Synthetic Ctrl+V
// ---------------------------------------------------------------------------
fn key_event(vk: u16, key_up: bool) -> INPUT {
    let flags: KEYBD_EVENT_FLAGS = if key_up { KEYEVENTF_KEYUP } else { 0 };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn send_ctrl_v() -> bool {
    let events = [
        key_event(VK_CONTROL, false),
        key_event(VK_V, false),
        key_event(VK_V, true),
        key_event(VK_CONTROL, true),
    ];
    let sent = unsafe { SendInput(events.len() as u32, events.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    sent == events.len() as u32
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------
/// Build an HICON from straight-alpha RGBA pixels (size x size).
pub fn hicon_from_rgba(rgba: &[u8], size: usize) -> HICON {
    if rgba.len() < size * size * 4 {
        return std::ptr::null_mut();
    }
    unsafe {
        // Top-down 32bpp BGRA DIB.
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color: HBITMAP = CreateDIBSection(
            std::ptr::null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if color.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, size * size * 4);
        for i in 0..size * size {
            let r = rgba[i * 4];
            let g = rgba[i * 4 + 1];
            let b = rgba[i * 4 + 2];
            let a = rgba[i * 4 + 3];
            // Premultiplied BGRA for the icon's colour bitmap.
            dst[i * 4] = ((b as u16 * a as u16) / 255) as u8;
            dst[i * 4 + 1] = ((g as u16 * a as u16) / 255) as u8;
            dst[i * 4 + 2] = ((r as u16 * a as u16) / 255) as u8;
            dst[i * 4 + 3] = a;
        }
        let mask: HBITMAP = CreateBitmap(size as i32, size as i32, 1, 1, std::ptr::null());
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info);
        // The color bitmap is copied by CreateIconIndirect; the mask is not always.
        if !icon.is_null() {
            DeleteObject(color as HGDIOBJ);
        }
        let _ = mask;
        icon
    }
}

/// # Safety
/// `icon` must be a live HICON created by this module and not destroyed twice.
pub unsafe fn destroy_icon(icon: HICON) {
    if !icon.is_null() {
        unsafe { DestroyIcon(icon) };
    }
}

/// Minimal 2D canvas for the icons (straight alpha, RGBA).
pub struct Canvas {
    pub size: usize,
    pub pixels: Vec<u8>,
}

impl Canvas {
    pub fn new(size: usize) -> Self {
        Self {
            size,
            pixels: vec![0; size * size * 4],
        }
    }

    pub fn blend(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, a: f32) {
        if x < 0 || y < 0 || x >= self.size as i32 || y >= self.size as i32 || a <= 0.0 {
            return;
        }
        let i = (y as usize * self.size + x as usize) * 4;
        let sa = a.clamp(0.0, 1.0);
        let da = self.pixels[i + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            return;
        }
        for (k, c) in [(0, r), (1, g), (2, b)] {
            let dst = self.pixels[i + k] as f32 / 255.0;
            let src = c as f32 / 255.0;
            let v = (src * sa + dst * da * (1.0 - sa)) / out_a;
            self.pixels[i + k] = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        self.pixels[i + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    pub fn fill_rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, r: u8, g: u8, b: u8, a: f32) {
        // Clamp so x0 + radius never exceeds x1 - radius (float rounding).
        let radius = radius.min(((x1 - x0) / 2.0).max(0.0)).min(((y1 - y0) / 2.0).max(0.0));
        for y in 0..self.size as i32 {
            for x in 0..self.size as i32 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                // Distance to rounded rect.
                let cx = px.clamp(x0 + radius, x1 - radius);
                let cy = py.clamp(y0 + radius, y1 - radius);
                let inside_box = px >= x0 && px <= x1 && py >= y0 && py <= y1;
                let corner_ok = if (px - cx).abs() > 0.0 && (py - cy).abs() > 0.0 {
                    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() <= radius
                } else {
                    true
                };
                if inside_box && corner_ok {
                    self.blend(x, y, r, g, b, a);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, r: u8, g: u8, b: u8, a: f32) {
        for y in 0..self.size as i32 {
            for x in 0..self.size as i32 {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                if dx * dx + dy * dy <= radius * radius {
                    self.blend(x, y, r, g, b, a);
                }
            }
        }
    }
}

pub fn current_thread_id() -> u32 {
    unsafe { GetCurrentThreadId() }
}

#[allow(dead_code)]
pub fn module_handle() -> *mut c_void {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

// Re-exported here so callers do not need to import the whole Windows crate.
pub type WndProcResult = windows_sys::Win32::Foundation::LRESULT;
pub type RawWndParam = WPARAM;
pub type RawLParam = LPARAM;
pub type RawHwnd = HWND;



