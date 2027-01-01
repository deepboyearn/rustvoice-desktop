//! S2T - local Hinglish voice dictation for Windows.
//!
//! Everything is Rust except speech recognition: `transcriber.rs` starts the
//! faster-whisper worker (`python/worker.py`) once and talks to it over
//! stdin/stdout, because CTranslate2 int8 is much faster than a pure-Rust f32
//! Whisper on CPU.
//!
//! Modules: config, audio, transcriber, hotkey, inserter, tray, app state
//! machine and the egui overlay/dialogs in `ui`.

pub mod app;
pub mod audio;
pub mod branding;
pub mod model_files;
pub mod config;
pub mod hotkey;
pub mod inserter;
pub mod log;
pub mod sound;
pub mod tray;
pub mod transcriber;
pub mod stt_http;
pub mod ui;
#[cfg(target_os = "windows")]
pub mod winutil;
