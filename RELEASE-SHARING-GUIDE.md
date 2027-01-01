# RustVoice Desktop distribution guide

## What to send a new user

| File | What it does |
| --- | --- |
| `RustVoiceDesktop-Setup-x64.exe` | Installs the Windows app, speech worker, and runtime. Find it in `target\release\installer\`. |
| A compatible CTranslate2 Whisper model ZIP | Optional fallback for offline setup or when the in-app download is unavailable. If the user already has a compatible model folder, they can use it directly. |
| This guide | Send it with the installer so the user knows how to set up the model and test dictation. |

Keep your source checkout, settings, API tokens, dictation history, logs, and local caches private.

## Prepare the model ZIP

ZIP one converted CTranslate2 Whisper model. Its files can be at the ZIP root or inside a single model folder. Include `model.bin`, `config.json`, `tokenizer.json`, and any accompanying vocabulary, preprocessor, or generation configuration files supplied with that model. Use the same tested model if you want the same Roman Hinglish output.

## Install and test

1. On 64-bit Windows, run `RustVoiceDesktop-Setup-x64.exe`. The installer installs for your Windows account and does not require administrator access. This build is unsigned, so Windows may show a publisher warning.
2. Open **RustVoice Desktop** from the Start menu. If Settings does not open automatically, open it from the tray icon near the clock.
3. Under **Settings → Speech recognition**, select **Local** and leave **Local server URL** empty. Click **Download model** to download the 819 MB model and select it automatically. Allow about 1.7 GB of free space while the download is being installed. To use an offline copy, click **Import model ZIP**, or click **Select model folder** and **Save**.
4. Open Notepad. Hold **Right Ctrl**, speak a short sentence, and release. Try English and Hindi/Hinglish. With the tested model, English stays English and Hindi words are written in the Latin alphabet.
5. If you prefer faster repeated dictation, turn on **Keep model loaded for faster dictation** and click **Save**. This keeps the model in memory and increases idle RAM usage and, with CUDA, idle GPU memory usage.

Imported models live under `%LOCALAPPDATA%\RustVoice Desktop\Models`.
