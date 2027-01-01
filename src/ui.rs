//! egui/eframe overlay and dialogs (Settings, History).

use crate::app::{AppCore, Notifier, UiActions, ViewKind};
use crate::config::{Settings, PUSH_TO_TALK_KEYS, TOGGLE_HOTKEYS};
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const SHADOW_MARGIN: f32 = 24.0;
pub const GAP_ABOVE_TASKBAR: f32 = 16.0;
const IDLE_OPACITY: f32 = 0.55;
const FADE_MS: f32 = 120.0;
const SIZE_ANIM_MS: f32 = 180.0;

// Design tokens (PRD section 7).
const SURFACE: (u8, u8, u8) = (0x11, 0x12, 0x14);
const MUTED: Color32 = Color32::from_rgb(0xA1, 0xA1, 0xAA);
const ACCENT: Color32 = Color32::from_rgb(0x8B, 0x7C, 0xF6);
const SUCCESS: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
const ERROR: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);
const BAR_COUNT: usize = 11;
const BAR_WIDTH: f32 = 3.0;
const BAR_GAP: f32 = 3.0;

pub fn waveform_heights(smooth: f32, t: f32) -> [f32; BAR_COUNT] {
    let mut out = [0.0f32; BAR_COUNT];
    for (i, h) in out.iter_mut().enumerate() {
        let w = 1.0 - 0.6 * (i as f32 - 5.0).abs() / 5.0;
        *h = 4.0 + 18.0 * smooth * w * (0.75 + 0.25 * (2.0 * std::f32::consts::PI * 2.5 * t + 0.7 * i as f32).sin());
    }
    out
}

fn with_alpha(c: Color32, factor: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), ((c.a() as f32) * factor.clamp(0.0, 1.0)) as u8)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    None,
    Settings,
    History,
}

/// Removes the thin horizontal line above the pill.
///
/// winit creates undecorated windows with its "undecorated shadow" flag. In
/// `WM_NCCALCSIZE` winit then shrinks the client area by 1 px at the top
/// (`params.rgrc[0].top += 1`) to leave room for the DWM drop shadow; on
/// Windows 11 DWM paints that 1-pixel non-client strip with the window border
/// colour, which shows up as a dark line across the top of the transparent
/// overlay. eframe/egui 0.38 offer no option to turn that flag off, so the
/// window procedure is subclassed here and `WM_NCCALCSIZE` is answered
/// directly: the client area is the whole window, leaving no strip to paint.
#[cfg(target_os = "windows")]
mod win_frame {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, GetWindowLongPtrW, SetWindowLongPtrW, GWLP_WNDPROC, NCCALCSIZE_PARAMS,
        WNDPROC, WM_NCCALCSIZE,
    };

    static ORIGINAL_PROC: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let original = ORIGINAL_PROC.load(Ordering::SeqCst);
        if original == 0 {
            return 0;
        }
        // SAFETY: `original` is the procedure returned by SetWindowLongPtrW(GWLP_WNDPROC)
        // when this subclass was installed; it is only ever replaced while the window
        // is being destroyed.
        let proc: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(original) };
        if msg == WM_NCCALCSIZE {
            // Let the original (winit) handler compute the client area first - it
            // needs this for its own size bookkeeping - then undo the 1 px top
            // strip it adds for the undecorated DWM shadow, so the client area is
            // the whole window and there is no strip left to paint a line on.
            let result = unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) };
            if wparam != 0 && lparam != 0 {
                unsafe {
                    let params = &mut *(lparam as *mut NCCALCSIZE_PARAMS);
                    params.rgrc[0].top -= 1;
                    params.rgrc[0].bottom -= 1;
                }
                return 0;
            }
            return result;
        }
        unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) }
    }

    /// Install the subclass once (idempotent). Must run on the window's thread.
    pub fn strip_non_client_area(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let raw = hwnd as *mut std::ffi::c_void;
        let our_proc = overlay_proc as *const () as isize;
        if ORIGINAL_PROC.load(Ordering::SeqCst) != 0 {
            // Already installed; make sure it is still our procedure.
            let current = unsafe { GetWindowLongPtrW(raw, GWLP_WNDPROC) };
            if current == our_proc {
                return;
            }
            ORIGINAL_PROC.store(0, Ordering::SeqCst);
        }
        let previous = unsafe { SetWindowLongPtrW(raw, GWLP_WNDPROC, our_proc) };
        if previous != 0 {
            ORIGINAL_PROC.store(previous, Ordering::SeqCst);
        }
    }
}

struct OverlayIcons {
    microphone: egui::TextureHandle,
    cancel: egui::TextureHandle,
    stop: egui::TextureHandle,
    done: egui::TextureHandle,
}

impl OverlayIcons {
    fn load(ctx: &egui::Context) -> Self {
        fn texture(ctx: &egui::Context, name: &str, png: &[u8]) -> egui::TextureHandle {
            let icon = eframe::icon_data::from_png_bytes(png)
                .expect("bundled Hugeicons asset must be a valid PNG");
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
        }

        Self {
            microphone: texture(ctx, "microphone", include_bytes!("../assets/icons/microphone.png")),
            cancel: texture(ctx, "cancel", include_bytes!("../assets/icons/cancel.png")),
            stop: texture(ctx, "stop", include_bytes!("../assets/icons/stop.png")),
            done: texture(ctx, "done", include_bytes!("../assets/icons/done.png")),
        }
    }
}

fn paint_icon(painter: &egui::Painter, icon: &egui::TextureHandle, center: Pos2, size: f32, tint: Color32) {
    painter.image(
        icon.id(),
        Rect::from_center_size(center, Vec2::splat(size)),
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        tint,
    );
}

pub struct S2TApp {
    core: AppCore,
    icons: OverlayIcons,
    hwnd: isize,
    last_geom: Option<((f32, f32), i32, i32)>,
    dialog: Dialog,
    settings_draft: Settings,
    settings_notice: Option<String>,
    model_import: Option<std::sync::mpsc::Receiver<Result<Option<std::path::PathBuf>, String>>>,
    model_download: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    history_selected: usize,
    // fade animation
    fade_from: f32,
    fade_to: f32,
    fade_start: Instant,
    last_opacity_target: f32,
    // hover button highlight
    pointer: Option<Pos2>,
    exit_after_dialogs: bool,
    parking: bool,
}

impl S2TApp {
    fn new(cc: &eframe::CreationContext<'_>, core: AppCore, actions: UiActions) -> Self {
        let ctx = cc.egui_ctx.clone();
        // Dark look for the overlay and for every dialog viewport, regardless of the
        // Windows light/dark setting.
        ctx.set_theme(egui::ThemePreference::Dark);
        ctx.set_visuals(egui::Visuals::dark());
        install_system_font(&ctx);

        let mut hwnd: isize = 0;
        #[cfg(target_os = "windows")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match cc.window_handle() {
                Ok(handle) => match handle.as_raw() {
                    RawWindowHandle::Win32(w) => {
                        hwnd = w.hwnd.get();
                        crate::log::info("s2t", &format!("CreationContext hwnd={hwnd}"));
                    }
                    other => crate::log::warn("s2t", &format!("CreationContext non-win32 handle: {other:?}")),
                },
                Err(e) => crate::log::warn("s2t", &format!("CreationContext window_handle() failed: {e}")),
            }
        }

        let draft = core.settings.clone();
        let now = Instant::now();
        let mut app = Self {
            core,
            icons: OverlayIcons::load(&ctx),
            hwnd,
            last_geom: None,
            dialog: Dialog::None,
            settings_draft: draft,
            settings_notice: None,
            model_import: None,
            model_download: None,
            history_selected: 0,
            fade_from: IDLE_OPACITY,
            fade_to: IDLE_OPACITY,
            fade_start: now,
            last_opacity_target: IDLE_OPACITY,
            pointer: None,
            exit_after_dialogs: false,
            parking: false,
        };
        if actions.open_settings {
            app.open_settings();
        } else if actions.open_history {
            app.open_history();
        }
        app.apply_window_style();
        app
    }

    /// Resolve the Win32 window handle from eframe (available once the window exists).
    fn resolve_hwnd(&mut self, frame: &eframe::Frame) {
        if self.hwnd != 0 {
            return;
        }
        #[cfg(target_os = "windows")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match frame.window_handle() {
                Ok(handle) => match handle.as_raw() {
                    RawWindowHandle::Win32(w) => {
                        self.hwnd = w.hwnd.get();
                        self.apply_window_style();
                        self.last_geom = None;
                        crate::log::info("s2t", &format!("Overlay window resolved: hwnd={}", self.hwnd));
                    }
                    other => crate::log::warn("s2t", &format!("Unexpected window handle: {other:?}")),
                },
                Err(e) => crate::log::warn("s2t", &format!("window_handle() unavailable: {e}")),
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = frame;
    }

    /// Re-apply the borderless popup / no-activate style on every pass: winit can
    /// reset window styles when it changes window properties (size, visibility).
    #[cfg(target_os = "windows")]
    fn ensure_window_style(&self) {
        if self.hwnd == 0 {
            return;
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, GWL_EXSTYLE, GWL_STYLE, WS_CAPTION, WS_EX_APPWINDOW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
            WS_THICKFRAME,
        };
        unsafe {
            let hwnd = self.hwnd as *mut std::ffi::c_void;
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let wanted = (ex | WS_EX_NOACTIVATE as isize | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let strip = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX) as isize;
            if ex != wanted || (style & strip) != 0 {
                self.apply_window_style();
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn ensure_window_style(&self) {}

    /// Strip the native caption/frame and DWM non-client rendering: winit's
    /// "undecorated shadow" otherwise leaves a title-bar ghost (and an X button)
    /// around the transparent overlay. The window becomes a plain borderless popup.
    #[cfg(target_os = "windows")]
    fn apply_window_style(&self) {
        if self.hwnd == 0 {
            return;
        }
        use windows_sys::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_NCRENDERING_POLICY, DWMNCRP_DISABLED,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE,
            HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WS_CAPTION,
            WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
            WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
        };
        unsafe {
            let hwnd = self.hwnd as *mut std::ffi::c_void;
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let ex = (ex | WS_EX_NOACTIVATE as isize | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);

            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let keep = (WS_POPUP as isize) | 0x10000000 /* WS_VISIBLE */ | 0x04000000 /* WS_CLIPSIBLINGS */ | 0x02000000 /* WS_CLIPCHILDREN */;
            let strip = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX) as isize;
            let new_style = (style & !strip) | keep;
            if new_style != style {
                SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
            }
            let policy: i32 = DWMNCRP_DISABLED;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY as u32,
                &policy as *const i32 as *const std::ffi::c_void,
                std::mem::size_of::<i32>() as u32,
            );
            // Remove winit's 1 px top non-client strip (the thin line above the pill).
            win_frame::strip_non_client_area(self.hwnd);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn apply_window_style(&self) {}

    /// Place and size the window: bottom-center of the active monitor, 16 px above
    /// the taskbar, in physical pixels (logical px * DPI scale).
    #[cfg(target_os = "windows")]
    fn update_geometry(&mut self, ppp: f32, content: (f32, f32)) {
        if self.hwnd == 0 {
            return;
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW,
        };
        let total_w = (content.0 + 2.0 * SHADOW_MARGIN) * ppp;
        let total_h = (content.1 + 2.0 * SHADOW_MARGIN) * ppp;
        let (l, _t, r, b) = crate::winutil::active_monitor_work_area();
        let x = ((l + r) as f32 / 2.0 - total_w / 2.0).round() as i32;
        let y = (b as f32 - (GAP_ABOVE_TASKBAR + SHADOW_MARGIN + content.1) * ppp).round() as i32;
        if self.last_geom.is_none() {
            let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(self.hwnd as *mut std::ffi::c_void) };
            crate::log::info("s2t", &format!("geometry: area=({l},{_t},{r},{b}) ppp={ppp} dpi={dpi} content={content:?} pos=({x},{y})"));
        }
        let w = total_w.round() as i32;
        let h = total_h.round() as i32;
        let key = ((content.0, content.1), x, y);
        if self.last_geom == Some(key) {
            return;
        }
        self.last_geom = Some(key);
        unsafe {
            SetWindowPos(self.hwnd as *mut std::ffi::c_void, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    fn open_settings(&mut self) {
        self.settings_draft = self.core.settings.clone();
        self.settings_notice = None;
        self.dialog = Dialog::Settings;
    }

    fn open_history(&mut self) {
        self.history_selected = 0;
        self.dialog = Dialog::History;
    }

    fn show_settings_dialog(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.model_import.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("Model import stopped unexpectedly.".into())),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        }) {
            self.model_import = None;
            self.model_download = None;
            match result {
                Ok(Some(folder)) => {
                    let mut settings = self.core.settings.clone();
                    settings.model_dir = Some(folder.clone());
                    self.settings_notice = self.core.apply_settings(settings, Instant::now());
                    self.settings_draft.model_dir = Some(folder);
                    self.core.refresh_runtime(Instant::now());
                }
                Ok(None) => {
                    self.settings_notice = None;
                    self.core.refresh_runtime(Instant::now());
                }
                Err(error) => self.settings_notice = Some(error),
            }
        }
        let mut select_folder = false;
        let mut import_zip = false;
        let mut download = false;
        let mut import_runtime = false;
        let runtime_missing = !crate::transcriber::worker_runtime_available();
        let model_folder = self.settings_draft.model_dir.clone().unwrap_or_else(crate::transcriber::default_model_dir);
        let has_model = crate::model_files::validate_model(&model_folder).is_ok();
        let download_mb = crate::model_files::download_size_mb(!has_model);
        let importing = self.model_import.is_some();
        let mut draft = self.settings_draft.clone();
        let mut save = false;
        let mut cancel = false;
        let devices = crate::audio::list_input_devices();
        let ptt_label = PUSH_TO_TALK_KEYS
            .iter()
            .find(|(id, _, _)| *id == draft.push_to_talk_key)
            .map(|(_, l, _)| *l)
            .unwrap_or("Right Ctrl");
        let toggle_label = TOGGLE_HOTKEYS
            .iter()
            .find(|(id, _, _, _)| *id == draft.toggle_hotkey)
            .map(|(_, l, _, _)| *l)
            .unwrap_or("Ctrl + Shift + Space");
        let mic_label = if draft.microphone.is_empty() {
            "System default".to_string()
        } else {
            draft.microphone.clone()
        };
        let notice = self.settings_notice.clone();

        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("s2t-settings"),
            egui::ViewportBuilder::default()
                .with_title("S2T Settings")
                .with_inner_size([520.0, 550.0])
                .with_resizable(false),
            |ui, _class| {
                if ui.input(|i| i.viewport().close_requested()) {
                    cancel = !importing;
                }
                paint_dialog_background(ui);
                egui::Frame::NONE.inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                let body_height = (ui.available_height() - 78.0).max(100.0);
                egui::ScrollArea::vertical().max_height(body_height).show(ui, |ui| {
                ui.label(egui::RichText::new("Speech recognition").strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut draft.stt_mode, "local".to_string(), "Local (this PC)");
                    ui.radio_value(&mut draft.stt_mode, "cloud".to_string(), "Cloud API");
                });
                ui.add_space(4.0);
                if draft.stt_mode == "cloud" {
                    ui.label("API base URL");
                    ui.add(egui::TextEdit::singleline(&mut draft.stt_api_url)
                        .id_salt("stt_cloud_url")
                        .desired_width(380.0)
                        .hint_text("https://your-api.example"));
                    ui.label("API token");
                    ui.add(egui::TextEdit::singleline(&mut draft.stt_api_token)
                        .id_salt("stt_cloud_token")
                        .desired_width(380.0)
                        .password(true));
                    ui.label(egui::RichText::new(
                        "Cloud mode sends recorded audio to the configured HTTPS server. No automatic local fallback."
                    ).color(MUTED).size(12.0));
                } else {
                    ui.label("Local server URL (optional)");
                    ui.add(egui::TextEdit::singleline(&mut draft.stt_local_url)
                        .id_salt("stt_local_url")
                        .desired_width(380.0)
                        .hint_text("http://127.0.0.1:8000"));
                    ui.label(egui::RichText::new(
                        "Leave empty to use this PC's built-in model."
                    ).color(MUTED).size(12.0));
                    if !draft.stt_local_url.trim().is_empty() {
                        ui.label("API token (optional; shared by server modes)");
                        ui.add(egui::TextEdit::singleline(&mut draft.stt_api_token)
                            .id_salt("stt_local_token")
                            .desired_width(380.0)
                            .password(true));
                    }
                }
                if draft.stt_mode == "local" && draft.stt_local_url.trim().is_empty() {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Local Whisper model").strong());
                    ui.label(draft.model_dir.as_ref().map_or_else(
                        || self.core.model_status.clone(),
                        |path| path.display().to_string(),
                    ));
                    if download_mb > 0 {
                        download = ui.add_enabled(
                            !importing,
                            egui::Button::new(format!("Download speech files ({download_mb} MB)")),
                        ).clicked();
                        if runtime_missing {
                            import_runtime = ui.add_enabled(!importing, egui::Button::new("Import runtime ZIP")).clicked();
                        }
                        ui.hyperlink_to("Get files on GitHub", "https://github.com/deepboyearn/rustvoice-desktop/releases/tag/setup-v0.1.1");
                    }
                    ui.horizontal(|ui| {
                        select_folder = ui.add_enabled(!importing, egui::Button::new("Select model folder")).clicked();
                        import_zip = ui.add_enabled(!importing, egui::Button::new("Import model ZIP")).clicked();
                    });
                    if let Some(progress) = &self.model_download {
                        let percent = progress.load(std::sync::atomic::Ordering::Relaxed);
                        let status = if percent == 100 {
                            "Verifying and importing model…".to_owned()
                        } else {
                            format!("Downloading model… {percent}%")
                        };
                        ui.add(egui::ProgressBar::new(f32::from(percent) / 100.0).text(status));
                    } else if importing {
                        ui.label("Importing model ZIP…");
                    }
                    ui.checkbox(&mut draft.keep_model_loaded, "Keep model loaded for faster dictation");
                    ui.label(egui::RichText::new("Uses more RAM and GPU memory while idle.").color(MUTED).size(12.0));
                }
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);
                egui::Grid::new("settings-grid").num_columns(2).spacing([18.0, 14.0]).show(ui, |ui| {
                    ui.label("Push-to-talk key");
                    egui::ComboBox::from_id_salt("ptt_key")
                        .selected_text(ptt_label)
                        .width(250.0)
                        .show_ui(ui, |ui| {
                            for (id, label, _) in PUSH_TO_TALK_KEYS {
                                ui.selectable_value(&mut draft.push_to_talk_key, id.to_string(), *label);
                            }
                        });
                    ui.end_row();

                    ui.label("Toggle fallback hotkey");
                    egui::ComboBox::from_id_salt("toggle_key")
                        .selected_text(toggle_label)
                        .width(250.0)
                        .show_ui(ui, |ui| {
                            for (id, label, _, _) in TOGGLE_HOTKEYS {
                                ui.selectable_value(&mut draft.toggle_hotkey, id.to_string(), *label);
                            }
                        });
                    ui.end_row();

                    ui.label("Microphone");
                    egui::ComboBox::from_id_salt("mic")
                        .selected_text(mic_label.as_str())
                        .width(250.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut draft.microphone, String::new(), "System default");
                            for name in &devices {
                                ui.selectable_value(&mut draft.microphone, name.clone(), name);
                            }
                            let current = draft.microphone.clone();
                            if !current.is_empty() && !devices.contains(&current) {
                                let label = format!("{current} (not connected)");
                                ui.selectable_value(&mut draft.microphone, current, label);
                            }
                        });
                    ui.end_row();
                });

                ui.add_space(10.0);
                ui.checkbox(&mut draft.launch_at_startup, "Launch S2T at Windows startup");
                ui.add_space(4.0);
                ui.checkbox(
                    &mut draft.sound_enabled,
                    "Play soft sounds when recording starts/stops (off by default)",
                );
                ui.add_space(4.0);
                ui.checkbox(
                    &mut draft.always_show_overlay,
                    "Keep the overlay icon always visible (do not auto-hide when idle)",
                );
                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new(
                        "Tap twice for hands-free, tap once to stop. Esc cancels while recording.\n\
                         Click the overlay icon to start recording and click it again to stop.",
                    )
                    .color(MUTED)
                    .size(12.0),
                );
                });
                let validation = stt_settings_notice(&draft);
                if let Some(n) = validation.as_deref().or(notice.as_deref()) {
                    ui.add_space(4.0);
                    ui.colored_label(ERROR, n);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!importing && validation.is_none(), egui::Button::new("Save")).clicked() {
                        save = true;
                    }
                    if ui.add_enabled(!importing, egui::Button::new("Cancel")).clicked() {
                        cancel = true;
                    }
                });
                });
            },
        );

        if download {
            let (tx, rx) = std::sync::mpsc::channel();
            let progress = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
            let reported = progress.clone();
            let repaint = ctx.clone();
            self.settings_notice = None;
            match std::thread::Builder::new().name("model-download".into()).spawn(move || {
                let mut last = None;
                let result = crate::model_files::download_model(has_model.then_some(model_folder), |percent| {
                    if last != Some(percent) {
                        last = Some(percent);
                        reported.store(percent, std::sync::atomic::Ordering::Relaxed);
                        repaint.request_repaint();
                    }
                }).map(Some).map_err(|error| error.to_string());
                let _ = tx.send(result);
                repaint.request_repaint();
            }) {
                Ok(_) => {
                    self.model_download = Some(progress);
                    self.model_import = Some(rx);
                }
                Err(error) => self.settings_notice = Some(error.to_string()),
            }
        }

        #[cfg(windows)]
        {
            if select_folder {
                if let Some(folder) = rfd::FileDialog::new().set_title("Select a Whisper model folder").pick_folder() {
                    match crate::model_files::validate_model(&folder) {
                        Ok(()) => {
                            draft.model_dir = Some(folder);
                            self.settings_notice = None;
                        }
                        Err(error) => self.settings_notice = Some(error),
                    }
                }
            }
            if import_zip || import_runtime {
                if let Some(zip) = rfd::FileDialog::new().add_filter("Speech package ZIP", &["zip"]).pick_file() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let repaint = ctx.clone();
                    self.settings_notice = None;
                    match std::thread::Builder::new().name("model-import".into()).spawn(move || {
                        let result = if import_runtime {
                            crate::model_files::install_runtime(&zip).map(|()| None)
                        } else {
                            crate::model_files::import_model(&zip).map(Some)
                        }.map_err(|error| error.to_string());
                        let _ = tx.send(result);
                        repaint.request_repaint();
                    }) {
                        Ok(_) => self.model_import = Some(rx),
                        Err(error) => self.settings_notice = Some(error.to_string()),
                    }
                }
            }
        }

        // Preserve edits even when saving fails, so the user can fix a field
        // without re-entering the URL or token.
        self.settings_draft = draft;
        if cancel {
            self.dialog = Dialog::None;
        } else if save && stt_settings_notice(&self.settings_draft).is_none() {
            let updated = self.settings_draft.clone();
            let failure = self.core.apply_settings(updated, Instant::now());
            if let Some(message) = failure {
                self.settings_notice = Some(message);
            } else {
                self.dialog = Dialog::None;
            }
        }
    }

    fn show_history_dialog(&mut self, ctx: &egui::Context) {
        let entries: Vec<(String, f64)> = self.core.history.entries.iter().map(|e| (e.text.clone(), e.timestamp)).collect();
        let mut close = false;
        let mut copy_text: Option<String> = None;
        let mut clear = false;
        let mut selected = self.history_selected;

        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("s2t-history"),
            egui::ViewportBuilder::default()
                .with_title("S2T History")
                .with_inner_size([480.0, 420.0])
                .with_resizable(true),
            |ui, _class| {
                if ui.input(|i| i.viewport().close_requested()) {
                    close = true;
                }
                paint_dialog_background(ui);
                egui::Frame::NONE.inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                ui.add_space(4.0);
                if entries.is_empty() {
                    ui.label("No transcripts yet.");
                } else {
                    egui::ScrollArea::vertical().max_height(330.0).show(ui, |ui| {
                        for (i, (text, _ts)) in entries.iter().enumerate() {
                            let selected_style = i == selected;
                            let shown: String = if text.chars().count() > 90 {
                                format!("{}…", text.chars().take(90).collect::<String>())
                            } else {
                                text.clone()
                            };
                            if ui.selectable_label(selected_style, shown).on_hover_text(text).clicked() {
                                selected = i;
                                copy_text = Some(text.clone());
                            }
                        }
                    });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!entries.is_empty(), egui::Button::new("Copy")).clicked() {
                        if let Some((text, _)) = entries.get(selected) {
                            copy_text = Some(text.clone());
                        }
                    }
                    if ui.add_enabled(!entries.is_empty(), egui::Button::new("Clear")).clicked() {
                        clear = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
                });
            },
        );

        self.history_selected = selected;
        if let Some(text) = copy_text {
            ctx.copy_text(text);
        }
        if clear {
            self.core.history.clear();
            self.history_selected = 0;
        }
        if close {
            self.dialog = Dialog::None;
        }
    }

    fn paint_overlay(&mut self, ui: &mut egui::Ui, now: Instant, kind: ViewKind, content: (f32, f32)) {
        let full = ui.max_rect();
        let ppp = ui.ctx().pixels_per_point();
        // Anchor the pill at the bottom center of the window.
        let content_w = content.0;
        let content_h = content.1;
        let pill = Rect::from_min_size(
            Pos2::new(full.center().x - content_w / 2.0, full.bottom() - SHADOW_MARGIN - content_h),
            Vec2::new(content_w, content_h),
        );
        let painter = ui.painter().clone();

        // Fade factor towards the target opacity (idle 55%, everything else 100%).
        // The idle pill uses a darker surface (40,41,44 at 55%) instead of a translucent
        // black one so it stays dark on any wallpaper instead of turning grey.
        let elapsed = now.saturating_duration_since(self.fade_start).as_secs_f32() * 1000.0;
        let t = (elapsed / FADE_MS).clamp(0.0, 1.0);
        let alpha = self.fade_from + (self.fade_to - self.fade_from) * t;
        let idle_fade = ((alpha - IDLE_OPACITY) / (1.0 - IDLE_OPACITY)).clamp(0.0, 1.0);

        // Soft shadow: y 6, blur 20, black 35% (layered translucent rounded rects).
        // Layers are painted outermost (faintest, largest) first so the tint stays ~35%.
        let radius = (content_h / 2.0) as u8;
        let layers = 8u8;
        for step in (1..=layers).rev() {
            let t = step as f32 / layers as f32; // 1 = outermost
            let grow = t * 20.0;
            let a = 0.034 * (1.0 - t * 0.75);
            let shadow = pill.expand(grow).translate(Vec2::new(0.0, 6.0));
            painter.rect_filled(
                shadow,
                CornerRadius::same(radius.saturating_add(grow as u8)),
                Color32::from_black_alpha(((a * 255.0 * alpha).clamp(0.0, 255.0)) as u8),
            );
        }

        // Pill surface #111214 at 94% opacity + 1 px border #FFFFFF at 12%.
        // Idle blends toward (40,41,44) so the 55% state reads as a quiet dark pill.
        let lerp = |a: f32, b: f32, k: f32| (a + (b - a) * k).round() as u8;
        let sr = lerp(SURFACE.0 as f32, 40.0, idle_fade);
        let sg = lerp(SURFACE.1 as f32, 41.0, idle_fade);
        let sb = lerp(SURFACE.2 as f32, 44.0, idle_fade);
        let surface = Color32::from_rgba_unmultiplied(sr, sg, sb, 240);
        painter.rect_filled(pill, CornerRadius::same(radius), surface);
        let border = with_alpha(Color32::from_rgba_unmultiplied(255, 255, 255, (255.0 * 0.12) as u8), 1.0);
        painter.rect_stroke(pill, CornerRadius::same(radius), Stroke::new(1.0, border), egui::StrokeKind::Inside);

        let font = FontId::proportional(12.0);

        // Clicking the pill starts recording (idle/hover) and clicking it again
        // stops and transcribes (listening / hands-free). The window is created
        // with WS_EX_NOACTIVATE, so this click does not take keyboard focus.
        let pill_click = |ui: &mut egui::Ui, id: egui::Id, rect: Rect| -> bool {
            let resp = ui.interact(rect, id, egui::Sense::click());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            resp.clicked()
        };
        let mut clicked = false;

        match kind {
            ViewKind::Idle => {
                clicked = pill_click(ui, ui.scope_id().with("overlay-click-idle"), pill);
            }
            ViewKind::Hover => {
                let cy = pill.center().y;
                paint_icon(&painter, &self.icons.microphone, Pos2::new(pill.left() + 16.0, cy), 15.0, with_alpha(MUTED, alpha));
                let text_rect = Rect::from_min_max(Pos2::new(pill.left() + 28.0, pill.top()), Pos2::new(pill.right() - 8.0, pill.bottom()));
                painter.text(text_rect.left_center(), Align2::LEFT_CENTER, self.core.hover_text(), font, with_alpha(MUTED, alpha));
                clicked = pill_click(ui, ui.scope_id().with("overlay-click-hover"), pill);
            }
            ViewKind::Listening => {
                self.paint_waveform(&painter, pill, pill.center().x, alpha);
                clicked = pill_click(ui, ui.scope_id().with("overlay-click-listening"), pill);
            }
            ViewKind::HandsFree => {
                let diameter = 22.0f32;
                let cy = pill.center().y;
                let cancel = Rect::from_min_size(Pos2::new(pill.left() + 8.0, cy - diameter / 2.0), Vec2::splat(diameter));
                let stop = Rect::from_min_size(Pos2::new(pill.right() - 8.0 - diameter, cy - diameter / 2.0), Vec2::splat(diameter));
                let hover_btn = self.hover_button(cancel, stop);

                let cancel_resp = ui.interact(cancel, ui.scope_id().with("hf-cancel"), egui::Sense::click());
                let stop_resp = ui.interact(stop, ui.scope_id().with("hf-stop"), egui::Sense::click());
                if cancel_resp.hovered() || stop_resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }

                // Cancel button (muted cross).
                let cancel_bg = if hover_btn == Some("cancel") { 24 } else { 14 };
                painter.circle_filled(cancel.center(), diameter / 2.0, with_alpha(Color32::from_rgba_unmultiplied(255, 255, 255, cancel_bg), alpha));
                paint_icon(&painter, &self.icons.cancel, cancel.center(), 15.0, with_alpha(MUTED, alpha));

                // Stop button (accent circle with a small rounded square).
                let stop_color = if hover_btn == Some("stop") { with_alpha(ACCENT, alpha) } else { with_alpha(Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 210), alpha) };
                painter.circle_filled(stop.center(), diameter / 2.0, stop_color);
                let ink = Color32::from_rgb(SURFACE.0, SURFACE.1, SURFACE.2);
                paint_icon(&painter, &self.icons.stop, stop.center(), 15.0, with_alpha(ink, alpha));

                // Waveform between the buttons.
                let mid_center_x = (cancel.right() + stop.left()) / 2.0;
                self.paint_waveform(&painter, pill, mid_center_x, alpha);

                if cancel_resp.clicked() {
                    self.core.hovered = false;
                    if self.core.state == crate::app::State::Listening {
                        crate::hotkey::request_logic_reset();
                        let now2 = Instant::now();
                        // Same as pressing Esc: discard the recording.
                        self.core_abort(now2);
                    }
                }
                if stop_resp.clicked() {
                    if self.core.state == crate::app::State::Listening {
                        crate::hotkey::request_logic_reset();
                        self.core_finish(Instant::now());
                    }
                }
                // Clicking the waveform between the two buttons also stops and
                // transcribes (the buttons keep their own Cancel / Stop meaning).
                let body = Rect::from_min_max(
                    Pos2::new(cancel.right() + 2.0, pill.top()),
                    Pos2::new(stop.left() - 2.0, pill.bottom()),
                );
                if pill_click(ui, ui.scope_id().with("overlay-click-hfbody"), body)
                    && !cancel_resp.hovered()
                    && !stop_resp.hovered()
                {
                    clicked = true;
                }
            }
            ViewKind::Processing => {
                let center = pill.center();
                let spacing = 12.0;
                let t = self.core.anim_t;
                for i in 0..3 {
                    let phase = t * 2.0 * std::f32::consts::PI / 0.9 - i as f32 * 0.45;
                    let pulse = 0.5 + 0.5 * phase.sin();
                    let col = with_alpha(Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), (70.0 + 185.0 * pulse) as u8), alpha);
                    let r = 3.0 * (0.8 + 0.2 * pulse);
                    let cx = center.x + (i as f32 - 1.0) * spacing;
                    painter.circle_filled(Pos2::new(cx, center.y), r, col);
                }
            }
            ViewKind::Done => {
                paint_icon(&painter, &self.icons.done, pill.center(), 20.0, with_alpha(SUCCESS, alpha));
            }
            ViewKind::Error => {
                painter.text(pill.center(), Align2::CENTER_CENTER, &self.core.message, font, with_alpha(ERROR, alpha));
            }
        }
        if clicked {
            self.core.overlay_click(Instant::now());
            ui.ctx().request_repaint();
        }
        let _ = ppp;
    }

    fn hover_button(&self, cancel: Rect, stop: Rect) -> Option<&'static str> {
        let pos = self.pointer?;
        if cancel.contains(pos) {
            Some("cancel")
        } else if stop.contains(pos) {
            Some("stop")
        } else {
            None
        }
    }

    fn paint_waveform(&self, painter: &egui::Painter, pill: Rect, center_x: f32, alpha: f32) {
        let total_width = BAR_COUNT as f32 * BAR_WIDTH + (BAR_COUNT as f32 - 1.0) * BAR_GAP;
        let start_x = center_x - total_width / 2.0;
        let cy = pill.center().y;
        let heights = waveform_heights(self.core.smooth, self.core.anim_t);
        let color = with_alpha(ACCENT, alpha);
        for (i, h) in heights.iter().enumerate() {
            let x = start_x + i as f32 * (BAR_WIDTH + BAR_GAP);
            let h = h.clamp(4.0, 22.0);
            let rect = Rect::from_min_size(Pos2::new(x, cy - h / 2.0), Vec2::new(BAR_WIDTH, h));
            painter.rect_filled(rect, CornerRadius::same(2), color);
        }
    }

    // Helpers so the button handlers can reuse the state machine.
    fn core_abort(&mut self, now: Instant) {
        self.core.abort_from_ui(now);
    }
    fn core_finish(&mut self, now: Instant) {
        self.core.finish_from_ui(now);
    }
}

/// Incomplete cloud configuration must not be saved as the active mode.
fn stt_settings_notice(draft: &Settings) -> Option<String> {
    if draft.stt_mode == "cloud" {
        let url = draft.stt_api_url.trim();
        if url.is_empty() {
            return Some("Enter the API URL".to_string());
        }
        if !url.starts_with("https://") || url == "https://" {
            return Some("Enter a valid HTTPS API URL".to_string());
        }
        if draft.stt_api_token.trim().is_empty() {
            return Some("Enter the API token".to_string());
        }
        // The transport validator also handles host, path and token safety.
        crate::stt_http::validate_endpoint(url, &draft.stt_api_token, true).err()
    } else {
        let url = draft.stt_local_url.trim();
        if url.is_empty() {
            return None;
        }
        crate::stt_http::validate_endpoint(url, &draft.stt_api_token, false).err()
    }
}

/// Dialog viewports inherit the transparent root surface, so each dialog paints
/// its own opaque dark background (same surface family as the overlay pill).
fn paint_dialog_background(ui: &egui::Ui) {
    ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::from_rgb(0x15, 0x16, 0x1a));
}

fn install_system_font(ctx: &egui::Context) {
    // PRD: Segoe UI Variable, fallback Segoe UI. Loaded from the OS if present.
    let candidates = ["C:\\Windows\\Fonts\\SegUIVar.ttf", "C:\\Windows\\Fonts\\segoeui.ttf"];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("s2t_ui".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "s2t_ui".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}

impl eframe::App for S2TApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    /// State machine, timers and window management for the active UI session.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.resolve_hwnd(frame);
        self.ensure_window_style();
        let now = Instant::now();
        let ppp = ctx.pixels_per_point();
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        self.pointer = pointer;
        self.core.hovered = pointer.is_some() && !self.core.hidden;
        if self.dialog != Dialog::None {
            self.core.hovered = false;
        }

        let actions = self.core.tick(now);
        if actions.open_settings && self.dialog == Dialog::None {
            self.open_settings();
        }
        if actions.open_history && self.dialog == Dialog::None {
            self.open_history();
        }
        if actions.quit {
            if self.dialog != Dialog::None {
                self.exit_after_dialogs = true;
            } else {
                self.dialog = Dialog::None;
                self.core.shutdown();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }

        // Visibility / geometry from the state machine.
        let kind = self.core.view_kind();
        let content = self.core.animated_size(now);
        if self.core.hidden && self.dialog == Dialog::None {
            self.parking = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if !self.core.hidden {
            self.update_geometry(ppp, content);
        }

        // Fade animation target.
        let target_opacity = if kind == ViewKind::Idle { IDLE_OPACITY } else { 1.0 };
        if (target_opacity - self.last_opacity_target).abs() > 0.001 {
            let elapsed = now.saturating_duration_since(self.fade_start).as_secs_f32() * 1000.0;
            let t = (elapsed / FADE_MS).clamp(0.0, 1.0);
            self.fade_from = self.fade_from + (self.fade_to - self.fade_from) * t;
            self.fade_to = target_opacity;
            self.fade_start = now;
            self.last_opacity_target = target_opacity;
        }

        // Repaint scheduling: 60 fps only while animating; none when hidden idle.
        match self.core.state {
            crate::app::State::Listening | crate::app::State::Processing => {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            _ => {
                if let Some(wait) = self.core.next_wakeup(now) {
                    ctx.request_repaint_after(wait);
                }
            }
        }
        let elapsed = now.saturating_duration_since(self.fade_start).as_secs_f32() * 1000.0;
        if elapsed < FADE_MS {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        let size_elapsed = now.saturating_duration_since(self.core.size_anim_start).as_secs_f32() * 1000.0;
        if size_elapsed < SIZE_ANIM_MS {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Painting: overlay pill on the root viewport, dialogs in their own viewports.
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let ctx = ui.ctx().clone();
        let kind = self.core.view_kind();
        let content = self.core.animated_size(now);
        if !self.core.hidden {
            self.paint_overlay(ui, now, kind, content);
        }

        let exit_after = self.exit_after_dialogs;
        match self.dialog {
            Dialog::None => {}
            Dialog::Settings => self.show_settings_dialog(&ctx),
            Dialog::History => self.show_history_dialog(&ctx),
        }
        if exit_after && self.dialog == Dialog::None {
            self.core.shutdown();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

// One eframe session owns the OpenGL renderer. Closing that session destroys
// its resources, while the same AppCore keeps the tray, hotkeys and STT alive.
struct DesktopSession {
    app: Option<S2TApp>,
    parked: Rc<RefCell<Option<AppCore>>>,
}

impl eframe::App for DesktopSession {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.app {
            app.logic(ctx, frame);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.app {
            app.ui(ui, frame);
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.app.as_ref().map_or([0.0; 4], |app| app.clear_color(visuals))
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(mut app) = self.app.take() {
            if app.parking {
                *self.parked.borrow_mut() = Some(app.core);
            } else {
                app.core.shutdown();
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub fn run_desktop(options: eframe::NativeOptions) -> eframe::Result {
    let (wake_tx, wake_rx) = mpsc::sync_channel(1);
    let active_ctx = Arc::new(Mutex::new(None::<egui::Context>));
    let notifier: Notifier = {
        let active_ctx = active_ctx.clone();
        Arc::new(move || {
            let _ = wake_tx.try_send(());
            let ctx = active_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        })
    };
    let mut core = AppCore::new(notifier);
    core.hidden = !core.settings.always_show_overlay;
    let mut open_model_setup = core.needs_local_model();

    loop {
        // Drain before ticking. Any event arriving after this point can still
        // deliver a wake, even during the handoff from eframe to this loop.
        let _ = wake_rx.try_recv();
        let now = Instant::now();
        let mut actions = core.tick(now);
        actions.open_settings |= std::mem::take(&mut open_model_setup);
        if actions.quit {
            core.shutdown();
            return Ok(());
        }
        if core.hidden && !actions.open_settings && !actions.open_history {
            match core.next_wakeup(Instant::now()) {
                Some(timeout) => {
                    let _ = wake_rx.recv_timeout(timeout);
                }
                None => {
                    let _ = wake_rx.recv();
                }
            }
            continue;
        }

        let parked = Rc::new(RefCell::new(None));
        let session_context = active_ctx.clone();
        let parked_for_session = parked.clone();
        let result = eframe::run_native(
            crate::branding::APP_NAME,
            options.clone(),
            Box::new(move |cc| {
                *session_context.lock().unwrap_or_else(|e| e.into_inner()) = Some(cc.egui_ctx.clone());
                Ok(Box::new(DesktopSession {
                    app: Some(S2TApp::new(cc, core, actions)),
                    parked: parked_for_session,
                }))
            }),
        );
        *active_ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        result?;
        let Some(restored) = parked.borrow_mut().take() else {
            return Ok(());
        };
        core = restored;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveform_heights_follow_prd_formula() {
        let heights = waveform_heights(1.0, 0.0);
        for (i, got) in heights.iter().enumerate() {
            let w = 1.0 - 0.6 * (i as f32 - 5.0).abs() / 5.0;
            let expected = 4.0 + 18.0 * w * (0.75 + 0.25 * (0.7 * i as f32).sin());
            assert!((got - expected).abs() < 1e-5, "bar {i}: {got} vs {expected}");
        }
        assert!(heights.iter().cloned().fold(f32::MIN, f32::max) <= 22.0);
        let silent = waveform_heights(0.0, 1.23);
        assert!(silent.iter().all(|h| (h - 4.0).abs() < 1e-6));
    }

    #[test]
    fn cloud_mode_requires_https_api_url_before_save() {
        let mut settings = Settings::default();
        assert_eq!(stt_settings_notice(&settings), None);
        settings.stt_mode = "cloud".to_string();
        assert_eq!(stt_settings_notice(&settings).as_deref(), Some("Enter the API URL"));
        settings.stt_api_url = "   ".to_string();
        assert_eq!(stt_settings_notice(&settings).as_deref(), Some("Enter the API URL"));
        for invalid in ["http://example.invalid", "https://"] {
            settings.stt_api_url = invalid.to_string();
            assert_eq!(stt_settings_notice(&settings).as_deref(), Some("Enter a valid HTTPS API URL"));
        }
        settings.stt_api_url = "https://example.invalid".to_string();
        assert_eq!(stt_settings_notice(&settings).as_deref(), Some("Enter the API token"));
        settings.stt_api_token = "   ".to_string();
        assert_eq!(stt_settings_notice(&settings).as_deref(), Some("Enter the API token"));
        settings.stt_api_token = "example-test-token".to_string();
        assert_eq!(stt_settings_notice(&settings), None);
        settings.stt_api_url = "https://name:secret@example.invalid".to_string();
        let error = stt_settings_notice(&settings).expect("reject URL user info");
        assert!(!error.contains("secret"));
        settings.stt_mode = "local".to_string();
        settings.stt_api_url.clear();
        assert_eq!(stt_settings_notice(&settings), None);
    }

    #[test]
    fn local_mode_uses_builtin_or_validated_loopback_server() {
        let mut settings = Settings::default();
        assert_eq!(stt_settings_notice(&settings), None);
        settings.stt_local_url = "http://127.0.0.1:8000".to_string();
        assert_eq!(stt_settings_notice(&settings), None);
        settings.stt_local_url = "https://example.invalid".to_string();
        assert!(stt_settings_notice(&settings).is_some());
        settings.stt_local_url.clear();
        assert_eq!(stt_settings_notice(&settings), None);
    }

    #[test]
    fn view_sizes_match_prd() {
        assert_eq!(ViewKind::Idle.size(), (40.0, 10.0));
        assert_eq!(ViewKind::Hover.size(), (120.0, 32.0));
        assert_eq!(ViewKind::Listening.size(), (132.0, 36.0));
        assert_eq!(ViewKind::HandsFree.size(), (176.0, 36.0));
        assert_eq!(ViewKind::Processing.size(), (96.0, 36.0));
        assert_eq!(ViewKind::Done.size(), (44.0, 36.0));
        assert_eq!(ViewKind::Error.size(), (240.0, 36.0));
    }
}


