//! System tray icon + popup menu (Pause/Resume, status, Settings, History, Quit).
//! Runs its own Win32 message loop thread; menu clicks arrive on a channel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    PauseToggled(bool),
    Settings,
    History,
    Quit,
}

pub struct TrayHandle {
    pub rx: Receiver<TrayEvent>,
    tx: Sender<TrayEvent>,
}

impl TrayHandle {
    pub fn sender(&self) -> Sender<TrayEvent> {
        self.tx.clone()
    }
}

static STATUS: OnceLock<Mutex<String>> = OnceLock::new();
static PAUSED: AtomicBool = AtomicBool::new(false);

fn status_cell() -> &'static Mutex<String> {
    STATUS.get_or_init(|| Mutex::new("Starting S2T…".to_string()))
}

/// Update the status line shown in the tray menu.
pub fn set_model_status(text: &str) {
    if let Ok(mut s) = status_cell().lock() {
        *s = text.to_string();
    }
}

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use crate::winutil::{hicon_from_rgba, wide};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, PostMessageW, RegisterClassExW,
        SetForegroundWindow, TrackPopupMenu, TranslateMessage, HICON, MENU_ITEM_FLAGS, MF_CHECKED,
        MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    const TRAY_CALLBACK: u32 = WM_APP + 1;
    const MENU_PAUSE: usize = 1;
    const MENU_SETTINGS: usize = 2;
    const MENU_HISTORY: usize = 3;
    const MENU_QUIT: usize = 4;

    struct TrayState {
        hwnd: HWND,
        icon_run: HICON,
        icon_pause: HICON,
        tx: Sender<TrayEvent>,
        nid: NOTIFYICONDATAW,
    }
    unsafe impl Send for TrayState {}

    static STATE: OnceLock<Mutex<Option<TrayState>>> = OnceLock::new();

    fn state() -> &'static Mutex<Option<TrayState>> {
        STATE.get_or_init(|| Mutex::new(None))
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            TRAY_CALLBACK => {
                let event = (lparam as u32) & 0xFFFF;
                if event == WM_RBUTTONUP || event == WM_CONTEXTMENU || event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
                    show_menu(hwnd);
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn show_menu(hwnd: HWND) {
        let (tx, paused, status) = {
            let guard = state().lock().ok();
            let tx = guard.as_ref().and_then(|g| g.as_ref()).map(|s| s.tx.clone());
            (tx, PAUSED.load(Ordering::SeqCst), status_cell().lock().map(|s| s.clone()).unwrap_or_default())
        };
        let Some(tx) = tx else { return };
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let label = if paused { "Resume" } else { "Pause" };
            let flags: MENU_ITEM_FLAGS = MF_STRING | if paused { MF_CHECKED } else { 0 };
            let (wlabel, wstatus, wsettings, whistory, wquit) = (
                wide(label),
                wide(&status),
                wide("Settings"),
                wide("History"),
                wide("Quit"),
            );
            AppendMenuW(menu, flags, MENU_PAUSE, wlabel.as_ptr());
            AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wstatus.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, MENU_SETTINGS, wsettings.as_ptr());
            AppendMenuW(menu, MF_STRING, MENU_HISTORY, whistory.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, MENU_QUIT, wquit.as_ptr());

            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                std::ptr::null(),
            ) as usize;
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);

            match chosen {
                MENU_PAUSE => {
                    let now_paused = !PAUSED.load(Ordering::SeqCst);
                    PAUSED.store(now_paused, Ordering::SeqCst);
                    refresh_icon();
                    let _ = tx.send(TrayEvent::PauseToggled(now_paused));
                }
                MENU_SETTINGS => {
                    let _ = tx.send(TrayEvent::Settings);
                }
                MENU_HISTORY => {
                    let _ = tx.send(TrayEvent::History);
                }
                MENU_QUIT => {
                    let _ = tx.send(TrayEvent::Quit);
                }
                _ => {}
            }
        }
    }

    fn refresh_icon() {
        let mut guard = match state().lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let Some(s) = guard.as_mut() else { return };
        unsafe {
            s.nid.uFlags = NIF_ICON;
            s.nid.hIcon = if PAUSED.load(Ordering::SeqCst) { s.icon_pause } else { s.icon_run };
            Shell_NotifyIconW(NIM_MODIFY, &s.nid);
        }
    }

    /// Start the tray thread. Returns the event receiver and a sender.
    pub fn start_tray() -> Result<TrayHandle, String> {
        let (tx, rx) = mpsc::channel::<TrayEvent>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let tx_thread = tx.clone();
        let spawn_result = std::thread::Builder::new()
            .name("s2t-tray".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || unsafe {
                let class_name = wide("S2T.TrayWindow");
                let hinstance = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: 0,
                    lpfnWndProc: Some(wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: std::ptr::null_mut(),
                    hCursor: std::ptr::null_mut(),
                    hbrBackground: std::ptr::null_mut(),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: std::ptr::null_mut(),
                };
                RegisterClassExW(&wc);
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class_name.as_ptr(),
                    wide("S2T Tray").as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinstance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    let _ = ready_tx.send(Err("could not create tray window".to_string()));
                    return;
                }
                let mut brand = crate::branding::app_icon();
                let size = brand.width as usize;
                let icon_run = hicon_from_rgba(&brand.rgba, size);
                for pixel in brand.rgba.chunks_exact_mut(4) {
                    let gray = ((u16::from(pixel[0]) + 2 * u16::from(pixel[1])
                        + u16::from(pixel[2])) / 4) as u8;
                    pixel[..3].fill(gray);
                }
                let icon_pause = hicon_from_rgba(&brand.rgba, size);
                if icon_run.is_null() || icon_pause.is_null() {
                    if !icon_run.is_null() {
                        DestroyIcon(icon_run);
                    }
                    if !icon_pause.is_null() {
                        DestroyIcon(icon_pause);
                    }
                    DestroyWindow(hwnd);
                    let _ = ready_tx.send(Err("could not create RustVoice tray icons".to_string()));
                    return;
                }
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.uCallbackMessage = TRAY_CALLBACK;
                nid.hIcon = icon_run;
                let tip: Vec<u16> = crate::branding::APP_NAME.encode_utf16().collect();
                let n = tip.len().min(127);
                nid.szTip[..n].copy_from_slice(&tip[..n]);

                if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                    DestroyIcon(icon_run);
                    DestroyIcon(icon_pause);
                    DestroyWindow(hwnd);
                    let _ = ready_tx.send(Err("Shell_NotifyIconW(NIM_ADD) failed".to_string()));
                    return;
                }
                if let Ok(mut guard) = state().lock() {
                    *guard = Some(TrayState { hwnd, icon_run, icon_pause, tx: tx_thread, nid });
                }
                let _ = ready_tx.send(Ok(()));

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let removed = state().lock().ok().and_then(|mut g| g.take());
                if let Some(s) = removed {
                    Shell_NotifyIconW(NIM_DELETE, &s.nid);
                    DestroyIcon(s.icon_run);
                    DestroyIcon(s.icon_pause);
                    DestroyWindow(s.hwnd);
                }
                }));
                if let Err(payload) = outcome {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_string());
                    crate::log::error("s2t.tray", &format!("tray thread panicked: {msg}"));
                }
            });
        spawn_result.map_err(|e| format!("could not start tray thread: {e}"))?;

        match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(TrayHandle { rx, tx }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("tray did not start in time".to_string()),
        }
    }
}

#[cfg(target_os = "windows")]
pub use win::start_tray;


