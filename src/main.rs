//! S2T entry point.
//!
//! No arguments: start the tray app (overlay + hotkeys + local Whisper).
//! `--wav PATH`: transcribe an audio file to stdout and exit (no GUI).

use s2t::config::SAMPLE_RATE;
use s2t::transcriber::{default_model_dir, SpeechTranscriber};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--list-devices") {
        // Diagnostics: show what the audio backend really sees.
        let (names, default_name) = s2t::audio::device_diagnostics();
        println!("Default input device: {}", default_name.as_deref().unwrap_or("(none)"));
        println!("Input devices:");
        for name in &names {
            let marker = if Some(name) == default_name.as_ref() { "  (default)" } else { "" };
            println!("  - {name}{marker}");
        }
        return ExitCode::SUCCESS;
    }

    if let Some(pos) = args.iter().position(|a| a == "--wav") {
        let Some(path) = args.get(pos + 1) else {
            eprintln!("S2T: --wav needs a file path");
            return ExitCode::from(2);
        };
        return run_wav_cli(PathBuf::from(path), &args);
    }

    if let Some(pos) = args.iter().position(|a| a == "--model-dir") {
        if let Some(dir) = args.get(pos + 1) {
            std::env::set_var("S2T_MODEL_DIR", dir);
        }
    }

    run_gui()
}

fn print_help() {
    println!("S2T - local Hinglish voice dictation\n");
    println!("Usage:");
    println!("  s2t                      start the tray app (overlay + hotkeys)");
    println!("  s2t --wav PATH           transcribe an audio file to stdout and exit");
    println!("      --model-dir DIR      faster-whisper model folder (default: <app>/models/apex-ct2)");
    println!("      --timing             print device and timing details to stderr");
    println!("  s2t --list-devices       list microphones seen by the app and the default one");
}

fn run_wav_cli(path: PathBuf, args: &[String]) -> ExitCode {
    let model_dir = args
        .iter()
        .position(|a| a == "--model-dir")
        .and_then(|p| args.get(p + 1))
        .map(|d| s2t::transcriber::plain_path(std::path::Path::new(d)))
        .unwrap_or_else(default_model_dir);
    let timing = args.iter().any(|a| a == "--timing");

    let audio = match s2t::audio::load_wav_file(&path, SAMPLE_RATE) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("S2T: {e}");
            return ExitCode::from(1);
        }
    };
    if audio.is_empty() {
        eprintln!("S2T: no audio samples in {}", path.display());
        return ExitCode::from(1);
    }
    let mut transcriber = match SpeechTranscriber::load(&model_dir) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("S2T: {e}");
            return ExitCode::from(2);
        }
    };
    match transcriber.transcribe(&audio) {
        Ok(result) => {
            println!("{}", result.text);
            if timing {
                eprintln!(
                    "[timing] device={} compute={} audio={:.2}s chunks={} transcribe={:.2}s",
                    result.device, result.compute_type, result.audio_seconds, result.chunks, result.elapsed_seconds
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("S2T: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(target_os = "windows")]
fn run_gui() -> ExitCode {
    use windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext;

    // Single instance: show a short notice instead of starting a second copy.
    let Some(_lock) = s2t::winutil::acquire_single_instance() else {
        let title = s2t::winutil::wide(s2t::branding::APP_NAME);
        let text = s2t::winutil::wide("S2T is already running. Check the system tray.");
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                    | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION,
            );
        }
        return ExitCode::SUCCESS;
    };

    // GUI mode: release any console window this process created (no black flash from
    // start.bat); --wav keeps its console for stdout/stderr.
    unsafe {
        windows_sys::Win32::System::Console::FreeConsole();
    }

    // Per-monitor-v2 DPI awareness (also needed for crisp 100%-200% scaling).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }

    s2t::log::info("s2t", "Starting S2T");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(s2t::branding::APP_NAME)
            .with_icon(s2t::branding::app_icon())
            .with_app_id("s2t")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_taskbar(false)
            .with_always_on_top()
            .with_active(false)
            .with_inner_size([40.0 + 48.0, 10.0 + 48.0])
            .with_position([100.0, 100.0]),
        renderer: eframe::Renderer::Glow,
        centered: false,
        ..Default::default()
    };

    match s2t::ui::run_desktop(options) {
        Ok(()) => {
            s2t::log::info("s2t", "Shutting down");
            ExitCode::SUCCESS
        }
        Err(e) => {
            s2t::log::error("s2t", &format!("UI failed to start: {e}"));
            eprintln!("S2T: UI failed to start: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn run_gui() -> ExitCode {
    eprintln!("S2T: the desktop app is only supported on Windows");
    ExitCode::from(1)
}
