# S2T HTTP speech-to-text backend (optional)

This is the server for the **opt-in** Cloud API setting or optional loopback
Local server setting. The bundled local speech worker is unchanged. No service
is deployed by adding these files.

## Important hosting limitation

Google Colab's [official usage rules](https://research.google.com/colaboratory/faq.html)
restrict managed runtimes serving unrelated external web services or using
remote proxies. Do not deploy a public tunnel, background proxy, or always-on
API in a free managed Colab runtime. The official
[Colab REST API](https://developers.google.com/colab/api/reference/rest) and
[hosted MCP](https://developers.google.com/colab/api/reference/mcp) now
support authorized headless Jupyter execution, subject to each account's
entitlement and quotas. They are not a drop-in endpoint for S2T's custom
HTTP protocol. Repetitive standalone use is not established as permitted
under the free-tier limits. The actual GPU experiment here is a notebook
TestClient test, not an externally reachable service.

For a real HTTPS endpoint choose a host whose terms expressly allow hosting
custom model APIs, for example a dedicated authorized VM or a supported serverless
model application deployment. No model upload, account creation, paid hardware,
or exposure should occur without the operator's approval. Costs and free-credit
eligibility depend on the account and hardware.

- [Lightning AI free/paid Studio pricing](https://lightning.ai/pricing):
  one free CPU Studio, periodic restarts (four hours on the free plan); its
  [documented HTTP port feature](https://lightning.ai/docs/platform/build/ai-studio/deploy-on-public-ports)
  supports FastAPI testing. CPU int8 is an explicit option; measure its latency.
  Paid GPU use or promotional credits must be confirmed separately.
- [Modal](https://modal.com/pricing):
  custom GPU FastAPI deployments are supported, including T4. Starter pricing
  includes compute credits, but the [billing rules](https://modal.com/docs/guide/billing)
  require a payment method. Confirm the user's cost limit and provider-side
  spend cap before using resources. Use the provider's authorization gateway
  when available, not merely an unguessable URL.
- [Hugging Face Spaces](https://huggingface.co/docs/hub/spaces-overview):
  check current account eligibility and hardware. CPU Basic has no hourly
  charge but compute Spaces generally require a paid plan; free ZeroGPU
  Gradio hosting is quota-limited, and compatibility with persistent
  CTranslate2 int8_float16 is not established. Do not claim a verified GPU
  backend on those grounds.

## Protocol

- GET `/health` returns `{"status":"ok","model_loaded":true}` when the
  one-time startup load succeeds.
- POST `/transcribe` requires header `X-S2T-Token` matching the host's
  `TOKEN` secret. Bad/missing tokens return 401 before the body is read.
- Body: `application/octet-stream`, concatenated little-endian float32 mono
  samples, exactly 16,000 samples/s, **no** 4-byte length prefix. Optional
  `audio/wav` / `audio/x-wav` direct WAV body or multipart field named
  `file` or `audio`: uncompressed mono 16 kHz integer PCM (8/16/24/32-bit).
  No temporary or uploaded audio file is created by this code.
- 5 minutes / 4,800,000 samples max, up to 19,200,000 raw bytes; WAV/multipart
  overhead also bounded. Malformed, non-finite, unsupported, and oversized
  payloads are rejected. One request at a time; busy returns 429.
- Response: `{"text":"...","elapsed":0.1,"audio_seconds":1.0,"chunks":1}`.
  Error response: `{"error":"..."}` with an appropriate HTTP status code.
- Same Apex CT2 model; `language="en"`, `task="transcribe"`, beam size 5,
  `vad_filter=False`, `condition_on_previous_text=False`,
  `without_timestamps=True`; appends 0.4 seconds of silence, splits >30
  seconds on the quietest 20 ms window between 25 and 30 seconds, then joins
  normalized text. No text, token or audio is logged. No fallback model.

## Test or deploy on an authorized Linux host

1. Copy only `cloud/server.py` and the exact existing
   `models/apex-ct2` model folder to the permitted host. A private Hugging
   Face repository can be used as a **staging** step only with the owner’s
   explicit approval and a scoped write/read token; do not publish or modify
   local weights. Keep provider secrets out of files and notebooks. Avoid
   Google Drive if following the original setup goal.
2. Use a Python 3.12 environment on the host. Install the same speech model
   dependencies used by the Windows worker where supported on that host:
   `faster-whisper==1.2.1`, `ctranslate2==4.9.5`, `av==16.1.0`,
   `numpy==2.6.0` and compatible FastAPI/Uvicorn releases.
   CUDA requires compatible NVIDIA drivers and cuBLAS/cuDNN; use the official
   [faster-whisper dependency guidance](https://github.com/SYSTRAN/faster-whisper).
   Pin and record successfully tested host versions before deployment. Do not
   change the Windows worker's requirements merely for this remote host.
3. Configure `S2T_MODEL_DIR` to the staged model directory (default:
   `models/apex-ct2` relative to server folder's parent), `TOKEN` as a
   provider secret (generate random 32-character hex with
   `secrets.token_hex(16)` privately), and optionally `S2T_DEVICE=cpu`.
   GPU mode defaults to CUDA int8_float16 and fails startup if no working
   GPU; CPU int8 must be explicitly chosen. Startup performs a silent probe.
4. Run the server via `python cloud/server.py`. Default bind:
   `127.0.0.1:8000`. Optional `S2T_PORT` changes the port. Only on a
   permitted host with authenticated TLS ingress and an explicitly approved
   exposure, set `S2T_BIND_HOST=0.0.0.0` and configure the provider ingress
   to that port. Never send dictation over ordinary internet HTTP. Configure
   gateway authentication/rate/body caps before accepting speech, disable
   proxy access/body/header logging and avoid platforms that retain audio.
   A strong application token alone is not a substitute for a provider-side
   spending or access limit. If using an ASGI factory host, entry point is
   `cloud.server:create_app` (factory), one worker, no access logs.
5. Before exposing mic audio, verify with in-memory synthetic float32 audio:
   GET health, bad/missing token (401), valid token (200 JSON), malformed and
   over-limit input (400/413), and endpoint response timing. Keep synthetic
   and real test data separate. Then enter only the verified HTTPS base URL
   and exact API token in the Windows Settings, select Cloud API, and record
   a short clip only with the user's knowledge that the clip leaves the PC.
   No actual API URL or credential is embedded in this repository.

## Actual Colab T4 validation (2026-12-30)

The user's [Colab notebook](https://colab.research.google.com/drive/1dQVjxqJ9bHhG5Fknuuo1TWaJgWRWN50d)
ran the actual project FastAPI speech server via an in-process TestClient
using a Tesla T4 (15,360 MiB). The public pinned Apex source revision
`f3214eed20b4e4d4144e739982d911f87b9cb223` downloaded in 17.4 s; the
converted CT2 int8 binary matched the exact expected 814,054,531 bytes and
SHA-256 `9d95fd199fcdd3f4423894a2b97d1e7939fb3164b02d76051111017ab3fe39ff`.
Model startup took 1.81 s, health returned 200, wrong token 401, valid
1-second synthetic audio 200 (0.26357 s inference, one chunk), malformed
audio 400. CUDA 12 child-process library paths included cuBLAS, cuDNN 9
and CUDA runtime, with no silent CPU fallback.

[Three reproducible notebook cells and detailed evidence](colab_server.md)
are provided. No real microphone audio, transcript, persistent token, public
tunnel, HTTP listener or external endpoint was used. This confirms actual
GPU inference and the FastAPI application's in-process HTTP contract;
external HTTPS and live Windows Cloud mode acceptance remain unverified.
A free Colab runtime is not guaranteed to remain available, and the
official programmatic Colab Jupyter protocol requires its own OAuth,
quota/project checks and a separate client implementation.

## Local synthetic validation

With the project's existing speech-worker dependencies:

```powershell
$env:PYTHONPATH = "$PWD\.venv\Lib\site-packages"
$env:PYTHONDONTWRITEBYTECODE = "1"
$python = Get-ChildItem '.cache\python' -Directory -Filter 'cpython-3.12.14-*' |
    ForEach-Object { Join-Path $_.FullName 'python.exe' } |
    Where-Object { Test-Path $_ } | Select-Object -First 1
& $python -B cloud/server.py --self-test
```

This test runs synthetic data, a fake speech model and in-memory stream checks.
It does not load model weights, start an HTTP server or access the network.
Actual startup/HTTP/GPU/live transcription acceptance remains a separate test
on the chosen authorized host.
