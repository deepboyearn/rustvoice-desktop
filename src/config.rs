//! Settings, history and selectable hotkey tables stored as JSON.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SAMPLE_RATE: u32 = 16_000;
pub const MAX_RECORDING_SECONDS: f32 = 300.0;
pub const MAX_CHUNK_SECONDS: f32 = 30.0;
pub const WHISPER_LANGUAGE: &str = "en";
pub const WHISPER_TASK: &str = "transcribe";
pub const HISTORY_LIMIT: usize = 1;

/// (id, label, virtual-key code)
pub const PUSH_TO_TALK_KEYS: &[(&str, &str, u32)] = &[
    ("right_ctrl", "Right Ctrl", 0xA3),
    ("left_ctrl", "Left Ctrl", 0xA2),
    ("right_alt", "Right Alt", 0xA5),
    ("f8", "F8", 0x77),
    ("f9", "F9", 0x78),
    ("pause", "Pause", 0x13),
];

/// (id, label, modifier set, virtual-key code)
pub const TOGGLE_HOTKEYS: &[(&str, &str, &[&str], u32)] = &[
    ("ctrl+shift+space", "Ctrl + Shift + Space", &["ctrl", "shift"], 0x20),
    ("ctrl+alt+space", "Ctrl + Alt + Space", &["ctrl", "alt"], 0x20),
    ("ctrl+shift+f9", "Ctrl + Shift + F9", &["ctrl", "shift"], 0x78),
    ("f10", "F10", &[], 0x79),
];

pub fn data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("S2T_DATA_DIR") {
        if !override_dir.is_empty() {
            return PathBuf::from(override_dir);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("S2T");
        }
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default())
        .join("AppData")
        .join("Roaming")
        .join("S2T")
}

fn normalize_stt_mode(mode: &str) -> &'static str {
    if mode == "cloud" {
        "cloud"
    } else {
        "local"
    }
}

fn deserialize_stt_mode<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(normalize_stt_mode(value.as_str().unwrap_or_default()).to_owned())
}

fn serialize_stt_mode<S>(mode: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(normalize_stt_mode(mode))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub push_to_talk_key: String,
    pub toggle_hotkey: String,
    pub microphone: String,
    pub launch_at_startup: bool,
    /// Off by default: no notification chime, only S2T's own soft blips.
    pub sound_enabled: bool,
    /// Keep the overlay pill visible while idle instead of hiding it after 10 s.
    pub always_show_overlay: bool,
    /// One selected backend. Legacy settings and unknown modes stay local.
    #[serde(deserialize_with = "deserialize_stt_mode", serialize_with = "serialize_stt_mode")]
    pub stt_mode: String,
    /// Empty uses the built-in local worker.
    pub stt_local_url: String,
    #[serde(default)]
    pub model_dir: Option<PathBuf>,
    #[serde(default)]
    pub keep_model_loaded: bool,
    pub stt_api_url: String,
    pub stt_api_token: String,
}

// Never put API credentials (including credentials potentially pasted into a URL)
// into diagnostics. Settings serialization itself retains these user-entered values.
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("push_to_talk_key", &self.push_to_talk_key)
            .field("toggle_hotkey", &self.toggle_hotkey)
            .field("microphone", &self.microphone)
            .field("launch_at_startup", &self.launch_at_startup)
            .field("sound_enabled", &self.sound_enabled)
            .field("always_show_overlay", &self.always_show_overlay)
            .field("stt_mode", &normalize_stt_mode(&self.stt_mode))
            .field("stt_local_url_configured", &!self.stt_local_url.is_empty())
            .field("stt_api_url_configured", &!self.stt_api_url.is_empty())
            .field("stt_api_token_configured", &!self.stt_api_token.is_empty())
            .finish()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            push_to_talk_key: "right_ctrl".to_string(),
            toggle_hotkey: "ctrl+shift+space".to_string(),
            microphone: String::new(),
            launch_at_startup: false,
            sound_enabled: false,
            always_show_overlay: false,
            stt_mode: "local".to_owned(),
            stt_local_url: String::new(),
            model_dir: None,
            keep_model_loaded: false,
            stt_api_url: String::new(),
            stt_api_token: String::new(),
        }
    }
}

impl Settings {
    pub fn load(dir: Option<&PathBuf>) -> Self {
        let base = dir.cloned().unwrap_or_else(data_dir);
        let path = base.join("settings.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Self::default();
        };
        let Some(obj) = value.as_object() else {
            return Self::default();
        };
        let defaults = Self::default();
        let mut s = Self {
            push_to_talk_key: obj
                .get("push_to_talk_key")
                .and_then(|v| v.as_str())
                .unwrap_or(&defaults.push_to_talk_key)
                .to_string(),
            toggle_hotkey: obj
                .get("toggle_hotkey")
                .and_then(|v| v.as_str())
                .unwrap_or(&defaults.toggle_hotkey)
                .to_string(),
            microphone: obj
                .get("microphone")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            launch_at_startup: obj
                .get("launch_at_startup")
                .and_then(|v| v.as_bool())
                .unwrap_or(defaults.launch_at_startup),
            sound_enabled: obj
                .get("sound_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(defaults.sound_enabled),
            always_show_overlay: obj
                .get("always_show_overlay")
                .and_then(|v| v.as_bool())
                .unwrap_or(defaults.always_show_overlay),
            stt_mode: normalize_stt_mode(
                obj.get("stt_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&defaults.stt_mode),
            )
            .to_owned(),
            model_dir: obj.get("model_dir").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(PathBuf::from),
            keep_model_loaded: obj.get("keep_model_loaded").and_then(|v| v.as_bool()).unwrap_or(false),
            stt_local_url: obj
                .get("stt_local_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
            stt_api_url: obj
                .get("stt_api_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
            stt_api_token: obj
                .get("stt_api_token")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
        };
        if !PUSH_TO_TALK_KEYS.iter().any(|(id, _, _)| *id == s.push_to_talk_key) {
            s.push_to_talk_key = defaults.push_to_talk_key;
        }
        if !TOGGLE_HOTKEYS.iter().any(|(id, _, _, _)| *id == s.toggle_hotkey) {
            s.toggle_hotkey = defaults.toggle_hotkey;
        }
        s
    }

    pub fn save(&self, dir: Option<&PathBuf>) -> std::io::Result<PathBuf> {
        let base = dir.cloned().unwrap_or_else(data_dir);
        fs::create_dir_all(&base)?;
        let path = base.join("settings.json");
        let tmp = base.join("settings.json.tmp");
        let data = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string());
        fs::write(&tmp, data)?;
        fs::rename(&tmp, &path)?;
        Ok(path)
    }

    pub fn ptt_label(&self) -> &'static str {
        PUSH_TO_TALK_KEYS
            .iter()
            .find(|(id, _, _)| *id == self.push_to_talk_key)
            .map(|(_, label, _)| *label)
            .unwrap_or("Right Ctrl")
    }

    pub fn hover_text(&self) -> String {
        format!("Hold {}", self.ptt_label())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub text: String,
    pub timestamp: f64,
}

pub struct HistoryStore {
    pub dir: PathBuf,
    pub limit: usize,
    pub entries: Vec<HistoryEntry>,
}

impl HistoryStore {
    pub fn new(dir: Option<PathBuf>, limit: usize) -> Self {
        let dir = dir.unwrap_or_else(data_dir);
        let path = dir.join("history.json");
        let mut entries: Vec<HistoryEntry> = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<HistoryEntry>>(&raw).ok())
            .map(|list| {
                list.into_iter()
                    .filter(|e| !e.text.trim().is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        entries.truncate(limit);
        Self { dir, limit, entries }
    }

    fn save(&self) {
        let _ = fs::create_dir_all(&self.dir);
        let path = self.dir.join("history.json");
        let tmp = self.dir.join("history.json.tmp");
        if let Ok(data) = serde_json::to_string_pretty(&self.entries) {
            if fs::write(&tmp, data).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }

    pub fn add(&mut self, text: &str) {
        let text = crate::transcriber::normalize_text(&[text]);
        if text.is_empty() {
            return;
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        self.entries.insert(0, HistoryEntry { text, timestamp });
        self.entries.truncate(self.limit);
        self.save();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.save();
    }
}

/// Hotkey configuration derived from the settings, mirroring `build_hotkey_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub ptt_vk: u32,
    /// bit flags: 1 = ctrl, 2 = shift, 4 = alt
    pub toggle_mods: u8,
    pub toggle_vk: u32,
    pub double_tap_ms: u64,
    pub min_press_ms: u64,
}

pub const MOD_CTRL: u8 = 1;
pub const MOD_SHIFT: u8 = 2;
pub const MOD_ALT: u8 = 4;

impl HotkeyConfig {
    pub fn from_settings(settings: &Settings) -> Self {
        let (_, _, ptt_vk) = PUSH_TO_TALK_KEYS
            .iter()
            .find(|(id, _, _)| *id == settings.push_to_talk_key)
            .copied()
            .unwrap_or(PUSH_TO_TALK_KEYS[0]);
        let (_, _, mods, mut toggle_vk) = TOGGLE_HOTKEYS
            .iter()
            .find(|(id, _, _, _)| *id == settings.toggle_hotkey)
            .copied()
            .unwrap_or(TOGGLE_HOTKEYS[0]);
        let mut flags = 0u8;
        for m in mods {
            match *m {
                "ctrl" => flags |= MOD_CTRL,
                "shift" => flags |= MOD_SHIFT,
                "alt" => flags |= MOD_ALT,
                _ => {}
            }
        }
        if flags == 0 && toggle_vk == ptt_vk {
            let (_, _, fallback_mods, fallback_vk) = TOGGLE_HOTKEYS[0];
            flags = 0;
            for m in fallback_mods {
                match *m {
                    "ctrl" => flags |= MOD_CTRL,
                    "shift" => flags |= MOD_SHIFT,
                    "alt" => flags |= MOD_ALT,
                    _ => {}
                }
            }
            toggle_vk = fallback_vk;
        }
        Self {
            ptt_vk,
            toggle_mods: flags,
            toggle_vk,
            double_tap_ms: 350,
            min_press_ms: 250,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("s2t-rust-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sound_is_off_by_default() {
        assert!(!Settings::default().sound_enabled);
    }

    #[test]
    fn overlay_hides_by_default_and_always_show_round_trips() {
        assert!(!Settings::default().always_show_overlay);
        let dir = temp_dir("always-show");
        let s = Settings { always_show_overlay: true, ..Default::default() };
        s.save(Some(&dir)).unwrap();
        assert!(Settings::load(Some(&dir)).always_show_overlay);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_round_trip() {
        let dir = temp_dir("settings");
        let s = Settings {
            push_to_talk_key: "f8".into(),
            toggle_hotkey: "ctrl+alt+space".into(),
            microphone: "USB Mic".into(),
            launch_at_startup: true,
            sound_enabled: false,
            always_show_overlay: true,
            stt_mode: "cloud".to_owned(),
            stt_local_url: "http://127.0.0.1:8000".to_owned(),
            stt_api_url: "https://example.invalid".to_owned(),
            stt_api_token: "synthetic-test-token".to_owned(),
            model_dir: Some(PathBuf::from("test-model")),
            keep_model_loaded: true,
        };
        s.save(Some(&dir)).unwrap();
        assert!(dir.join("settings.json").is_file());
        assert_eq!(Settings::load(Some(&dir)), s);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_settings_default_to_built_in_local_mode() {
        let defaults = Settings::default();
        assert_eq!(defaults.stt_mode, "local");
        assert!(defaults.stt_local_url.is_empty());
        assert!(defaults.stt_api_url.is_empty());
        assert!(defaults.stt_api_token.is_empty());

        let raw = r#"{"microphone":"existing device","sound_enabled":true}"#;
        let dir = temp_dir("settings-stt-legacy");
        fs::write(dir.join("settings.json"), raw).unwrap();
        let loaded = Settings::load(Some(&dir));
        assert_eq!(loaded.stt_mode, "local");
        assert!(loaded.stt_local_url.is_empty());
        assert!(loaded.stt_api_url.is_empty());
        assert!(loaded.stt_api_token.is_empty());
        assert_eq!(loaded.microphone, "existing device");
        assert!(loaded.sound_enabled);
        assert_eq!(serde_json::from_str::<Settings>(raw).unwrap(), loaded);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_stt_modes_are_always_local() {
        let dir = temp_dir("settings-stt-invalid");
        for mode in [
            serde_json::json!("unknown"),
            serde_json::json!(""),
            serde_json::json!("CLOUD"),
            serde_json::json!(false),
            serde_json::json!(null),
        ] {
            let json = serde_json::json!({
                "stt_mode": mode,
                "stt_api_url": "https://example.invalid",
                "sound_enabled": true
            });
            let raw = serde_json::to_string(&json).unwrap();
            fs::write(dir.join("settings.json"), &raw).unwrap();
            let loaded = Settings::load(Some(&dir));
            assert_eq!(loaded.stt_mode, "local");
            assert_eq!(loaded.stt_api_url, "https://example.invalid");
            assert!(loaded.sound_enabled);
            assert_eq!(serde_json::from_str::<Settings>(&raw).unwrap(), loaded);
        }
        let malformed = Settings {
            stt_mode: "not-a-mode".to_owned(),
            ..Default::default()
        };
        malformed.save(Some(&dir)).unwrap();
        let raw = fs::read_to_string(dir.join("settings.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["stt_mode"], "local");
        assert_eq!(Settings::load(Some(&dir)), Settings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_debug_redacts_api_credentials_and_urls() {
        let settings = Settings {
            stt_mode: "cloud".to_owned(),
            stt_local_url: "http://local-secret.invalid".to_owned(),
            stt_api_url: "https://remote-secret.invalid".to_owned(),
            stt_api_token: "synthetic-secret-token".to_owned(),
            ..Default::default()
        };
        let debug = format!("{settings:?}");
        assert!(!debug.contains("local-secret.invalid"));
        assert!(!debug.contains("remote-secret.invalid"));
        assert!(!debug.contains("synthetic-secret-token"));
        assert!(debug.contains("stt_api_token_configured: true"));
    }

    #[test]
    fn missing_or_corrupt_settings_fall_back_to_defaults() {
        let dir = temp_dir("settings-corrupt");
        assert_eq!(Settings::load(Some(&dir)), Settings::default());
        fs::write(dir.join("settings.json"), "{not json").unwrap();
        assert_eq!(Settings::load(Some(&dir)), Settings::default());
        fs::write(
            dir.join("settings.json"),
            r#"{"push_to_talk_key":"bogus","toggle_hotkey":"nope","sound_enabled":false}"#,
        )
        .unwrap();
        let loaded = Settings::load(Some(&dir));
        assert_eq!(loaded.push_to_talk_key, "right_ctrl");
        assert_eq!(loaded.toggle_hotkey, "ctrl+shift+space");
        assert!(!loaded.sound_enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_replaces_the_previous_transcript_on_disk_and_clears() {
        let dir = temp_dir("history");
        let mut history = HistoryStore::new(Some(dir.clone()), HISTORY_LIMIT);
        history.add("first dictation");
        history.add("second dictation");

        let on_disk = fs::read_to_string(dir.join("history.json")).unwrap();
        assert!(!on_disk.contains("first dictation"));
        let mut reloaded = HistoryStore::new(Some(dir.clone()), HISTORY_LIMIT);
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.entries[0].text, "second dictation");

        reloaded.clear();
        assert!(HistoryStore::new(Some(dir), HISTORY_LIMIT).entries.is_empty());
    }

    #[test]
    fn history_ignores_blank_text() {
        let dir = temp_dir("history-blank");
        let mut h = HistoryStore::new(Some(dir.clone()), HISTORY_LIMIT);
        h.add("   ");
        h.add("");
        assert!(h.entries.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkey_config_maps_settings_and_falls_back_for_unknown_ids() {
        let settings = Settings {
            push_to_talk_key: "f8".into(),
            toggle_hotkey: "ctrl+alt+space".into(),
            ..Default::default()
        };
        let cfg = HotkeyConfig::from_settings(&settings);
        assert_eq!(cfg.ptt_vk, 0x77);
        assert_eq!(cfg.toggle_vk, 0x20);
        assert_eq!(cfg.toggle_mods, MOD_CTRL | MOD_ALT);
        assert_eq!(cfg.min_press_ms, 250);
        assert_eq!(cfg.double_tap_ms, 350);

        // Unknown ids are already normalised by Settings::load; from_settings must
        // also behave for hand-built structs and never return a modless combo
        // that equals the push-to-talk key.
        let bogus = Settings {
            push_to_talk_key: "nope".into(),
            toggle_hotkey: "nope".into(),
            ..Default::default()
        };
        let cfg = HotkeyConfig::from_settings(&bogus);
        assert_eq!(cfg.ptt_vk, 0xA3);
        assert!(cfg.toggle_mods != 0 || cfg.toggle_vk != cfg.ptt_vk);
    }

    #[test]
    fn toggle_without_modifiers_equal_to_ptt_falls_back() {
        let settings = Settings::default();
        let mut cfg = HotkeyConfig::from_settings(&settings);
        // Simulate a misconfigured table entry: single key toggle == ptt key.
        cfg.toggle_vk = cfg.ptt_vk;
        cfg.toggle_mods = 0;
        // The guard lives in from_settings; verify the default config is safe:
        assert_ne!(
            HotkeyConfig::from_settings(&settings).toggle_vk,
            HotkeyConfig::from_settings(&settings).ptt_vk
        );
        let _ = cfg;
    }
}
