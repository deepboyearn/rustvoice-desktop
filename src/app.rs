//! Application state machine (Idle -> Listening -> Processing -> Done or Error -> Idle).

use crate::audio::{trim_silence, Recorder};
use crate::config::{self, data_dir, HistoryStore, HotkeyConfig, Settings};
use crate::hotkey::{self, Command, HookHandle, Mode};
use crate::inserter::insert_text;
use crate::sound::play_sound;
use crate::tray::{self, TrayEvent};
use crate::transcriber::{SpeechTranscriber, SpeechWorkerControl, TranscriptionResult};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DONE_DISPLAY: Duration = Duration::from_millis(600);
pub const ERROR_DISPLAY: Duration = Duration::from_millis(2500);
pub const IDLE_HIDE: Duration = Duration::from_secs(10);
const MODEL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// After the key is released (or Stop is pressed) the microphone keeps capturing
/// for this long before the stream is dropped, so the tail of the last word is
/// not lost. The UI stays responsive; Cancel/Discard still stop immediately.
pub const STOP_GRACE: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Listening,
    Processing,
    Done,
    Error,
}

/// What the overlay should draw right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Idle,
    Hover,
    Listening,
    HandsFree,
    Processing,
    Done,
    Error,
}

impl ViewKind {
    /// Content size (logical px) from the PRD design table.
    pub fn size(self) -> (f32, f32) {
        match self {
            ViewKind::Idle => (40.0, 10.0),
            ViewKind::Hover => (120.0, 32.0),
            ViewKind::Listening => (132.0, 36.0),
            ViewKind::HandsFree => (176.0, 36.0),
            ViewKind::Processing => (96.0, 36.0),
            ViewKind::Done => (44.0, 36.0),
            ViewKind::Error => (240.0, 36.0),
        }
    }
}

pub type Notifier = Arc<dyn Fn() + Send + Sync>;

/// The selected settings identify exactly one backend. Never fall back from an
/// explicitly configured HTTP backend to a different destination or the worker.
#[derive(Clone, PartialEq, Eq)]
enum SttBackend {
    BuiltIn,
    Http {
        base_url: String,
        token: String,
        cloud: bool,
    },
}

impl SttBackend {
    fn selected(settings: &Settings) -> Self {
        let cloud = settings.stt_mode == "cloud";
        let base_url = if cloud {
            settings.stt_api_url.trim()
        } else {
            settings.stt_local_url.trim()
        };
        if !cloud && base_url.is_empty() {
            Self::BuiltIn
        } else {
            Self::Http {
                base_url: base_url.to_string(),
                token: settings.stt_api_token.clone(),
                cloud,
            }
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::BuiltIn => Ok(()),
            Self::Http { base_url, token, cloud } => {
                if *cloud && base_url.is_empty() {
                    return Err("API URL missing \u{2014} check Settings".to_string());
                }
                crate::stt_http::validate_endpoint(base_url, token, *cloud)
            }
        }
    }
}

fn stt_settings_changed(old: &Settings, new: &Settings) -> bool {
    old.stt_mode != new.stt_mode
        || old.model_dir != new.model_dir
        || old.keep_model_loaded != new.keep_model_loaded
        || old.stt_local_url != new.stt_local_url
        || old.stt_api_url != new.stt_api_url
        || old.stt_api_token != new.stt_api_token
}

fn current_epoch(active: u64, received: u64) -> bool {
    active == received
}

fn foreground_window_id() -> usize {
    #[cfg(target_os = "windows")]
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as usize
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

/// The long cloud round trip must not paste into a different foreground app.
/// None means the original local path, whose insertion behavior is unchanged.
fn cloud_target_still_current(captured: Option<usize>, foreground: usize) -> bool {
    match captured {
        None => true,
        Some(target) => target != 0 && target == foreground,
    }
}

struct ModelMsg {
    epoch: u64,
    result: Result<(String, String), String>,
}

/// Start a model load for a particular backend epoch. Metadata and completion
/// are tagged so even Local -> Cloud -> Local cannot accept an obsolete load.
fn spawn_model_load(
    model: Arc<Mutex<Option<SpeechTranscriber>>>,
    control: Arc<SpeechWorkerControl>,
    epoch: u64,
    dir: PathBuf,
    model_tx: Sender<ModelMsg>,
    notify: Notifier,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("s2t-model-load".into())
        .spawn(move || {
            let result = SpeechTranscriber::load_controlled(&dir, control.clone()).and_then(|t| {
                if control.is_cancelled() {
                    return Err("Speech model load cancelled".to_string());
                }
                let metadata = (t.device_name.clone(), t.compute_type.clone());
                let mut guard = model.lock().map_err(|_| "Speech model unavailable".to_string())?;
                if control.is_cancelled() {
                    return Err("Speech model load cancelled".to_string());
                }
                *guard = Some(t);
                Ok(metadata)
            });
            if !control.is_cancelled() {
                if let Err(e) = &result {
                    crate::log::error("s2t", &format!("Model load failed: {e}"));
                }
                let _ = model_tx.send(ModelMsg { epoch, result });
                notify();
            }
        })
        .map(|_| ())
        .map_err(|_| "Could not start speech model loader".to_string())
}

enum WorkerMsg {
    Done(u64, Result<TranscriptionResult, String>),
}

/// What a click on the overlay icon does in the current state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayClick {
    Start,
    Stop,
    Ignore,
}

pub fn overlay_click_action(state: State, paused: bool, stop_pending: bool) -> OverlayClick {
    if paused || stop_pending {
        return OverlayClick::Ignore;
    }
    match state {
        State::Idle => OverlayClick::Start,
        State::Listening => OverlayClick::Stop,
        State::Processing | State::Done | State::Error => OverlayClick::Ignore,
    }
}

#[derive(Debug, Default)]
pub struct UiActions {
    pub open_settings: bool,
    pub open_history: bool,
    pub quit: bool,
}

pub struct AppCore {
    pub settings: Settings,
    pub history: HistoryStore,
    pub model_dir: PathBuf,
    pub recorder: Recorder,
    model: Arc<Mutex<Option<SpeechTranscriber>>>,
    /// Each backend change retires this epoch and its worker, without blocking
    /// on the old model mutex or accepting late inference results.
    backend_epoch: u64,
    worker_control: Arc<SpeechWorkerControl>,
    cloud_target: Option<usize>,
    model_load_started: Option<Instant>,
    pending_speech: Option<Vec<f32>>,
    pub model_ready: bool,
    pub model_status: String,
    pub state: State,
    pub mode: Mode,
    pub paused: bool,
    pub message: String,
    pub hidden: bool,
    pub hovered: bool,
    state_since: Instant,
    until: Option<Instant>,
    /// Set when the user releases the push-to-talk key / presses Stop: the
    /// recording continues until this instant (`STOP_GRACE`) and then finishes.
    stop_deadline: Option<Instant>,
    shown_since: Option<Instant>,
    idle_since: Instant,
    /// Size animation state: (from_w, from_h, to_w, to_h, start time)
    size_from: (f32, f32),
    pub size_anim_start: Instant,
    pub smooth: f32,
    pub anim_t: f32,
    pub dbfs: f32,
    level_peak: f32,
    last_frame: Instant,
    worker_tx: Sender<WorkerMsg>,
    worker_rx: Receiver<WorkerMsg>,
    model_tx: Sender<ModelMsg>,
    model_rx: Receiver<ModelMsg>,
    cmd_rx: Receiver<Vec<Command>>,
    cmd_tx: Sender<Vec<Command>>,
    tray_rx: Receiver<TrayEvent>,
    notifier: Notifier,
    hook: Option<HookHandle>,
    pub hook_ok: bool,
}

impl AppCore {
    /// Build the core, start the tray and install the hotkey hook.
    pub fn new(notifier: Notifier) -> Self {
        let settings = Settings::load(None);
        let history = HistoryStore::new(Some(data_dir()), config::HISTORY_LIMIT);
        let model_dir = crate::transcriber::default_model_dir();

        let (worker_tx, worker_rx) = mpsc::channel();
        let (model_tx, model_rx) = mpsc::channel::<ModelMsg>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Vec<Command>>();
        let model: Arc<Mutex<Option<SpeechTranscriber>>> = Arc::new(Mutex::new(None));

        // Tray: forward events into a channel that wakes the UI.
        let (tray_fwd_tx, tray_fwd_rx) = mpsc::channel::<TrayEvent>();
        match tray::start_tray() {
            Ok(handle) => {
                let notify = notifier.clone();
                std::thread::Builder::new()
                    .name("s2t-tray-forward".into())
                    .spawn(move || {
                        while let Ok(ev) = handle.rx.recv() {
                            let _ = tray_fwd_tx.send(ev);
                            notify();
                        }
                    })
                    .ok();
            }
            Err(e) => crate::log::error("s2t", &format!("Tray unavailable: {e}")),
        }

        let now = Instant::now();
        let mut core = Self {
            recorder: Recorder::new(settings.microphone.clone()),
            settings,
            history,
            model_dir,
            model,
            backend_epoch: 0,
            worker_control: Arc::new(SpeechWorkerControl::default()),
            cloud_target: None,
            model_load_started: None,
            pending_speech: None,
            model_ready: false,
            model_status: String::new(),
            state: State::Idle,
            mode: Mode::Hold,
            paused: false,
            message: String::new(),
            hidden: false,
            hovered: false,
            state_since: now,
            until: None,
            stop_deadline: None,
            shown_since: None,
            idle_since: now,
            size_from: ViewKind::Idle.size(),
            size_anim_start: now,
            smooth: 0.0,
            anim_t: 0.0,
            dbfs: -120.0,
            level_peak: -120.0,
            last_frame: now,
            worker_tx,
            worker_rx,
            model_tx,
            model_rx,
            cmd_rx,
            cmd_tx,
            tray_rx: tray_fwd_rx,
            notifier,
            hook: None,
            hook_ok: false,
        };
        core.configure_backend(now);
        core.install_hook();
        core
    }

    fn set_backend_status(&mut self, ready: bool, status: &str) {
        self.model_ready = ready;
        self.model_status = status.to_string();
        tray::set_model_status(status);
        self.wake();
    }

    fn configure_backend(&mut self, now: Instant) {
        let backend = SttBackend::selected(&self.settings);
        if let Err(e) = backend.validate() {
            self.set_backend_status(false, &e);
            self.show_error(&e, now);
            return;
        }
        match backend {
            SttBackend::BuiltIn => {
                if !crate::transcriber::worker_runtime_available() {
                    self.set_backend_status(false, "Set up the speech runtime in Settings");
                } else if !self.model_dir.join("model.bin").is_file() {
                    self.set_backend_status(false, "Choose a local model in Settings");
                } else if self.settings.keep_model_loaded {
                    if let Err(error) = self.warm_local_model(now) {
                        self.set_backend_status(false, &error);
                    }
                } else {
                    self.set_backend_status(false, "Local model on standby");
                }
            }
            SttBackend::Http { cloud, .. } => {
                // Do not instantiate the built-in Python worker for either API
                // backend. Connection errors are reported on transcription.
                self.set_backend_status(
                    true,
                    if cloud { "Ready \u{2014} cloud API" } else { "Ready \u{2014} local API" },
                );
            }
        }
    }

    pub fn refresh_runtime(&mut self, now: Instant) {
        if self.model_load_started.is_none() && !self.model_ready {
            self.configure_backend(now);
        }
    }

    pub fn needs_local_model(&self) -> bool {
        matches!(SttBackend::selected(&self.settings), SttBackend::BuiltIn)
            && (!self.model_dir.join("model.bin").is_file() || !crate::transcriber::worker_runtime_available())
    }

    fn warm_local_model(&mut self, now: Instant) -> Result<(), String> {
        if self.model_ready || self.model_load_started.is_some() {
            return Ok(());
        }
        spawn_model_load(
            self.model.clone(),
            self.worker_control.clone(),
            self.backend_epoch,
            self.model_dir.clone(),
            self.model_tx.clone(),
            self.notifier.clone(),
        )?;
        self.model_load_started = Some(now);
        self.set_backend_status(false, "Warming up speech model…");
        Ok(())
    }

    fn model_idle_deadline(&self) -> Option<Instant> {
        (!self.settings.keep_model_loaded
            && self.state == State::Idle
            && (self.model_ready || self.model_load_started.is_some())
            && matches!(SttBackend::selected(&self.settings), SttBackend::BuiltIn))
        .then(|| self.state_since + MODEL_IDLE_TIMEOUT)
    }

    fn retire_backend(&mut self) {
        self.model_load_started = None;
        self.pending_speech = None;
        self.backend_epoch = self.backend_epoch.wrapping_add(1);
        // Cancels or kills any old local worker even while it is starting or
        // transcribing. An already-sent HTTP request cannot be recalled, but
        // its response is discarded and cannot insert text.
        self.worker_control.cancel();
        self.worker_control = Arc::new(SpeechWorkerControl::default());
        let old_model = std::mem::replace(&mut self.model, Arc::new(Mutex::new(None)));
        // Dropping a SpeechTranscriber reaps its child. Never do that under an
        // old model mutex on the UI thread.
        let _ = std::thread::Builder::new()
            .name("s2t-retire-model".into())
            .spawn(move || drop(old_model));
    }

    fn wake(&self) {
        (self.notifier)();
    }

    fn install_hook(&mut self) {
        if let Some(hook) = self.hook.take() {
            hook.stop();
        }
        let config = HotkeyConfig::from_settings(&self.settings);
        match hotkey::start_hook(config, self.cmd_tx.clone(), self.notifier.clone()) {
            Ok(handle) => {
                self.hook = Some(handle);
                self.hook_ok = true;
                crate::log::info(
                    "s2t",
                    &format!(
                        "Hotkeys installed: {} push-to-talk, {} toggle",
                        self.settings.push_to_talk_key, self.settings.toggle_hotkey
                    ),
                );
            }
            Err(e) => {
                self.hook_ok = false;
                crate::log::error("s2t", &format!("Could not install keyboard hook: {e}"));
            }
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(hook) = self.hook.take() {
            hook.stop();
        }
        self.recorder.discard();
        self.retire_backend();
    }

    // -- view helpers -------------------------------------------------------
    pub fn view_kind(&self) -> ViewKind {
        match self.state {
            State::Idle => {
                if self.hovered && !self.hidden {
                    ViewKind::Hover
                } else {
                    ViewKind::Idle
                }
            }
            State::Listening => {
                if self.mode == Mode::HandsFree {
                    ViewKind::HandsFree
                } else {
                    ViewKind::Listening
                }
            }
            State::Processing => ViewKind::Processing,
            State::Done => ViewKind::Done,
            State::Error => ViewKind::Error,
        }
    }

    pub fn dbfs(&self) -> f32 {
        self.dbfs
    }

    pub fn idle_hide_deadline(&self) -> Option<Instant> {
        if self.state == State::Idle && !self.hidden && !self.hovered {
            Some(self.idle_since + IDLE_HIDE)
        } else {
            None
        }
    }

    pub fn hover_text(&self) -> String {
        self.settings.hover_text()
    }

    /// Current animated content size (logical px).
    pub fn animated_size(&self, now: Instant) -> (f32, f32) {
        let to = self.view_kind().size();
        let elapsed = now.saturating_duration_since(self.size_anim_start);
        let total = Duration::from_millis(180);
        if elapsed >= total || self.size_from == to {
            return to;
        }
        let t = elapsed.as_secs_f32() / total.as_secs_f32();
        // ease-out cubic
        let e = 1.0 - (1.0 - t).powi(3);
        (
            self.size_from.0 + (to.0 - self.size_from.0) * e,
            self.size_from.1 + (to.1 - self.size_from.1) * e,
        )
    }

    fn set_state(&mut self, state: State, now: Instant, message: &str) {
        let old_view = self.view_kind();
        let old_size = self.animated_size(now);
        self.state = state;
        self.message = message.to_string();
        self.state_since = now;
        self.until = None;
        let new_view = self.view_kind();
        if new_view != old_view {
            self.size_from = old_size;
            self.size_anim_start = now;
        }
        if state != State::Idle {
            self.hidden = false;
            self.shown_since = None;
        } else {
            self.idle_since = now;
        }
        self.wake();
    }

    fn return_to_idle(&mut self, now: Instant) {
        self.set_state(State::Idle, now, "");
    }

    fn show_error(&mut self, message: &str, now: Instant) {
        self.set_state(State::Error, now, message);
        self.until = Some(now + ERROR_DISPLAY);
    }

    // -- commands -----------------------------------------------------------
    fn handle_command(&mut self, command: Command, now: Instant) {
        match command {
            Command::StartHold => self.start_recording(Mode::Hold, now),
            Command::ToggleStart => self.start_recording(Mode::HandsFree, now),
            Command::Release => {
                if self.state == State::Listening && self.mode == Mode::Hold {
                    self.schedule_stop(now);
                }
            }
            Command::Stop => {
                if self.state == State::Listening {
                    self.schedule_stop(now);
                }
            }
            Command::DiscardTap => {
                // Only a short tap of a push-to-talk recording discards it; a
                // stray tap during the 350 ms tail grace or during a hands-free /
                // click-started recording must not cancel it.
                if self.state == State::Listening && self.mode == Mode::Hold && self.stop_deadline.is_none() {
                    self.abort_recording(now);
                }
            }
            Command::Discard | Command::Cancel => {
                if self.state == State::Listening {
                    self.abort_recording(now);
                }
            }
        }
    }

    fn start_recording(&mut self, mode: Mode, now: Instant) {
        if self.paused || self.state != State::Idle {
            return;
        }
        let local = matches!(SttBackend::selected(&self.settings), SttBackend::BuiltIn);
        if !local && !self.model_ready {
            let status = self.model_status.clone();
            self.show_error(&status, now);
            return;
        }
        if local && !crate::transcriber::worker_runtime_available() {
            self.show_error("Set up the speech runtime in Settings", now);
            return;
        }
        if local && !self.model_dir.join("model.bin").is_file() {
            self.show_error("Choose a local model in Settings", now);
            return;
        }
        self.recorder.device_name = self.settings.microphone.clone();
        if let Err(e) = self.recorder.start() {
            crate::log::warn("s2t", &format!("Microphone unavailable: {e}"));
            self.show_error("Microphone not available \u{2014} check Settings", now);
            self.play("error");
            return;
        }
        if local {
            if let Err(error) = self.warm_local_model(now) {
                self.recorder.discard();
                self.set_backend_status(false, &error);
                self.show_error(&error, now);
                return;
            }
        }
        self.cloud_target = if self.settings.stt_mode == "cloud" {
            Some(foreground_window_id())
        } else {
            None
        };
        self.mode = mode;
        self.stop_deadline = None;
        self.level_peak = -120.0;
        self.smooth = 0.0;
        self.anim_t = 0.0;
        self.last_frame = now;
        if !self.history.entries.is_empty() {
            self.history.clear();
        }
        self.set_state(State::Listening, now, "");
        if mode == Mode::Hold {
            self.play("start");
        }
    }

    /// Click / tap on the overlay icon: start recording when idle, stop and
    /// transcribe when recording. Clicks are ignored while processing, paused,
    /// during the tail grace, or while an error/done message is showing.
    pub fn overlay_click(&mut self, now: Instant) -> bool {
        self.wake();
        match overlay_click_action(self.state, self.paused, self.stop_deadline.is_some()) {
            OverlayClick::Start => {
                // Let the keyboard hook drop any half-finished hold state so a
                // later Right Ctrl press still behaves normally.
                hotkey::request_logic_reset();
                self.start_recording(Mode::HandsFree, now);
                true
            }
            OverlayClick::Stop => {
                hotkey::request_logic_reset();
                self.schedule_stop(now);
                true
            }
            OverlayClick::Ignore => false,
        }
    }

    /// Key release / Stop: keep capturing for `STOP_GRACE` ms, then finish in `tick`.
    fn schedule_stop(&mut self, now: Instant) {
        if self.state == State::Listening && self.stop_deadline.is_none() {
            self.stop_deadline = Some(now + STOP_GRACE);
        }
    }

    fn abort_recording(&mut self, now: Instant) {
        self.stop_deadline = None;
        self.recorder.discard();
        self.cloud_target = None;
        self.mode = Mode::Hold;
        self.dbfs = -120.0;
        self.smooth = 0.0;
        self.return_to_idle(now);
    }

    fn finish_recording(&mut self, now: Instant) {
        self.stop_deadline = None;
        let audio = self.recorder.stop();
        crate::log::info(
            "s2t",
            &format!(
                "Captured {:.2}s audio; waveform meter peak {:.1} dBFS",
                audio.as_ref().map(|a| a.len() as f32 / config::SAMPLE_RATE as f32).unwrap_or(0.0),
                self.level_peak
            ),
        );
        let Some(audio) = audio else {
            self.return_to_idle(now);
            return;
        };
        if audio.is_empty() {
            self.return_to_idle(now);
            return;
        }
        let Some(trimmed) = trim_silence(&audio, config::SAMPLE_RATE) else {
            crate::log::info("s2t", "No speech detected; nothing inserted");
            self.return_to_idle(now);
            return;
        };
        let speech = trimmed.audio;
        crate::log::info(
            "s2t",
            &format!(
                "VAD trimmed {:.2}s from start, {:.2}s from end; kept {:.2}s for transcription",
                trimmed.trimmed_start_s,
                trimmed.trimmed_end_s,
                speech.len() as f32 / config::SAMPLE_RATE as f32
            ),
        );
        if speech.is_empty() {
            self.return_to_idle(now);
            return;
        }
        let was_hold = self.mode == Mode::Hold;
        self.set_state(State::Processing, now, "");
        if was_hold {
            self.play("stop");
        }

        if matches!(SttBackend::selected(&self.settings), SttBackend::BuiltIn)
            && self.model_load_started.is_some()
        {
            self.pending_speech = Some(speech);
            return;
        }
        self.submit_speech(speech, now);
    }

    fn submit_speech(&mut self, speech: Vec<f32>, now: Instant) {
        // Snapshot the selected backend for this recording. A later Settings
        // change retires the epoch; it must never reroute captured speech.
        let model = self.model.clone();
        let control = self.worker_control.clone();
        let epoch = self.backend_epoch;
        let backend = SttBackend::selected(&self.settings);
        let tx = self.worker_tx.clone();
        let notify = self.notifier.clone();
        if std::thread::Builder::new()
            .name("s2t-transcribe".into())
            .spawn(move || {
                if control.is_cancelled() {
                    return;
                }
                let result = match backend {
                    SttBackend::BuiltIn => match model.lock() {
                        Ok(mut guard) => match guard.as_mut() {
                            Some(transcriber) if !control.is_cancelled() => {
                                transcriber.transcribe(&speech)
                            }
                            _ => Err("speech model unavailable".to_string()),
                        },
                        Err(_) => Err("speech model unavailable".to_string()),
                    },
                    SttBackend::Http { base_url, token, cloud } => {
                        if control.is_cancelled() {
                            return;
                        }
                        crate::stt_http::transcribe_with_cancel(
                            &base_url,
                            &token,
                            &speech,
                            cloud,
                            || control.is_cancelled(),
                        )
                    }
                };
                if !control.is_cancelled() {
                    let _ = tx.send(WorkerMsg::Done(epoch, result));
                    notify();
                }
            })
            .is_err()
        {
            self.on_transcription(Err("Could not start transcription worker".to_string()), now);
        }
    }

    fn on_transcription(&mut self, result: Result<TranscriptionResult, String>, now: Instant) {
        if self.state != State::Processing {
            return;
        }
        let cloud_target = self.cloud_target.take();
        match result {
            Err(e) => {
                crate::log::warn("s2t", &format!("Transcription failed: {e}"));
                self.show_error("Transcription failed \u{2014} see log", now);
                self.until = Some(now + ERROR_DISPLAY);
                self.play("error");
            }
            Ok(res) => {
                let text = res.text.trim().to_string();
                crate::log::info(
                    "s2t",
                    &format!(
                        "Transcribed {:.2}s audio in {:.2}s on {} ({} chunk(s)); {} chars",
                        res.audio_seconds,
                        res.elapsed_seconds,
                        res.device,
                        res.chunks,
                        text.chars().count()
                    ),
                );
                if text.is_empty() {
                    self.return_to_idle(now);
                    return;
                }
                self.history.add(&text);
                if !cloud_target_still_current(cloud_target, foreground_window_id()) {
                    crate::log::warn("s2t", "Cloud transcription target changed; result available in History");
                    self.show_error("Target changed \u{2014} see History", now);
                    self.play("error");
                    return;
                }
                let insert_result = insert_text(&text);
                if insert_result.ok {
                    self.set_state(State::Done, now, "");
                    self.until = Some(now + DONE_DISPLAY);
                    self.play("done");
                } else {
                    crate::log::warn("s2t", &format!("Insertion failed: {}", insert_result.message));
                    self.show_error("Paste blocked \u{2014} text copied to clipboard", now);
                    self.until = Some(now + ERROR_DISPLAY);
                    self.play("error");
                }
            }
        }
    }

    fn play(&self, kind: &str) {
        if self.settings.sound_enabled {
            play_sound(kind);
        }
    }

    // -- settings -----------------------------------------------------------
    /// Apply new settings from the dialog; returns an error message if the startup entry failed.
    pub fn apply_settings(&mut self, mut updated: Settings, now: Instant) -> Option<String> {
        if updated.stt_mode != "local" && updated.stt_mode != "cloud" {
            updated.stt_mode = "local".to_string();
        }
        // Validate before saving or modifying the active backend, including
        // callers outside the Settings UI.
        if let Err(e) = SttBackend::selected(&updated).validate() {
            return Some(e);
        }
        let previous = self.settings.clone();
        if updated.model_dir != previous.model_dir {
            if let Some(folder) = &updated.model_dir {
                if let Err(error) = crate::model_files::validate_model(folder) {
                    return Some(error);
                }
            }
        }
        let backend_changed = stt_settings_changed(&previous, &updated);
        let mut failure = None;
        if updated.launch_at_startup != previous.launch_at_startup {
            let command = crate::winutil::startup_command();
            if let Err(e) = crate::winutil::set_launch_at_startup(updated.launch_at_startup, &command) {
                crate::log::error("s2t", &format!("Could not update startup entry: {e}"));
                failure = Some("Could not update the Windows startup entry.".to_string());
            }
        }
        let mut saved = updated;
        if failure.is_some() {
            saved.launch_at_startup = previous.launch_at_startup;
        }
        if let Err(e) = saved.save(None) {
            crate::log::error("s2t", &format!("Could not save settings: {e}"));
            // Do not activate a backend whose settings could not be saved.
            // In particular, an unexpected cloud configuration must not start
            // receiving microphone audio after Settings reports a save error.
            return Some("Could not save settings to %APPDATA%\\S2T.".to_string());
        }
        self.settings = saved;
        self.model_dir = crate::transcriber::default_model_dir();
        self.recorder.device_name = self.settings.microphone.clone();
        if self.state == State::Listening {
            self.abort_recording(now);
        }
        if backend_changed {
            hotkey::request_logic_reset();
            self.cloud_target = None;
            if self.state != State::Idle {
                self.return_to_idle(now);
            }
            self.retire_backend();
            self.configure_backend(now);
        }
        self.install_hook();
        let old_size = self.animated_size(now);
        self.size_from = old_size;
        self.size_anim_start = now;
        self.wake();
        failure
    }

    /// Overlay Cancel/Stop buttons reuse the same transitions as Esc/hotkey.
    pub fn abort_from_ui(&mut self, now: Instant) {
        if self.state == State::Listening {
            self.abort_recording(now);
        }
    }

    /// Stop button: same 350 ms tail grace as a key release.
    pub fn finish_from_ui(&mut self, now: Instant) {
        if self.state == State::Listening {
            self.schedule_stop(now);
        }
    }

    // -- per-frame update ---------------------------------------------------
    /// Poll channels, run timers and animation; call once per UI frame.
    pub fn tick(&mut self, now: Instant) -> UiActions {
        let mut actions = UiActions::default();

        // Hotkey commands.
        while let Ok(commands) = self.cmd_rx.try_recv() {
            for command in commands {
                self.handle_command(command, now);
            }
        }
        // Model load result (the old worker may finish after a mode switch).
        while let Ok(ModelMsg { epoch, result }) = self.model_rx.try_recv() {
            if !current_epoch(self.backend_epoch, epoch) {
                continue;
            }
            let warmup = self.model_load_started.take();
            match result {
                Ok((device, compute)) => {
                    self.set_backend_status(
                        true,
                        &format!("Ready \u{2014} {} {}", device.to_uppercase(), compute),
                    );
                    let seconds = warmup.map_or(0.0, |start| now.saturating_duration_since(start).as_secs_f64());
                    crate::log::info("s2t", &format!("Speech model ready on {device} ({compute}) after {seconds:.2}s"));
                    if let Some(speech) = self.pending_speech.take() {
                        self.submit_speech(speech, now);
                    }
                }
                Err(error) => {
                    self.pending_speech = None;
                    if self.state == State::Listening {
                        self.abort_recording(now);
                    }
                    self.set_backend_status(false, "Could not load local model");
                    self.show_error(&error, now);
                }
            }
        }
        // Do not let an obsolete request insert into a new recording, even if
        // that recording has independently reached Processing.
        while let Ok(WorkerMsg::Done(epoch, result)) = self.worker_rx.try_recv() {
            if current_epoch(self.backend_epoch, epoch) {
                self.on_transcription(result, now);
            }
        }
        // Tray events.
        while let Ok(event) = self.tray_rx.try_recv() {
            match event {
                TrayEvent::PauseToggled(paused) => {
                    self.paused = paused;
                    if paused {
                        if self.state == State::Listening {
                            self.abort_recording(now);
                        }
                        hotkey::request_logic_reset();
                    }
                    crate::log::info("s2t", if paused { "Paused" } else { "Resumed" });
                }
                TrayEvent::Settings => actions.open_settings = true,
                TrayEvent::History => actions.open_history = true,
                TrayEvent::Quit => actions.quit = true,
            }
        }

        // Timed states.
        if let Some(until) = self.until {
            if now >= until && matches!(self.state, State::Done | State::Error) {
                self.until = None;
                self.return_to_idle(now);
            }
        }

        // Listening: waveform animation + 5 minute limit.
        if self.state == State::Listening {
            let dt = now.saturating_duration_since(self.last_frame).as_secs_f32().min(0.1);
            self.last_frame = now;
            self.anim_t += dt;
            let level_dbfs = self.recorder.current_dbfs();
            self.dbfs = level_dbfs;
            if level_dbfs > self.level_peak {
                self.level_peak = level_dbfs;
            }
            let level = ((level_dbfs + 50.0) / 40.0).clamp(0.0, 1.0);
            let factor = if level > self.smooth { 0.5 } else { 0.15 };
            self.smooth += (level - self.smooth) * factor;
            // Still capturing during the 350 ms tail grace; finish once it elapses
            // (or immediately when the 5-minute limit is reached).
            if let Some(deadline) = self.stop_deadline {
                if now >= deadline {
                    self.finish_recording(now);
                }
            } else if self.recorder.limit_reached() {
                self.finish_recording(now);
            }
        } else if self.state == State::Processing {
            let dt = now.saturating_duration_since(self.last_frame).as_secs_f32().min(0.1);
            self.last_frame = now;
            self.anim_t += dt;
        }

        if self.model_idle_deadline().is_some_and(|deadline| now >= deadline) {
            self.retire_backend();
            self.set_backend_status(false, "Local model on standby");
            crate::log::info("s2t", "Speech worker released after idle timeout");
        }

        // Idle: auto-hide after 10 s without use (unless "always visible" is set);
        // hovering keeps the pill visible.
        if self.state == State::Idle {
            if self.hovered || self.settings.always_show_overlay {
                self.idle_since = now;
                self.hidden = false;
            } else if !self.hidden && now.saturating_duration_since(self.idle_since) >= IDLE_HIDE {
                self.hidden = true;
            }
        } else {
            self.hidden = false;
        }

        actions
    }

    /// How long until the next frame is needed; None = nothing scheduled.
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        match self.state {
            State::Listening | State::Processing => Some(FRAME_INTERVAL),
            State::Done | State::Error => self.until.map(|u| u.saturating_duration_since(now)),
            State::Idle => self.idle_hide_deadline()
                .filter(|_| !self.settings.always_show_overlay)
                .into_iter()
                .chain(self.model_idle_deadline())
                .min()
                .map(|deadline| deadline.saturating_duration_since(now)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_is_mutually_exclusive_and_never_falls_back_from_cloud() {
        let mut settings = Settings::default();
        assert!(matches!(SttBackend::selected(&settings), SttBackend::BuiltIn));
        settings.stt_local_url = " http://127.0.0.1:8000 ".to_string();
        settings.stt_api_url = "https://example.invalid".to_string();
        settings.stt_api_token = "fixture-token".to_string();
        match SttBackend::selected(&settings) {
            SttBackend::Http { base_url, cloud: false, .. } => {
                assert_eq!(base_url, "http://127.0.0.1:8000");
            }
            _ => panic!("configured local URL must select local HTTP"),
        }
        settings.stt_mode = "cloud".to_string();
        match SttBackend::selected(&settings) {
            SttBackend::Http { base_url, cloud: true, .. } => {
                assert_eq!(base_url, "https://example.invalid");
            }
            _ => panic!("cloud mode must not select the local backend"),
        }
        settings.stt_api_url.clear();
        let selected = SttBackend::selected(&settings);
        assert!(matches!(&selected, SttBackend::Http { cloud: true, .. }));
        assert!(selected.validate().is_err(), "missing cloud URL must fail closed");
        settings.stt_mode = "local".to_string();
        settings.stt_local_url.clear();
        assert!(matches!(SttBackend::selected(&settings), SttBackend::BuiltIn));
    }

    #[test]
    fn any_backend_configuration_change_retires_previous_epoch() {
        let original = Settings::default();
        let mut changed = original.clone();
        changed.microphone = "another microphone".to_string();
        assert!(!stt_settings_changed(&original, &changed));
        changed.stt_api_token = "fixture-token".to_string();
        assert!(stt_settings_changed(&original, &changed));
        // Switching Local -> Cloud -> Local must reject both old result tags,
        // even though the current backend is again the built-in worker.
        assert!(!current_epoch(2, 0));
        assert!(!current_epoch(2, 1));
        assert!(current_epoch(2, 2));
    }

    #[test]
    fn slow_cloud_result_does_not_paste_into_a_different_window() {
        assert!(cloud_target_still_current(None, 0));
        assert!(cloud_target_still_current(Some(42), 42));
        assert!(!cloud_target_still_current(Some(42), 43));
        assert!(!cloud_target_still_current(Some(42), 0));
        assert!(!cloud_target_still_current(Some(0), 0));
    }

    #[test]
    fn overlay_click_starts_idle_stops_recording_ignores_busy() {
        assert_eq!(overlay_click_action(State::Idle, false, false), OverlayClick::Start);
        assert_eq!(overlay_click_action(State::Listening, false, false), OverlayClick::Stop);
        assert_eq!(overlay_click_action(State::Processing, false, false), OverlayClick::Ignore);
        assert_eq!(overlay_click_action(State::Done, false, false), OverlayClick::Ignore);
        assert_eq!(overlay_click_action(State::Error, false, false), OverlayClick::Ignore);
        // Paused or already waiting for the 350 ms tail: ignore clicks.
        assert_eq!(overlay_click_action(State::Idle, true, false), OverlayClick::Ignore);
        assert_eq!(overlay_click_action(State::Listening, false, true), OverlayClick::Ignore);
    }
}
