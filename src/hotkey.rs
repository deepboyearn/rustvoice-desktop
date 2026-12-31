//! Global hotkeys: pure state logic (unit tested) + Win32 low-level keyboard hook.

use crate::config::{HotkeyConfig, MOD_ALT, MOD_CTRL, MOD_SHIFT};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;

pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    StartHold,
    Release,
    Discard,
    DiscardTap,
    ToggleStart,
    Stop,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Hold,
    HandsFree,
}

fn modifier_token(vk: u32) -> Option<u8> {
    match vk {
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Some(MOD_SHIFT),
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Some(MOD_CTRL),
        VK_MENU | VK_LMENU | VK_RMENU => Some(MOD_ALT),
        _ => None,
    }
}

/// Milliseconds timestamp (monotonic, caller supplied).
#[derive(Debug, Clone)]
pub struct HotkeyLogic {
    config: HotkeyConfig,
    pub mode: Option<Mode>,
    ptt_down: bool,
    ptt_down_ms: f64,
    other_key_during_hold: bool,
    hf_from_this_press: bool,
    last_tap_up_ms: Option<f64>,
    toggle_down: bool,
    held_modifiers: u8,
    /// True between a push-to-talk release and the next key press: lets Esc
    /// cancel the short tail-grace recording that continues after release.
    hold_released: bool,
}

impl HotkeyLogic {
    pub fn new(config: HotkeyConfig) -> Self {
        Self {
            config,
            mode: None,
            ptt_down: false,
            ptt_down_ms: 0.0,
            other_key_during_hold: false,
            hf_from_this_press: false,
            last_tap_up_ms: None,
            toggle_down: false,
            held_modifiers: 0,
            hold_released: false,
        }
    }

    pub fn reset(&mut self) {
        self.mode = None;
        self.ptt_down = false;
        self.other_key_during_hold = false;
        self.hf_from_this_press = false;
        self.last_tap_up_ms = None;
        self.toggle_down = false;
        self.held_modifiers = 0;
        self.hold_released = false;
    }

    /// Returns (commands, swallow).
    pub fn key_down(&mut self, vk: u32, now_ms: f64) -> (Vec<Command>, bool) {
        let mut commands = Vec::new();

        // Esc is the only key allowed to act while the post-release tail is open.
        let released_tail = self.hold_released;
        if vk != VK_ESCAPE {
            self.hold_released = false;
        }

        // Auto-repeat of the toggle key while its combo is held.
        if vk == self.config.toggle_vk && self.toggle_down {
            return (commands, true);
        }

        // Fallback toggle combo (checked before adding this key to modifiers).
        if vk == self.config.toggle_vk
            && !self.toggle_down
            && (self.held_modifiers & self.config.toggle_mods) == self.config.toggle_mods
        {
            self.toggle_down = true;
            if self.mode.is_none() {
                self.mode = Some(Mode::HandsFree);
                self.hf_from_this_press = false;
                self.last_tap_up_ms = None;
                commands.push(Command::ToggleStart);
            } else {
                self.mode = None;
                self.ptt_down = false;
                commands.push(Command::Stop);
            }
            return (commands, true);
        }

        if let Some(token) = modifier_token(vk) {
            self.held_modifiers |= token;
        }

        if vk == self.config.ptt_vk {
            if self.ptt_down {
                return (commands, false); // auto-repeat
            }
            self.ptt_down = true;
            self.ptt_down_ms = now_ms;
            self.other_key_during_hold = false;
            self.hf_from_this_press = false;
            if self.mode == Some(Mode::HandsFree) {
                return (commands, false);
            }
            if let Some(last_up) = self.last_tap_up_ms {
                if now_ms - last_up <= self.config.double_tap_ms as f64 {
                    self.mode = Some(Mode::HandsFree);
                    self.hf_from_this_press = true;
                    self.last_tap_up_ms = None;
                    commands.push(Command::ToggleStart);
                    return (commands, false);
                }
            }
            self.mode = Some(Mode::Hold);
            commands.push(Command::StartHold);
            return (commands, false);
        }

        if vk == VK_ESCAPE && (self.mode.is_some() || released_tail) {
            self.mode = None;
            self.ptt_down = false;
            self.other_key_during_hold = false;
            self.last_tap_up_ms = None;
            self.hold_released = false;
            commands.push(Command::Cancel);
            return (commands, false);
        }

        if self.mode == Some(Mode::Hold) && self.ptt_down {
            self.other_key_during_hold = true;
        }

        (commands, false)
    }

    /// Returns (commands, swallow).
    pub fn key_up(&mut self, vk: u32, now_ms: f64) -> (Vec<Command>, bool) {
        let mut commands = Vec::new();
        if let Some(token) = modifier_token(vk) {
            self.held_modifiers &= !token;
        }

        if vk == self.config.toggle_vk && self.toggle_down {
            self.toggle_down = false;
            return (commands, true);
        }

        if vk == self.config.ptt_vk && self.ptt_down {
            self.ptt_down = false;
            let held_ms = now_ms - self.ptt_down_ms;

            if self.mode == Some(Mode::HandsFree) {
                if self.hf_from_this_press {
                    self.hf_from_this_press = false;
                    return (commands, false);
                }
                self.mode = None;
                self.last_tap_up_ms = None;
                commands.push(Command::Stop);
                return (commands, false);
            }

            if self.mode == Some(Mode::Hold) {
                self.mode = None;
                if self.other_key_during_hold {
                    self.other_key_during_hold = false;
                    self.last_tap_up_ms = None;
                    commands.push(Command::Discard);
                } else if held_ms < self.config.min_press_ms as f64 {
                    self.last_tap_up_ms = Some(now_ms);
                    commands.push(Command::DiscardTap);
                } else {
                    self.last_tap_up_ms = None;
                    self.hold_released = true;
                    commands.push(Command::Release);
                }
            }
        }

        (commands, false)
    }
}

// ---------------------------------------------------------------------------
// Win32 low-level keyboard hook
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN,
        WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    struct HookState {
        logic: HotkeyLogic,
        tx: Sender<Vec<Command>>,
        notify: std::sync::Arc<dyn Fn() + Send + Sync>,
        started: std::time::Instant,
    }

    static HOOK_STATE: OnceLock<Mutex<Option<HookState>>> = OnceLock::new();
    static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
    static RESET_REQUESTED: AtomicBool = AtomicBool::new(false);

    /// Ask the hook thread to reset its in-flight hotkey state (pause/cancel click).
    pub fn request_logic_reset() {
        RESET_REQUESTED.store(true, Ordering::SeqCst);
    }

    fn state() -> &'static Mutex<Option<HookState>> {
        HOOK_STATE.get_or_init(|| Mutex::new(None))
    }

    fn normalize_vk(vk: u32, flags: u32) -> u32 {
        let extended = (flags & 0x01) != 0; // LLKHF_EXTENDED
        if !extended {
            return vk;
        }
        match vk {
            VK_CONTROL => VK_RCONTROL,
            VK_MENU => VK_RMENU,
            other => other,
        }
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == 0 && lparam != 0 {
            let kb = unsafe { *(lparam as *const KBDLLHOOKSTRUCT) };
            let vk = normalize_vk(kb.vkCode, kb.flags);
            let is_down = wparam as u32 == WM_KEYDOWN || wparam as u32 == WM_SYSKEYDOWN;
            let is_up = wparam as u32 == WM_KEYUP || wparam as u32 == WM_SYSKEYUP;
            let mut result: (Vec<Command>, bool) = (Vec::new(), false);
            if let Ok(mut guard) = state().lock() {
                if let Some(hook) = guard.as_mut() {
                    if RESET_REQUESTED.swap(false, Ordering::SeqCst) {
                        hook.logic.reset();
                    }
                    let now_ms = hook.started.elapsed().as_secs_f64() * 1000.0;
                    if is_down {
                        result = hook.logic.key_down(vk, now_ms);
                    } else if is_up {
                        result = hook.logic.key_up(vk, now_ms);
                    }
                    if !result.0.is_empty() {
                        let _ = hook.tx.send(result.0.clone());
                        (hook.notify)();
                    }
                }
            }
            if result.1 {
                return 1;
            }
        }
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    pub struct HookHandle {
        thread_id: u32,
        join: Option<thread::JoinHandle<()>>,
    }

    pub fn start_hook(
        config: HotkeyConfig,
        tx: Sender<Vec<Command>>,
        notify: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Result<HookHandle, String> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let join = thread::Builder::new()
            .name("s2t-keyboard-hook".into())
            .spawn(move || {
                if let Ok(mut guard) = state().lock() {
                    *guard = Some(HookState {
                        logic: HotkeyLogic::new(config),
                        tx,
                        notify,
                        started: std::time::Instant::now(),
                    });
                }
                let hook = unsafe {
                    SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(hook_proc),
                        GetModuleHandleW(std::ptr::null()),
                        0,
                    )
                };
                if hook.is_null() {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    let _ = ready_tx.send(Err(format!("SetWindowsHookExW failed (error {err})")));
                    return;
                }
                HOOK_ACTIVE.store(true, Ordering::SeqCst);
                let _ = ready_tx.send(Ok(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }));
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                loop {
                    let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
                    if ret <= 0 {
                        break;
                    }
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                HOOK_ACTIVE.store(false, Ordering::SeqCst);
                unsafe { UnhookWindowsHookEx(hook) };
                if let Ok(mut guard) = state().lock() {
                    *guard = None;
                }
            })
            .map_err(|e| format!("could not start hook thread: {e}"))?;

        match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(Ok(thread_id)) => Ok(HookHandle {
                thread_id,
                join: Some(join),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("keyboard hook did not start in time".to_string()),
        }
    }

    impl HookHandle {
        pub fn stop(mut self) {
            if self.thread_id != 0 {
                unsafe {
                    PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
                }
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    impl Drop for HookHandle {
        fn drop(&mut self) {
            if self.thread_id != 0 {
                unsafe {
                    PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
                }
                self.thread_id = 0;
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    pub fn is_active() -> bool {
        HOOK_ACTIVE.load(Ordering::SeqCst)
    }
}

#[cfg(target_os = "windows")]
pub use win::{is_active, request_logic_reset, start_hook, HookHandle};

/// Channel pair used between the hook thread and the UI.
pub fn command_channel() -> (Sender<Vec<Command>>, Receiver<Vec<Command>>) {
    mpsc::channel()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PTT: u32 = VK_RCONTROL;
    const TOGGLE_VK: u32 = VK_SPACE;

    fn make_logic() -> HotkeyLogic {
        HotkeyLogic::new(HotkeyConfig {
            ptt_vk: PTT,
            toggle_mods: MOD_CTRL | MOD_SHIFT,
            toggle_vk: TOGGLE_VK,
            double_tap_ms: 350,
            min_press_ms: 250,
        })
    }

    #[test]
    fn hold_long_enough_emits_start_and_release() {
        let mut l = make_logic();
        assert_eq!(l.key_down(PTT, 0.0), (vec![Command::StartHold], false));
        assert_eq!(l.key_up(PTT, 300.0), (vec![Command::Release], false));
    }

    #[test]
    fn short_press_is_ignored() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        assert_eq!(l.key_up(PTT, 100.0), (vec![Command::DiscardTap], false));
        assert!(l.mode.is_none());
    }

    #[test]
    fn repeat_keydown_is_ignored() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        assert_eq!(l.key_down(PTT, 50.0), (vec![], false));
    }

    #[test]
    fn double_tap_starts_hands_free_and_single_tap_stops() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        l.key_up(PTT, 80.0);
        let (cmds, _) = l.key_down(PTT, 200.0);
        assert_eq!(cmds, vec![Command::ToggleStart]);
        assert_eq!(l.key_up(PTT, 250.0), (vec![], false));
        assert_eq!(l.mode, Some(Mode::HandsFree));
        l.key_down(PTT, 1000.0);
        assert_eq!(l.key_up(PTT, 1080.0), (vec![Command::Stop], false));
        assert!(l.mode.is_none());
    }

    #[test]
    fn second_tap_after_interval_is_a_new_short_tap() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        l.key_up(PTT, 80.0);
        l.key_down(PTT, 1000.0);
        assert_eq!(l.mode, Some(Mode::Hold));
        assert_eq!(l.key_up(PTT, 1050.0), (vec![Command::DiscardTap], false));
    }

    #[test]
    fn other_key_while_held_discards() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        l.key_down(0x41, 100.0);
        l.key_up(0x41, 120.0);
        assert_eq!(l.key_up(PTT, 500.0), (vec![Command::Discard], false));
    }

    #[test]
    fn escape_cancels_recording() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        assert_eq!(l.key_down(VK_ESCAPE, 200.0), (vec![Command::Cancel], false));
        assert!(l.mode.is_none());
        assert_eq!(l.key_up(PTT, 500.0), (vec![], false));
    }

    #[test]
    fn escape_after_release_cancels_the_tail_grace() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        assert_eq!(l.key_up(PTT, 400.0), (vec![Command::Release], false));
        // Release already cleared `mode`; Esc must still cancel the short tail
        // recording that continues for STOP_GRACE after the release.
        assert_eq!(l.key_down(VK_ESCAPE, 450.0), (vec![Command::Cancel], false));
        assert_eq!(l.key_down(VK_ESCAPE, 500.0), (vec![], false));
        // After the tail was cancelled, a new press starts a normal recording.
        assert_eq!(l.key_down(PTT, 600.0), (vec![Command::StartHold], false));
    }

    #[test]
    fn fallback_toggle_combo_is_swallowed_and_toggles() {
        let mut l = make_logic();
        assert_eq!(l.key_down(VK_LCONTROL, 0.0), (vec![], false));
        assert_eq!(l.key_down(VK_LSHIFT, 10.0), (vec![], false));
        assert_eq!(l.key_down(TOGGLE_VK, 20.0), (vec![Command::ToggleStart], true));
        assert_eq!(l.key_up(TOGGLE_VK, 50.0), (vec![], true));
        l.key_up(VK_LSHIFT, 60.0);
        l.key_up(VK_LCONTROL, 70.0);
        assert_eq!(l.mode, Some(Mode::HandsFree));

        l.key_down(VK_LCONTROL, 1000.0);
        l.key_down(VK_LSHIFT, 1010.0);
        assert_eq!(l.key_down(TOGGLE_VK, 1020.0), (vec![Command::Stop], true));
        assert!(l.mode.is_none());
    }

    #[test]
    fn space_without_modifiers_is_not_swallowed() {
        let mut l = make_logic();
        assert_eq!(l.key_down(VK_SPACE, 0.0), (vec![], false));
    }

    #[test]
    fn right_ctrl_is_not_swallowed_when_used_as_shortcut() {
        let mut l = make_logic();
        assert_eq!(l.key_down(PTT, 0.0), (vec![Command::StartHold], false));
        assert_eq!(l.key_down(0x41, 100.0), (vec![], false));
        assert_eq!(l.key_up(0x41, 110.0), (vec![], false));
        assert_eq!(l.key_up(PTT, 400.0), (vec![Command::Discard], false));
    }

    #[test]
    fn reset_drops_inflight_state() {
        let mut l = make_logic();
        l.key_down(PTT, 0.0);
        l.reset();
        assert!(l.mode.is_none());
        assert_eq!(l.key_up(PTT, 500.0), (vec![], false));
    }
}

