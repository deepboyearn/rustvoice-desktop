//! Speech recognition via the faster-whisper Python worker.
//!
//! Python is used ONLY for this step (speech-to-text), because CTranslate2 int8
//! is ~4x faster and uses far less CPU than the pure-Rust f32 Whisper path.
//! Everything else in S2T is Rust.
//!
//! The worker (`python/worker.py`) is started once, keeps the model in memory,
//! and exchanges length-prefixed raw f32 audio (in) / JSON lines (out) over
//! stdin/stdout. Audio is never written to disk and text is never logged here.

use crate::audio::split_audio;
use crate::config::{MAX_CHUNK_SECONDS, SAMPLE_RATE};
use serde::Deserialize;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct TranscriptionResult {
    pub text: String,
    pub device: String,
    pub compute_type: String,
    pub elapsed_seconds: f64,
    pub audio_seconds: f64,
    pub chunks: usize,
}

pub fn normalize_text(parts: &[&str]) -> String {
    let cleaned: Vec<String> = parts
        .iter()
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect();
    cleaned.join(" ")
}

/// `canonicalize()` returns a `\\?\E:\...` verbatim path on Windows, which the
/// CTranslate2 worker cannot open; strip that prefix.
pub fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// App folder: the single self-contained folder (`rust/`) that holds the binary
/// (`target\release\RustVoiceDesktop.exe`), `models\`, `python\`, `.venv\`, `.cache\python\`,
/// `assets\`, sources, docs and the .bat launchers. It can be moved anywhere.
pub fn project_root() -> PathBuf {
    let looks_like_root = |dir: &Path| {
        dir.join("models").is_dir() || dir.join("python").is_dir() || dir.join("assets").is_dir()
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Ok(exe) = exe.canonicalize() {
            let exe = plain_path(&exe);
            if let Some(root) = exe.parent().filter(|p| p.join("python/worker.py").is_file()) {
                return root.to_path_buf();
            }
            // <root>/target/release/RustVoiceDesktop.exe -> three levels up.
            if let Some(root) = exe
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
            {
                if looks_like_root(root) {
                    return root.to_path_buf();
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if looks_like_root(&cwd) {
            return cwd;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Default model folder: `<app>/models/apex-ct2`, or `S2T_MODEL_DIR` if set.
pub fn default_model_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("S2T_MODEL_DIR") {
        if !dir.is_empty() {
            return plain_path(Path::new(&dir));
        }
    }
    crate::config::Settings::load(None).model_dir.unwrap_or_else(bundled_model_dir)
}

pub fn bundled_model_dir() -> PathBuf {
    project_root().join("models").join("apex-ct2")
}

/// Python interpreter + optional `PYTHONPATH` for the worker.
///
/// Preferred layout (relocatable): the base interpreter in
/// `.cache\python\cpython-...\python.exe` with the packages of
/// `.venv\Lib\site-packages` on `PYTHONPATH` — no absolute paths baked in, so
/// the whole folder works after being moved. Falls back to the venv launcher.
pub fn python_setup(root: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let cache = root.join(".cache").join("python");
    let site = root.join(".venv").join("Lib").join("site-packages");
    if site.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&cache) {
            for entry in entries.flatten() {
                let dir = entry.path();
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if name.starts_with("cpython-") {
                    let exe = dir.join("python.exe");
                    if exe.is_file() {
                        return Some((exe, Some(site)));
                    }
                }
            }
        }
    }
    let venv = root.join(".venv").join("Scripts").join("python.exe");
    if venv.is_file() {
        return Some((venv, None));
    }
    None
}

fn worker_runtime() -> Option<(PathBuf, Option<PathBuf>)> {
    python_setup(&project_root()).or_else(|| crate::model_files::runtime_dir().and_then(|root| python_setup(&root)))
}

pub(crate) fn worker_runtime_available() -> bool {
    python_exe().is_file()
}

fn python_exe() -> PathBuf {
    if let Ok(p) = std::env::var("S2T_PYTHON") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    worker_runtime()
        .map(|(exe, _)| exe)
        .unwrap_or_else(|| project_root().join(".venv").join("Scripts").join("python.exe"))
}

fn worker_script() -> PathBuf {
    if let Ok(p) = std::env::var("S2T_WORKER") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    project_root().join("python").join("worker.py")
}

#[derive(Deserialize)]
struct ReadyMsg {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    compute_type: Option<String>,
}

#[derive(Deserialize)]
struct ReplyMsg {
    #[serde(default)]
    text: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    elapsed: f64,
    #[serde(default)]
    audio_seconds: f64,
    #[serde(default)]
    chunks: usize,
}

/// Cancellation belongs to a single backend generation. The child handle is
/// independent of the model mutex and its blocking pipe reads, so changing
/// the selected backend can terminate the old worker without waiting for it
/// to load a model or finish transcribing.
#[derive(Default)]
pub(crate) struct SpeechWorkerControl {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl SpeechWorkerControl {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(child) = slot.as_mut() {
            let _ = child.kill();
        }
        // Reaping happens via the loader or the retired model's Drop.
    }

    fn register(&self, mut child: Child) -> Result<(), String> {
        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() || slot.is_some() {
            drop(slot);
            let _ = child.kill();
            let _ = child.wait();
            return Err("Speech worker startup cancelled".to_string());
        }
        *slot = Some(child);
        Ok(())
    }

    fn reap(&self) {
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SpeechWorkerControl {
    fn drop(&mut self) {
        self.reap();
    }
}

pub struct SpeechTranscriber {
    control: Arc<SpeechWorkerControl>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    pub device_name: String,
    pub compute_type: String,
}

impl SpeechTranscriber {
    /// Start the worker once; it loads the faster-whisper model and keeps it in memory.
    pub fn load(model_dir: &Path) -> Result<Self, String> {
        Self::load_controlled(model_dir, Arc::new(SpeechWorkerControl::default()))
    }

    pub(crate) fn load_controlled(
        model_dir: &Path,
        control: Arc<SpeechWorkerControl>,
    ) -> Result<Self, String> {
        let result = Self::load_inner(model_dir, control.clone());
        if result.is_err() {
            control.reap();
        }
        result
    }

    fn load_inner(
        model_dir: &Path,
        control: Arc<SpeechWorkerControl>,
    ) -> Result<Self, String> {
        if control.is_cancelled() {
            return Err("Speech worker startup cancelled".to_string());
        }
        let model_dir = plain_path(model_dir);
        let model_dir = model_dir.as_path();
        if !model_dir.join("model.bin").is_file() {
            return Err(format!(
                "Speech model not found at {} (expected model.bin). See python\\requirements.txt and README.md.",
                model_dir.display()
            ));
        }
        let python = python_exe();
        if !python.is_file() {
            return Err(format!(
                "Python worker environment missing ({}). Run setup from README.md.",
                python.display()
            ));
        }
        let script = worker_script();
        if !script.is_file() {
            return Err(format!("Worker script missing at {}", script.display()));
        }
        let mut cmd = Command::new(&python);
        cmd.arg("-B")
            .arg("-u")
            .arg(&script)
            .arg("--model-dir")
            .arg(model_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // When using the base interpreter, the worker packages come from the
        // project's site-packages folder (keeps the folder relocatable).
        if std::env::var("S2T_PYTHON").map(|v| v.is_empty()).unwrap_or(true) {
            if let Some((_, Some(site))) = worker_runtime() {
                if let Some(root) = site.ancestors().nth(3) {
                    cmd.env("S2T_RUNTIME_ROOT", root);
                }
                cmd.env("PYTHONPATH", site)
                    .env_remove("PYTHONHOME")
                    .env("PYTHONNOUSERSITE", "1");
            }
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if control.is_cancelled() {
            return Err("Speech worker startup cancelled".to_string());
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start the speech worker ({}): {e}", python.display()))?;

        // Drain stderr in the background; only warnings/errors are logged (never audio/text).
        if let Some(stderr) = child.stderr.take() {
            std::thread::Builder::new()
                .name("s2t-worker-stderr".into())
                .spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        let line = line.trim().to_string();
                        if !line.is_empty() {
                            crate::log::warn("s2t.worker", &line);
                        }
                    }
                })
                .ok();
        }

        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("worker stdout unavailable".to_string());
        };
        // Publish the child before the potentially blocking readiness read.
        // If the generation was cancelled between spawn and registration,
        // registration kills and reaps it instead.
        control.register(child)?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("worker did not respond: {e}"))?;
        if control.is_cancelled() {
            return Err("Speech worker startup cancelled".to_string());
        }
        if n == 0 {
            return Err("speech worker exited during startup (check python\\requirements.txt)".to_string());
        }
        let ready: ReadyMsg = serde_json::from_str(line.trim())
            .map_err(|e| format!("invalid worker startup message: {e}"))?;
        if !ready.ready {
            return Err(format!(
                "speech worker failed to load the model: {}",
                ready.error.unwrap_or_else(|| "unknown error".to_string())
            ));
        }
        Ok(Self {
            control,
            stdin,
            stdout: reader,
            device_name: ready.device.unwrap_or_else(|| "cpu".to_string()),
            compute_type: ready.compute_type.unwrap_or_else(|| "int8".to_string()),
        })
    }

    /// Transcribe 16 kHz mono audio and return Roman-script Hinglish.
    pub fn transcribe(&mut self, audio: &[f32]) -> Result<TranscriptionResult, String> {
        if self.control.is_cancelled() {
            return Err("Speech worker cancelled".to_string());
        }
        if audio.is_empty() {
            return Err("no audio samples to transcribe".to_string());
        }
        let chunks = split_audio(audio, SAMPLE_RATE, MAX_CHUNK_SECONDS).len();
        let started = Instant::now();

        let stdin = self.stdin.as_mut().ok_or_else(|| "worker stdin closed".to_string())?;
        let mut payload = Vec::with_capacity(4 + audio.len() * 4);
        // Protocol: 4-byte byte-count of the raw little-endian f32 audio that follows.
        payload.extend_from_slice(&((audio.len() * 4) as u32).to_le_bytes());
        for sample in audio {
            payload.extend_from_slice(&sample.to_le_bytes());
        }
        stdin
            .write_all(&payload)
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("could not send audio to the speech worker: {e}"))?;

        let mut line = String::new();
        let n = self
            .stdout
            .read_line(&mut line)
            .map_err(|e| format!("speech worker did not answer: {e}"))?;
        if n == 0 {
            return Err("speech worker exited unexpectedly".to_string());
        }
        let reply: ReplyMsg = serde_json::from_str(line.trim())
            .map_err(|e| format!("invalid worker reply: {e}"))?;
        if let Some(err) = reply.error {
            return Err(format!("transcription failed: {err}"));
        }
        let elapsed = started.elapsed().as_secs_f64();
        Ok(TranscriptionResult {
            text: normalize_text(&[reply.text.as_str()]),
            device: self.device_name.clone(),
            compute_type: self.compute_type.clone(),
            elapsed_seconds: if reply.elapsed > 0.0 { reply.elapsed } else { elapsed },
            audio_seconds: if reply.audio_seconds > 0.0 {
                reply.audio_seconds
            } else {
                audio.len() as f64 / SAMPLE_RATE as f64
            },
            chunks: if reply.chunks > 0 { reply.chunks } else { chunks },
        })
    }
}

impl Drop for SpeechTranscriber {
    fn drop(&mut self) {
        // Graceful stop: zero-length request tells the worker to exit.
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = stdin.write_all(&0u32.to_le_bytes());
            let _ = stdin.flush();
        }
        self.control.reap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn cancelled_generation_cannot_start_worker() {
        let control = Arc::new(SpeechWorkerControl::default());
        control.cancel();
        // No filesystem access or child launch should occur: cancellation
        // must win before the model directory is checked.
        let error = match SpeechTranscriber::load_controlled(
            Path::new("does-not-exist"),
            control.clone(),
        ) {
            Ok(_) => panic!("cancelled worker started"),
            Err(e) => e,
        };
        assert!(error.contains("cancelled"));
        assert!(control.child.lock().unwrap().is_none());
        assert!(!SpeechWorkerControl::default().is_cancelled());
    }

    #[test]
    fn normalize_text_joins_and_collapses_whitespace() {
        assert_eq!(
            normalize_text(&["  vah bas ", "", "  din mein   kitni baar chalti hai? "]),
            "vah bas din mein kitni baar chalti hai?"
        );
    }

    #[test]
    fn missing_model_gives_clear_error() {
        let err = match SpeechTranscriber::load(Path::new("does-not-exist")) {
            Ok(_) => panic!("load should fail"),
            Err(e) => e,
        };
        assert!(err.contains("not found"), "unexpected error: {err}");
    }

    #[test]
    fn hindi_sample_transcribes_to_roman_hinglish() {
        let model_dir = default_model_dir();
        if !model_dir.join("model.bin").is_file() || !python_exe().is_file() {
            eprintln!("skipping: worker model or python env not present");
            return;
        }
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("hindi_sample.wav");
        let audio = crate::audio::load_wav_file(&fixture, SAMPLE_RATE).expect("decode fixture");
        assert!(audio.len() > SAMPLE_RATE as usize);
        let mut transcriber = SpeechTranscriber::load(&model_dir).expect("load worker");
        let result = transcriber.transcribe(&audio).expect("transcribe");
        eprintln!(
            "TRANSCRIPT: {:?} in {:.2}s ({} chunk(s), {})",
            result.text, result.elapsed_seconds, result.chunks, result.compute_type
        );
        let text = result.text.to_lowercase();
        assert!(!text.is_empty());
        assert!(
            !result.text.chars().any(|c| ('\u{0900}'..='\u{097f}').contains(&c)),
            "must be Roman script, not Devanagari: {}",
            result.text
        );
        let words: Vec<String> = text
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| ".,!?;:\"'".contains(c)).to_string())
            .collect();
        for expected in ["vah", "bas", "din", "mein", "kitni", "baar", "chalti", "hai"] {
            assert!(words.iter().any(|w| w == expected), "missing word {expected:?} in {:?}", result.text);
        }
        assert_eq!(result.chunks, 1);
    }
}
