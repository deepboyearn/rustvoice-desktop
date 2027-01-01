<div align="center">
  <a href="assets/rustvoice-4k.png"><img src="assets/rustvoice-icon.png" width="140" alt="RustVoice Desktop mascot and voice waveform"></a>
  <h1>RustVoice Desktop</h1>
  <p>Hold <strong>Right Ctrl</strong>, speak, and release to type in the active Windows app.</p>
</div>

## Supported languages

| Speak | Get |
| --- | --- |
| Hindi or Hinglish | Hindi/Hinglish written in the English alphabet (Roman script) |
| English | English text |

- **Local by default.** Built-in recognition runs on your PC with CUDA when available and an automatic CPU fallback. You can also configure a separate Local or Cloud API endpoint.
- **Tray-first.** A compact waveform appears while recording. The overlay and its renderer close when idle. The local speech worker starts with the first recording and releases the model after 30 seconds of idle time.
- **Minimal history.** History keeps the latest transcript and clears it when the next recording starts. The diagnostic log records status and timings.

## Windows installer

Run `RustVoiceDesktop-Setup-x64.exe` and follow the setup wizard. The app is installed for the current Windows user and can be launched from the Start menu. The small installer includes the desktop app and worker script. After installation, download the speech runtime and model from Settings.

In **Settings → Speech recognition → Local** with the local server URL empty:

- Use **Download speech files** to see the download size and install the missing runtime and model from GitHub Releases. The model is the RustVoice CTranslate2 int8 build of [Oriserve Whisper-Hindi2Hinglish-Apex](https://huggingface.co/Oriserve/Whisper-Hindi2Hinglish-Apex). A fresh install downloads about 1.61 GB. For offline setup, download both ZIP assets from the release and use **Import runtime ZIP** and **Import model ZIP**.
- Use **Select model folder**, then **Save**, to use an existing model.
- Use **Import model ZIP** to copy one from an archive. The ZIP may contain the model files directly or inside a folder. Include `model.bin`, `config.json`, `tokenizer.json` and the other files provided with the converted model. Imports are selected automatically and stored under `%LOCALAPPDATA%\RustVoice Desktop\Models`.
- Use **Keep model loaded for faster dictation** to warm the model on launch and keep it ready between recordings. This uses additional memory while idle.

To build the small installer, run `cargo build --release --locked` and compile `installer/RustVoiceDesktop.iss` with Inno Setup. To rebuild the separate runtime archive, run `python installer/package_runtime.py <CPython runtime> <x64 Visual C++ CRT folder> <site-packages folder> <output ZIP>` and update its byte count and SHA-256 in `installer/runtime-asset.txt` before rebuilding the app.

## Quick start

### 1. Set up Windows build tools

Install the stable Rust toolchain with the Windows MSVC target and Visual Studio Build Tools with **Desktop development with C++** and a Windows SDK. Run these commands from the repository root:

```powershell
cargo build --release --locked
cargo test --release --locked
```

Release rebuilds reuse incremental compiler state in `target`. Use Cargo's `--jobs` option to limit parallel compilation on your machine.

### 2. Set up built-in local recognition

Install [uv](https://docs.astral.sh/uv/) and run the [Python worker setup](#python-worker-setup). Put the converted CTranslate2 model in `models\apex-ct2` or set `S2T_MODEL_DIR` to its directory. The first recording starts loading the model while microphone capture is already underway.

The repository contains source and setup files. Each checkout builds its EXE and installs its own Python environment and model weights.

### 3. Start dictating

Run `start.bat` or open `target\release\RustVoiceDesktop.exe`. Select a text field, hold **Right Ctrl**, speak, and release. Open **RustVoice Desktop** in the Windows tray for Settings, History, Pause, or Quit. Local settings are stored under the existing S2T folder.

`start_debug.bat` shows recent diagnostic lines from `%APPDATA%\S2T\s2t.log`. To check recognition with the bundled test clip:

```powershell
.\target\release\RustVoiceDesktop.exe --wav assets\hindi_sample.wav --timing
```

## How it works

| Component | Technology |
| --- | --- |
| Desktop overlay and dialogs | Rust, egui, eframe, OpenGL |
| Global hotkeys, tray and clipboard | Win32 |
| Microphone capture and voice activity detection | CPAL/WASAPI and Rust |
| Built-in recognition | Python 3.12, faster-whisper, CTranslate2, Whisper-Hindi2Hinglish-Apex int8 |
| Optional remote recognition | Rust WinHTTP client and a compatible transcription endpoint |

## Hotkeys

| Action | Key |
| --- | --- |
| Push to talk | Hold **Right Ctrl**, release to insert |
| Hands-free | Double-tap **Right Ctrl** to start; tap once or click ■ to stop |
| Cancel | **Esc** while recording (or click × in hands-free mode) |
| Fallback toggle | **Ctrl + Shift + Space** |

Behaviour rules:

- Presses shorter than 250 ms are ignored (except the two taps of a double-tap).
- If another key is pressed while Right Ctrl is held, the recording is discarded
  (so Right Ctrl shortcuts still work normally).
- A new recording is ignored while the previous one is processing.
- Maximum recording length is 5 minutes; long audio is processed in chunks ≤ 30 s.
- Silence is trimmed by voice-activity detection; if no speech is found nothing
  is inserted.

All hotkeys are changeable in **Settings** (tray icon → Settings).

## Tray menu

- **Pause / Resume** — temporarily disable recording (tray icon turns grey).
- **Settings** — push-to-talk key, fallback toggle hotkey, microphone, launch at
  Windows startup, sound on/off, keep the overlay icon always visible,
  and the Local/Cloud speech recognition selector.
- **History** keeps the latest transcript with **Copy** and **Clear**. Starting the next recording clears it.
- **Quit**.

Settings and history are stored as JSON in `%APPDATA%\S2T`.

## Settings: Local / Cloud speech recognition

Open **Settings** from the tray. Select **Local (this PC)** or **Cloud API**;
the modes are mutually exclusive. Press **Save** to apply the selection without
restarting the app.

- **Local (this PC)** is the default, including for existing settings. Leave
  **Local server URL (optional)** empty to run the original built-in model on
  this PC, completely offline. Alternatively, enter a compatible loopback server
  URL such as `http://127.0.0.1:8000`.
- **Cloud API**: enter the base URL for a compatible, authorized HTTPS
  transcription server and the required API token. The token field is masked.
  Provide the base URL, not the `/transcribe` path. The app sends the captured
  raw little-endian float32, mono, 16 kHz audio over HTTPS to that server.
  Enable this only when you are comfortable sending your voice data to the
  chosen recipient.
- An API failure does not silently switch to the alternative backend.
  Reconfigure the selected endpoint or explicitly switch back to Local and save.

The JSON settings keys are `stt_mode` (`local` or `cloud`), `stt_local_url`,
`stt_api_url`, and `stt_api_token`. Invalid or unknown mode values use `local`.
The token is stored in `%APPDATA%\S2T\settings.json`; masking in Settings does
not encrypt that file. Keep the file and token private. S2T does not log API
tokens or transcript text, and does not write captured audio to disk. The
existing local transcript history is unchanged.

### Cloud API server

See [cloud/README.md](cloud/README.md) for the compatible API server setup on a
host you control or a provider that permits serving the API. This documentation
does not imply a live cloud endpoint has been deployed or verified.

A standalone, externally served API for a desktop app is not a supported use
of the free managed Google Colab runtime: the [official Colab FAQ](https://research.google.com/colaboratory/faq.html)
restricts web services unrelated to interactive notebook computing and other
uses that bypass the notebook interface. Free GPU availability and session
duration are not guaranteed. Do not enable the Cloud mode until a compliant
endpoint is available; the built-in Local mode works without it.

## Overlay

| State | Size (px) | Content |
| --- | --- | --- |
| Idle | 40 × 10 | Quiet pill at 55% opacity |
| Hover | 120 × 32 | Mic icon + “Hold Right Ctrl” |
| Listening | 132 × 36 | 11 live waveform bars |
| Hands-free | 176 × 36 | Cancel button, waveform, stop button |
| Processing | 96 × 36 | Three pulsing dots |
| Done | 44 × 36 | Check mark for 600 ms |
| Error | 240 × 36 | Short message for 2.5 s |

The overlay is always on top, not in the taskbar, never takes keyboard focus
(`WS_EX_NOACTIVATE`), and runs no animation timers while idle. The window procedure
is subclassed so winit's 1 px top non-client strip (which Windows 11 paints as a thin
line above the pill) is removed; the client area is the whole window. The overlay supports Windows display scaling from 100% to 200%.

**Click to talk:** clicking the overlay icon starts recording (hands-free view:
cancel button, waveform, stop button); clicking it again (or clicking ■) stops
and transcribes. The overlay window never activates (`WS_EX_NOACTIVATE`), so
clicking it does not take focus from the app you are typing in. Hotkeys keep
working as before. The small idle pill means idle, waveform bars mean recording
and three pulsing dots mean processing.

**Auto-hide:** the idle pill disappears 10 seconds after the last use. It comes
back automatically the moment anything happens (pressing Right Ctrl, starting a
recording, showing Done/Error), and starts its 10-second countdown again after
returning to idle. Hovering over the idle pill keeps it on screen. To keep the
icon on screen permanently, enable **Settings → “Keep the overlay icon always
visible”**.

**Microphone:** S2T records only from the microphone chosen in Settings (or the
Windows default if “System default” is selected). If the chosen microphone is
not available, recording does not start and the overlay shows “Microphone not
available — check Settings”; it never silently switches to another device. Every
recording logs the device actually opened (`Recording device: "..."`).
`.\target\release\RustVoiceDesktop.exe --list-devices` prints the microphones the app sees and
the Windows default input.

**Waveform:** the 11 bars are driven by the microphone level of the last ~60 ms
(20 ms frames), updated at ~60 fps only while listening.
The meter adds a display-only gain (`METER_GAIN_DB = 20` dB) so normal headset
speech sits in the visible range; it does not affect the audio sent to the
model or the VAD.

**Sounds:** off by default — no Windows notification chimes. If you enable
“Play soft sounds” in Settings, S2T plays its own very quiet short blips
(generated in memory) on start/stop/done/error.

## Controls and edge cases

- **Insertion:** the previous clipboard contents are saved, the transcript is put
  on the clipboard, `Ctrl+V` is sent, then the clipboard is restored after a
  short delay (only if it still holds the transcript).
- **Paste blocked:** if the target app runs as administrator, Windows blocks
  synthetic input. The transcript stays on the clipboard and the overlay shows
  “Paste blocked — text copied to clipboard” for 2.5 s — press Ctrl+V yourself.
- **No microphone:** overlay shows “No microphone available — check Settings”.
- **Silence:** nothing is inserted; the overlay returns to idle.
- **Model error:** the overlay and tray report when the local model could not be loaded.
- **Single instance:** launching a second copy only shows “S2T is already running”.

## Folder layout (everything is inside this one folder)

```
Cargo.toml                 cpal 0.18, eframe/egui 0.38, windows-sys 0.101, hound, serde
Cargo.lock
src/
  main.rs                  entry: no args = tray app, --wav PATH = file transcription
  lib.rs                   module tree
  app.rs                   state machine (Idle/Listening/Processing/Done/Error), idle auto-hide
  hotkey.rs                hotkey logic + Win32 low-level keyboard hook
  audio.rs                 cpal 16 kHz mono capture, VAD, waveform meter (display gain)
  transcriber.rs           built-in worker; sends f32 audio, reads JSON text
  inserter.rs              clipboard save / Ctrl+V / restore, admin-app detection
  tray.rs                  Win32 tray icon + popup menu (Pause, Settings, History, Quit)
  sound.rs                 soft in-memory blips (only when sound enabled)
  ui.rs                    egui overlay (all dictation states), Settings + History dialogs
  winutil.rs               single instance, startup registry, clipboard, SendInput, icons
  config.rs                settings + history JSON, hotkey tables
  log.rs                   %APPDATA%\S2T\s2t.log (no transcript text)
target/release/RustVoiceDesktop.exe     built binary (~7.4 MB); run from anywhere

python/                    THE ONLY PYTHON PART (speech-to-text worker)
  worker.py                faster-whisper worker: stdin audio -> stdout JSON text
  requirements.txt         faster-whisper 1.2.1, ctranslate2 4.9.5, av 16.1.0, numpy,
                           hf-hub, nvidia-cublas-cu12 (GPU)

models/apex-ct2/           Whisper-Hindi2Hinglish-Apex, CTranslate2 int8 (781 MB)
.venv/Lib/site-packages/   worker packages + NVIDIA cuBLAS DLLs (~1 GB with cuBLAS)
.cache/python/             Python 3.12.14 interpreter used by the worker
assets/                    hindi_sample.wav test fixture
.tmp/                      scratch (empty; tests write here)
start.bat / start_debug.bat / stop.bat   launch / diagnose / stop the app
README.md                  this file
```

## Python worker setup

```powershell
$env:UV_CACHE_DIR          = "$PWD\.cache\uv"
$env:UV_PYTHON_INSTALL_DIR = "$PWD\.cache\python"
$env:UV_PYTHON_DOWNLOADS   = "manual"
uv python install 3.12.14 --no-bin --no-registry
$env:UV_PYTHON_DOWNLOADS   = "never"
uv venv --python 3.12.14 .venv
uv pip install --python .venv\Scripts\python.exe -r python\requirements.txt
```

The model in `models\apex-ct2\` is the converted `Oriserve/Whisper-Hindi2Hinglish-Apex`
(CTranslate2 int8: `model.bin`, `config.json`, `tokenizer.json`,
`preprocessor_config.json`, `vocabulary.json`, `generation_config.json`). It is
required for built-in Local mode. Runtime recognition uses the installed files.
To create the converted model, first download the original Apex model from
[Hugging Face](https://huggingface.co/Oriserve/Whisper-Hindi2Hinglish-Apex) into
`models/apex-hf`, then run the following conversion:

```powershell
uv pip install --python .venv\Scripts\python.exe torch==2.16.0 transformers==5.27.1
.\.venv\Scripts\python.exe -c "from ctranslate2.converters import TransformersConverter as T; T('models/apex-hf', copy_files=['tokenizer.json','preprocessor_config.json','generation_config.json'], low_cpu_mem_usage=True).convert('models/apex-ct2', quantization='int8', force=True)"
```

(The original `models\apex-hf` safetensors are not kept; download them from
Hugging Face first if reconversion is ever needed.)

## CLI: transcribe a WAV file

```powershell
.\target\release\RustVoiceDesktop.exe --wav assets\hindi_sample.wav --timing
```

Expected (working GPU):

```
[timing] device=cuda compute=int8_float16 audio=3.96s chunks=1 transcribe≈0.2s
Vah bas din mein kitni baar chalti hai?
```

Without a GPU the same command prints `device=cpu compute=int8 ... transcribe≈5.6s`.

## Tests

Run the existing suite from the repository root:

```powershell
cargo test --release --locked
```

Covers: hotkey logic (hold, short press, double-tap, shortcut discard, Esc,
fallback toggle, reset), VAD trimming, 48k→16k capture resampling, waveform
waveform response, overlay sizes, chunk splitting (≤ 30 s), settings and
history JSON, soft-blip WAV, log timestamps, and Roman-Hinglish transcription
of the Hindi fixture with the real model.

## Privacy and configuration

Built-in Local mode keeps audio in memory. API modes send captured audio to
the configured endpoint. Settings, the latest transcript, and diagnostics
are stored under `%APPDATA%\S2T`. API tokens belong in local settings or in
your deployment's secret store. The private endpoint/token file, model weights,
local environments, and build caches are excluded from Git.

The [sample fixture](assets/hindi_sample_README.md) documents its source and license.
