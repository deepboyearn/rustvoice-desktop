"""S2T speech-to-text worker (the ONLY Python part of the app).

Started once by the Rust app (src/transcriber.rs) and kept alive so the
faster-whisper model stays loaded in memory. This file does speech recognition
only: no UI, no hotkeys, no audio capture, no clipboard, no history.

Model: Oriserve/Whisper-Hindi2Hinglish-Apex (Whisper large-v3-turbo fine-tune),
converted to CTranslate2 int8 in models/apex-ct2.

Device: CUDA is used when a GPU is available and a tiny probe pass succeeds
(int8_float16, much faster); otherwise it falls back silently to CPU int8.

Protocol (binary on stdin, JSON lines on stdout):

  startup        -> {"ready": true, "device": "cuda", "compute_type": "int8_float16"}
  request        -> 4-byte little-endian uint32 N (bytes), then N bytes of mono
                    float32 little-endian samples at 16 kHz
  response       -> {"id": <n>, "text": "...", "elapsed": <s>, "audio_seconds": <s>, "chunks": <n>}
                    or {"id": <n>, "error": "..."}
  N == 0         -> exit

Transcript text is only ever written to stdout for the app to insert; nothing
is logged and no audio is written to disk.
"""

from __future__ import annotations

import argparse
import json
import os
import struct
import sys
import time
from pathlib import Path

import numpy as np

SAMPLE_RATE = 16_000
MAX_CHUNK_SECONDS = 30.0
# Audio longer than 30 s is cut at the quietest point between these two marks
# (instead of exactly at 30 s), so a word is not split in half at the boundary.
QUIET_CUT_MIN_SECONDS = 25.0
QUIET_CUT_MAX_SECONDS = 30.0
QUIET_CUT_FRAME_SECONDS = 0.02
# Trailing silence appended to every request (after trimming) so the model can
# close the last sentence instead of stopping at the final word.
TRAILING_SILENCE_SECONDS = 0.4
LANGUAGE = "en"  # keep "en": "hi" produces Devanagari for this model
TASK = "transcribe"


def normalize_text(parts: list[str]) -> str:
    cleaned = [" ".join(p.split()) for p in parts if p and p.strip()]
    return " ".join(cleaned).strip()


def split_audio(audio: np.ndarray, sample_rate: int = SAMPLE_RATE) -> list[np.ndarray]:
    """Cut audio into chunks of at most MAX_CHUNK_SECONDS.

    Audio up to 30 s is one chunk. Longer audio is cut at the quietest 20 ms frame
    between 25 s and 30 s (measured from the current chunk start), then the rest
    is treated the same way, so no cut lands blindly on the 30 s boundary.
    """
    max_samples = int(sample_rate * MAX_CHUNK_SECONDS)
    if audio.size <= max_samples:
        return [audio]
    lo = int(sample_rate * QUIET_CUT_MIN_SECONDS)
    hi = int(sample_rate * QUIET_CUT_MAX_SECONDS)
    frame = max(1, int(sample_rate * QUIET_CUT_FRAME_SECONDS))
    chunks: list[np.ndarray] = []
    start = 0
    while audio.size - start > max_samples:
        end_limit = start + max_samples
        search_start = start + lo
        search_end = min(start + hi, end_limit)
        n_frames = (search_end - search_start) // frame
        if n_frames <= 0:
            cut = end_limit
        else:
            window = audio[search_start : search_start + n_frames * frame].reshape(n_frames, frame)
            rms = np.sqrt(np.mean(window.astype(np.float64) ** 2, axis=1))
            cut = search_start + int(np.argmin(rms)) * frame
        chunks.append(audio[start:cut])
        start = cut
    chunks.append(audio[start:])
    return chunks


def enable_bundled_cuda_libs() -> None:
    """CTranslate2 loads cuBLAS at runtime; put the pip-installed NVIDIA DLL
    (nvidia-cublas-cu12) on the search path first."""
    root = Path(os.environ.get("S2T_RUNTIME_ROOT") or Path(__file__).resolve().parent.parent)
    nvidia = root / ".venv" / "Lib" / "site-packages" / "nvidia"
    if not nvidia.is_dir():
        return
    for sub in ("cublas",):
        bin_dir = nvidia / sub / "bin"
        if bin_dir.is_dir():
            try:
                os.add_dll_directory(str(bin_dir))
            except (OSError, AttributeError):
                pass
            os.environ["PATH"] = str(bin_dir) + os.pathsep + os.environ.get("PATH", "")


def load_model(model_dir: str, device: str, cpu_threads: int, compute_type: str | None = None):
    from faster_whisper import WhisperModel

    def make(dev: str, ct: str) -> WhisperModel:
        kwargs = {"device": dev, "compute_type": ct, "local_files_only": True, "num_workers": 1}
        if dev == "cpu" and cpu_threads > 0:
            kwargs["cpu_threads"] = cpu_threads
        return WhisperModel(model_dir, **kwargs)

    want_cuda = device in ("auto", "cuda")
    if want_cuda:
        try:
            import ctranslate2

            if ctranslate2.get_cuda_device_count() > 0:
                ct = compute_type if (compute_type and "float16" in compute_type) else "int8_float16"
                model = make("cuda", ct)
                # Consume a tiny silent pass so a broken driver fails here, not on the first word.
                segs, _ = model.transcribe(
                    np.zeros(SAMPLE_RATE // 2, dtype=np.float32),
                    language=LANGUAGE,
                    task=TASK,
                    beam_size=1,
                    vad_filter=False,
                    condition_on_previous_text=False,
                    without_timestamps=True,
                )
                list(segs)
                return model, "cuda", ct
            if device == "cuda":
                print("CUDA requested but not detected; falling back to CPU int8", file=sys.stderr)
        except Exception as exc:  # noqa: BLE001 - any CUDA problem means CPU fallback
            print(f"CUDA not usable ({type(exc).__name__}: {exc}); using CPU int8", file=sys.stderr)

    ct = "int8"
    return make("cpu", ct), "cpu", ct


def main() -> int:
    parser = argparse.ArgumentParser(description="S2T faster-whisper worker")
    parser.add_argument("--model-dir", required=True)
    parser.add_argument("--device", choices=("auto", "cpu", "cuda"), default=os.environ.get("S2T_DEVICE", "auto"))
    parser.add_argument("--cpu-threads", type=int, default=0)
    args = parser.parse_args()

    os.environ.setdefault("HF_HUB_OFFLINE", "1")
    os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")
    os.environ.setdefault("OMP_NUM_THREADS", str(args.cpu_threads or min(8, os.cpu_count() or 4)))
    if args.device in ("auto", "cuda"):
        enable_bundled_cuda_libs()

    out = sys.stdout.buffer
    stdin = sys.stdin.buffer

    def send(obj: dict) -> None:
        out.write((json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8"))
        out.flush()

    try:
        model, device, compute_type = load_model(args.model_dir, args.device, args.cpu_threads)
    except Exception as exc:  # noqa: BLE001
        send({"ready": False, "error": f"{type(exc).__name__}: {exc}"})
        return 2

    send({"ready": True, "device": device, "compute_type": compute_type})

    seq = 0
    while True:
        header = stdin.read(4)
        if len(header) < 4:
            break
        (n_bytes,) = struct.unpack("<I", header)
        if n_bytes == 0:
            break
        raw = bytearray()
        while len(raw) < n_bytes:
            chunk = stdin.read(n_bytes - len(raw))
            if not chunk:
                break
            raw.extend(chunk)
        if len(raw) < n_bytes:
            break
        seq += 1
        try:
            audio = np.frombuffer(bytes(raw), dtype="<f4").astype(np.float32, copy=False)
            if audio.size == 0:
                send({"id": seq, "text": "", "elapsed": 0.0, "audio_seconds": 0.0, "chunks": 0})
                continue
            speech_seconds = audio.size / SAMPLE_RATE
            # Append trailing silence so the last sentence is finished, not clipped.
            trailing = np.zeros(int(SAMPLE_RATE * TRAILING_SILENCE_SECONDS), dtype=np.float32)
            audio = np.concatenate([audio, trailing])
            chunks = split_audio(audio)
            started = time.perf_counter()
            parts: list[str] = []
            for chunk in chunks:
                segments, _info = model.transcribe(
                    chunk,
                    language=LANGUAGE,
                    task=TASK,
                    beam_size=5,
                    no_speech_threshold=float(os.environ.get("S2T_NO_SPEECH_THRESHOLD", "0.6")),
                    vad_filter=False,
                    condition_on_previous_text=False,
                    without_timestamps=True,
                )
                parts.extend(seg.text for seg in segments)
            elapsed = time.perf_counter() - started
            send(
                {
                    "id": seq,
                    "text": normalize_text(parts),
                    "elapsed": elapsed,
                    "audio_seconds": speech_seconds,
                    "chunks": len(chunks),
                }
            )
        except Exception as exc:  # noqa: BLE001
            send({"id": seq, "error": f"{type(exc).__name__}: {exc}"})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
