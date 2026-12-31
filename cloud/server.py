"""S2T speech-to-text HTTP server for an authorized, HTTPS-enabled host.

No UI, hotkeys, or audio capture. Audio stays in memory and is never logged.
This module is not used by the existing built-in Windows speech worker.
"""

import asyncio
import hmac
import io
import logging
import os
import re
import sys
import time
import wave
from contextlib import asynccontextmanager
from email import policy
from email.parser import BytesParser
from pathlib import Path

import numpy as np

SAMPLE_RATE = 16_000
MAX_SECONDS = 5 * 60
MAX_SAMPLES = SAMPLE_RATE * MAX_SECONDS
MAX_RAW_BYTES = MAX_SAMPLES * 4
MAX_BODY_BYTES = MAX_RAW_BYTES + 64 * 1024  # bounded WAV/container/form overhead
MAX_CHUNK_SECONDS = 30.0
QUIET_CUT_MIN_SECONDS = 25.0
QUIET_CUT_MAX_SECONDS = 30.0
QUIET_CUT_FRAME_SECONDS = 0.02
TRAILING_SILENCE_SECONDS = 0.4
BODY_TIMEOUT_SECONDS = 30
LANGUAGE = "en"
TASK = "transcribe"
TOKEN_RE = re.compile(r"[A-Za-z0-9_-]{32,128}\Z")


class ClientError(Exception):
    """Contains only fixed public error messages, never request content."""

    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status
        self.message = message


def normalize_text(parts: list[str]) -> str:
    cleaned = [" ".join(p.split()) for p in parts if p and p.strip()]
    return " ".join(cleaned).strip()


def split_audio(audio: np.ndarray, sample_rate: int = SAMPLE_RATE) -> list[np.ndarray]:
    """Same quiet boundary algorithm as python/worker.py."""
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


def validate_audio(audio: np.ndarray) -> np.ndarray:
    if audio.size > MAX_SAMPLES:
        raise ClientError(413, "Audio exceeds five minutes")
    if not np.isfinite(audio).all():
        raise ClientError(400, "Audio contains non-finite samples")
    return audio


def decode_raw(data: bytes) -> np.ndarray:
    if len(data) > MAX_RAW_BYTES:
        raise ClientError(413, "Audio exceeds five minutes")
    if len(data) % 4:
        raise ClientError(400, "Raw audio must contain complete float32 samples")
    return validate_audio(np.frombuffer(data, dtype="<f4").astype(np.float32, copy=False))


def decode_wav(data: bytes) -> np.ndarray:
    """Accept uncompressed 16 kHz mono integer PCM WAV in memory."""
    if len(data) > MAX_BODY_BYTES:
        raise ClientError(413, "Request exceeds size limit")
    try:
        with wave.open(io.BytesIO(data), "rb") as stream:
            width = stream.getsampwidth()
            frames = stream.getnframes()
            if (
                stream.getnchannels() != 1
                or stream.getframerate() != SAMPLE_RATE
                or stream.getcomptype() != "NONE"
                or width not in (1, 2, 3, 4)
            ):
                raise ClientError(400, "WAV must be uncompressed 16 kHz mono integer PCM")
            if frames > MAX_SAMPLES:
                raise ClientError(413, "Audio exceeds five minutes")
            raw = stream.readframes(frames)
            if len(raw) != frames * width:
                raise ClientError(400, "Incomplete WAV")
    except (wave.Error, EOFError, ValueError, OSError):
        raise ClientError(400, "Invalid WAV") from None
    if width == 1:
        audio = (np.frombuffer(raw, dtype=np.uint8).astype(np.float32) - 128.0) / 128.0
    elif width == 2:
        audio = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    elif width == 3:
        b = np.frombuffer(raw, dtype=np.uint8).reshape(-1, 3).astype(np.int32)
        values = b[:, 0] | (b[:, 1] << 8) | (b[:, 2] << 16)
        audio = ((values ^ 0x800000) - 0x800000).astype(np.float32) / 8388608.0
    else:
        audio = np.frombuffer(raw, dtype="<i4").astype(np.float32) / 2147483648.0
    return validate_audio(audio)


def decode_multipart(data: bytes, content_type: str) -> np.ndarray:
    # Intentionally never call Request.form() or UploadFile: their temporary
    # upload files may spill audio onto disk. Here even the container is bounded.
    if len(data) > MAX_BODY_BYTES:
        raise ClientError(413, "Request exceeds size limit")
    if len(content_type) > 512 or "\r" in content_type or "\n" in content_type:
        raise ClientError(400, "Invalid multipart content type")
    try:
        header = content_type.encode("ascii")
        message = BytesParser(policy=policy.default).parsebytes(
            b"Content-Type: " + header + b"\r\nMIME-Version: 1.0\r\n\r\n" + data
        )
        if not message.is_multipart() or message.defects:
            raise ValueError
        parts = list(message.iter_parts())
        if len(parts) != 1:
            raise ValueError
        part = parts[0]
        if (
            part.defects
            or part.is_multipart()
            or part.get_content_disposition() != "form-data"
            or part.get_param("name", header="content-disposition") not in ("file", "audio")
            or part.get_content_type() not in ("audio/wav", "audio/x-wav", "application/octet-stream")
            or (part.get("Content-Transfer-Encoding") or "binary").lower() not in ("binary", "8bit")
        ):
            raise ValueError
        payload = part.get_payload(decode=True)
        if not isinstance(payload, bytes):
            raise ValueError
    except (ValueError, TypeError, UnicodeError):
        raise ClientError(400, "Expected one multipart WAV field named file or audio") from None
    return decode_wav(payload)


def body_limit(content_type: str) -> int:
    media = content_type.split(";", 1)[0].strip().lower()
    if media == "application/octet-stream":
        return MAX_RAW_BYTES
    if media in ("audio/wav", "audio/x-wav", "multipart/form-data"):
        return MAX_BODY_BYTES
    raise ClientError(415, "Use raw float32 audio or a supported WAV upload")


def decode_audio(data: bytes, content_type: str) -> np.ndarray:
    media = content_type.split(";", 1)[0].strip().lower()
    if len(data) > body_limit(content_type):
        raise ClientError(413, "Request exceeds size limit")
    if media == "application/octet-stream":
        return decode_raw(data)
    if media in ("audio/wav", "audio/x-wav"):
        return decode_wav(data)
    return decode_multipart(data, content_type)


async def read_bounded(stream, declared_length: str | None, limit: int) -> bytes:
    if declared_length is not None:
        if not declared_length.isascii() or not declared_length.isdecimal() or len(declared_length) > 20:
            raise ClientError(400, "Invalid content length")
        if int(declared_length) > limit:
            raise ClientError(413, "Request exceeds size limit")
    data = bytearray()
    try:
        async with asyncio.timeout(BODY_TIMEOUT_SECONDS):
            async for block in stream:
                if len(block) > limit - len(data):
                    raise ClientError(413, "Request exceeds size limit")
                data.extend(block)
    except TimeoutError:
        raise ClientError(408, "Timed out reading request body") from None
    if declared_length is not None and len(data) != int(declared_length):
        raise ClientError(400, "Incomplete request body")
    return bytes(data)


def token_is_valid(headers: list[str], configured: str) -> bool:
    # Missing or duplicated tokens fail closed. Reject credentials in query or
    # body; authenticate exclusively with the header before reading any audio.
    return (
        len(headers) == 1
        and TOKEN_RE.fullmatch(headers[0]) is not None
        and hmac.compare_digest(headers[0], configured)
    )


def transcribe_audio(model, audio: np.ndarray) -> dict:
    """Identical request decoding choices and chunk semantics to local worker."""
    if audio.size == 0:
        return {"text": "", "elapsed": 0.0, "audio_seconds": 0.0, "chunks": 0}
    speech_seconds = audio.size / SAMPLE_RATE
    trailing = np.zeros(int(SAMPLE_RATE * TRAILING_SILENCE_SECONDS), dtype=np.float32)
    chunks = split_audio(np.concatenate([audio, trailing]))
    started = time.perf_counter()
    parts: list[str] = []
    for chunk in chunks:
        segments, _info = model.transcribe(
            chunk,
            language=LANGUAGE,
            task=TASK,
            beam_size=5,
            vad_filter=False,
            condition_on_previous_text=False,
            without_timestamps=True,
        )
        parts.extend(seg.text for seg in segments)
    return {
        "text": normalize_text(parts),
        "elapsed": time.perf_counter() - started,
        "audio_seconds": speech_seconds,
        "chunks": len(chunks),
    }


def load_model():
    # The host operator stages exactly the approved CT2 model before starting
    # this service. Never fetch weights or use an alternative model at runtime.
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
    os.environ["CT2_VERBOSE"] = "0"
    import ctranslate2
    from faster_whisper import WhisperModel

    ctranslate2.set_log_level(logging.CRITICAL)
    model_dir = os.environ.get("S2T_MODEL_DIR") or str(
        Path(__file__).resolve().parent.parent / "models" / "apex-ct2"
    )
    device = os.environ.get("S2T_DEVICE", "cuda")
    if device not in ("cuda", "cpu"):
        raise RuntimeError("S2T_DEVICE must be cuda or cpu")
    compute_type = "int8_float16" if device == "cuda" else "int8"
    if device == "cuda" and ctranslate2.get_cuda_device_count() == 0:
        raise RuntimeError("CUDA unavailable")
    # A GPU host must fail closed if CUDA is broken, rather than hide the
    # problem by silently falling back to CPU. CPU is an explicit alternative.
    options = {"device": device, "compute_type": compute_type, "local_files_only": True, "num_workers": 1}
    if device == "cpu":
        options["cpu_threads"] = min(8, os.cpu_count() or 4)
    model = WhisperModel(model_dir, **options)
    segments, _info = model.transcribe(
        np.zeros(SAMPLE_RATE // 2, dtype=np.float32),
        language=LANGUAGE,
        task=TASK,
        beam_size=1,
        vad_filter=False,
        condition_on_previous_text=False,
        without_timestamps=True,
    )
    list(segments)
    return model


def create_app():
    """ASGI application factory; model loads once on startup, only when served."""
    from fastapi import FastAPI, Request
    from fastapi.responses import JSONResponse
    from starlette.concurrency import run_in_threadpool

    logging.disable(logging.CRITICAL)

    @asynccontextmanager
    async def lifespan(app):
        token = os.environ.get("TOKEN", "")
        if TOKEN_RE.fullmatch(token) is None:
            raise RuntimeError("Configure a strong TOKEN secret before startup")
        app.state.token = token
        app.state.request_lock = asyncio.Lock()
        try:
            app.state.model = load_model()
        except Exception:
            raise RuntimeError("Speech model failed to initialize; check staged model and device") from None
        try:
            yield
        finally:
            app.state.model = None

    # No docs/OpenAPI exposure is needed for a personal speech endpoint.
    app = FastAPI(lifespan=lifespan, debug=False, docs_url=None, redoc_url=None, openapi_url=None)

    @app.get("/health")
    async def health():
        return {"status": "ok", "model_loaded": getattr(app.state, "model", None) is not None}

    @app.post("/transcribe")
    async def transcribe(request: Request):
        def reply_error(code: int, message: str):
            return JSONResponse({"error": message}, status_code=code, headers={"Cache-Control": "no-store"})

        if not token_is_valid(request.headers.getlist("x-s2t-token"), app.state.token):
            return reply_error(401, "Token rejected")
        # Do not queue unlimited audio in memory or run concurrent model calls.
        if app.state.request_lock.locked():
            return reply_error(429, "Speech service busy")
        async with app.state.request_lock:
            try:
                content_types = request.headers.getlist("content-type")
                lengths = request.headers.getlist("content-length")
                if len(content_types) != 1 or len(lengths) > 1:
                    raise ClientError(400, "Invalid request headers")
                if request.headers.get("content-encoding", "identity").lower() != "identity":
                    raise ClientError(415, "Compressed request bodies are not supported")
                content_type = content_types[0]
                limit = body_limit(content_type)
                # Await body streaming only after token verification.
                data = await read_bounded(request.stream(), lengths[0] if lengths else None, limit)
                audio = decode_audio(data, content_type)
                result = await run_in_threadpool(transcribe_audio, app.state.model, audio)
                return JSONResponse(result, headers={"Cache-Control": "no-store"})
            except ClientError as exc:
                return reply_error(exc.status, exc.message)
            except Exception:
                # Never leak exception details or echo any audio/transcript/token.
                return reply_error(500, "Transcription failed")

    return app


def self_test() -> None:
    """In-memory synthetic checks; no model, listener, network, or user data."""
    from types import SimpleNamespace

    def rejected(fn, status):
        try:
            fn()
        except ClientError as exc:
            assert exc.status == status, (exc.status, status)
        else:
            raise AssertionError("Expected rejected input")

    token = "test_" + "a" * 32
    assert token_is_valid([token], token)
    assert not token_is_valid([], token)
    assert not token_is_valid([token, token], token)
    assert not token_is_valid(["wrong_" + "a" * 32], token)

    raw = np.array([0.25, -0.75], dtype="<f4").tobytes()
    assert np.array_equal(decode_audio(raw, "application/octet-stream"), [0.25, -0.75])
    rejected(lambda: decode_raw(b"123"), 400)
    rejected(lambda: decode_raw(np.array([np.nan], dtype="<f4").tobytes()), 400)
    rejected(lambda: decode_raw(bytes(MAX_RAW_BYTES + 4)), 413)
    rejected(lambda: decode_audio(b"", "text/plain"), 415)

    buf = io.BytesIO()
    with wave.open(buf, "wb") as stream:
        stream.setnchannels(1)
        stream.setsampwidth(2)
        stream.setframerate(SAMPLE_RATE)
        stream.writeframes(np.array([-32768, 16384], dtype="<i2").tobytes())
    wav = buf.getvalue()
    assert np.array_equal(decode_audio(wav, "audio/wav"), [-1.0, 0.5])
    assert np.array_equal(
        decode_audio(
            b'--s2t-boundary\r\nContent-Disposition: form-data; name="file"; filename="synthetic.wav"\r\n'
            b"Content-Type: audio/wav\r\n\r\n" + wav + b"\r\n--s2t-boundary--\r\n",
            "multipart/form-data; boundary=s2t-boundary",
        ),
        [-1.0, 0.5],
    )
    rejected(lambda: decode_wav(wav[:-2]), 400)
    rejected(lambda: decode_multipart(b"invalid", "multipart/form-data; boundary=x"), 400)

    audio = np.ones(SAMPLE_RATE * 31, dtype=np.float32)
    quiet_start = int(SAMPLE_RATE * 27)
    audio[quiet_start : quiet_start + int(SAMPLE_RATE * 0.02)] = 0
    chunks = split_audio(audio)
    assert len(chunks) == 2 and len(chunks[0]) == quiet_start
    assert np.array_equal(np.concatenate(chunks), audio)

    class FakeModel:
        def __init__(self):
            self.calls = []

        def transcribe(self, chunk, **options):
            self.calls.append((chunk, options))
            return [SimpleNamespace(text="  one   two  "), SimpleNamespace(text=" ")], None

    fake = FakeModel()
    result = transcribe_audio(fake, np.ones(SAMPLE_RATE, dtype=np.float32))
    assert result["audio_seconds"] == 1.0 and result["chunks"] == 1
    assert result["text"] == "one two"
    chunk, options = fake.calls[0]
    assert len(chunk) == int(SAMPLE_RATE * 1.4)
    assert not np.any(chunk[SAMPLE_RATE:])
    assert options == dict(
        language="en", task="transcribe", beam_size=5, vad_filter=False,
        condition_on_previous_text=False, without_timestamps=True,
    )
    assert transcribe_audio(fake, np.empty(0, dtype=np.float32))["chunks"] == 0
    assert len(fake.calls) == 1

    async def stream(blocks):
        for block in blocks:
            yield block

    async def check_stream():
        assert await read_bounded(stream([b"12", b"34"]), "4", 4) == b"1234"
        for blocks, length, limit, status in (
            ([b"12345"], None, 4, 413),
            ([b"12"], "4", 4, 400),
            ([b"12"], "5", 4, 413),
        ):
            try:
                await read_bounded(stream(blocks), length, limit)
            except ClientError as exc:
                assert exc.status == status
            else:
                raise AssertionError("Expected request-size rejection")

    asyncio.run(check_stream())
    print("S2T server synthetic self-test: PASS (token, raw/WAV/multipart, size, quiet split, decode settings)")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    elif not sys.argv[1:]:
        import uvicorn

        uvicorn.run(
            create_app(),
            host=os.environ.get("S2T_BIND_HOST", "127.0.0.1"),
            port=int(os.environ.get("S2T_PORT", "8000")),
            workers=1,
            access_log=False,
            log_level="critical",
            limit_concurrency=8,
        )
    else:
        raise SystemExit("Usage: server.py [--self-test]")
