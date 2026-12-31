# Colab T4 speech API validation — three notebook cells

**Verified on 2026-12-30** in the user's
[Colab notebook](https://colab.research.google.com/drive/1dQVjxqJ9bHhG5Fknuuo1TWaJgWRWN50d).
This is an authorized, interactive GPU experiment with the actual S2T FastAPI
application, tested by its in-process TestClient. It does not start an HTTP
listener, tunnel, proxy, external endpoint, or persistent web service.

Before rerunning, choose **T4 GPU** in the same Colab account, open the
notebook, and use the exact project `cloud/server.py`. Run the following
three cells in order. Upload only that project source file as
`/content/server.py` using Colab's Files panel before Cell 3; no microphone
audio is uploaded or recorded. The model download is the public original
Apache-2.0 model and requires no Hugging Face account, private repo, or token.
No Google Drive mount is required. Internet and GPU availability may vary.

## Cell 1 — dependencies and GPU check

```python
import subprocess, sys
from importlib.metadata import version

subprocess.run(
    [sys.executable, "-m", "pip", "install", "-q",
     "faster-whisper==1.2.1", "ctranslate2==4.9.5", "av==16.1.0",
     "huggingface-hub", "transformers", "accelerate",
     "fastapi", "uvicorn", "httpx",
     "nvidia-cublas-cu12", "nvidia-cudnn-cu12==9.*", "nvidia-cuda-runtime-cu12"],
    check=True,
)
subprocess.run(
    ["nvidia-smi", "--query-gpu=name,memory.total", "--format=csv,noheader"],
    check=True,
)
for package in (
    "faster-whisper", "ctranslate2", "av", "numpy", "huggingface-hub",
    "transformers", "torch", "accelerate", "fastapi", "uvicorn", "httpx",
    "nvidia-cublas-cu12", "nvidia-cudnn-cu12", "nvidia-cuda-runtime-cu12",
):
    print(package, version(package))
```

The three speech-worker pins come from the existing project. The exact complete
package version list from the successful Colab run was not recorded; the
printed versions above preserve it on future runs. The exact model bytes
are checked in Cell 2; do not silently accept a different model hash.
Keep the Colab-provided compatible PyTorch/CUDA 12 environment.

## Cell 2 — public pinned model and exact CT2 conversion

```python
from pathlib import Path
from hashlib import sha256
from huggingface_hub import snapshot_download
from ctranslate2.converters import TransformersConverter
import time

repo = "Oriserve/Whisper-Hindi2Hinglish-Apex"
revision = "f3214eed20b4e4d4144e739982d911f87b9cb223"
source = Path("/content/apex-hf-source")
out = Path("/content/apex-ct2")
expected_sha256 = "9d95fd199fcdd3f4423894a2b97d1e7939fb3164b02d76051111017ab3fe39ff"
expected_size = 814054531

if not (out / "model.bin").exists():
    started = time.perf_counter()
    snapshot_download(
        repo_id=repo, revision=revision, token=False,
        local_dir=str(source),
        allow_patterns=["*.safetensors", "*.json", "*.txt", "*.model"],
    )
    print("source download seconds:", round(time.perf_counter() - started, 2))
    copy_names = [
        name for name in (
            "tokenizer.json", "preprocessor_config.json", "generation_config.json",
        ) if (source / name).is_file()
    ]
    TransformersConverter(
        str(source), copy_files=copy_names, low_cpu_mem_usage=True,
        trust_remote_code=False,
    ).convert(str(out), quantization="int8", force=False)

model_bin = out / "model.bin"
assert model_bin.stat().st_size == expected_size, "Unexpected CT2 binary size"
with model_bin.open("rb") as stream:
    digest = sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
assert digest.hexdigest() == expected_sha256, "Unexpected CT2 binary SHA-256"
print("Exact CT2 int8 model verified:", model_bin.stat().st_size, digest.hexdigest())
```

This conversion does not alter the model on the Windows PC. If a partial or
different conversion is present, the run stops instead of overriding it; use
a new clean runtime to repeat the conversion. The pinned
[official model revision](https://huggingface.co/Oriserve/Whisper-Hindi2Hinglish-Apex/tree/f3214eed20b4e4d4144e739982d911f87b9cb223)
contains the source safetensors rather than the CT2 binary.

## Cell 3 — actual API test in memory, no listener

Upload `cloud/server.py` to `/content/server.py` if it
isn't already present. The following uses a fresh child Python process so
its CUDA loader sees the compatible cuBLAS/cuDNN/runtime library paths from
startup. A random API token exists only in that process environment and
is never printed or written to a file. Test input is one second of synthetic
silence, not private speech.

```python
import os, site, sys, subprocess, secrets
from pathlib import Path

assert Path("/content/server.py").is_file(), "Upload cloud/server.py first"
library_dirs = []
for base in site.getsitepackages():
    for package in ("cublas", "cudnn", "cuda_runtime"):
        candidate = Path(base) / "nvidia" / package / "lib"
        if candidate.is_dir() and str(candidate) not in library_dirs:
            library_dirs.append(str(candidate))
assert all(any(f"/nvidia/{p}/lib" in d for d in library_dirs)
           for p in ("cublas", "cudnn", "cuda_runtime")), "CUDA 12 libraries missing"

env = os.environ.copy()
env["LD_LIBRARY_PATH"] = ":".join(
    library_dirs + ([env["LD_LIBRARY_PATH"]] if env.get("LD_LIBRARY_PATH") else [])
)
env["S2T_MODEL_DIR"] = "/content/apex-ct2"
env["S2T_DEVICE"] = "cuda"
env["TOKEN"] = secrets.token_hex(16)
env["PYTHONDONTWRITEBYTECODE"] = "1"

code = """
import os, time
import numpy as np
from fastapi.testclient import TestClient
from server import create_app

token = os.environ["TOKEN"]
media = {"Content-Type": "application/octet-stream"}
valid = {**media, "X-S2T-Token": token}
wrong = {**media, "X-S2T-Token": "0" * 32}
if wrong["X-S2T-Token"] == token:
    wrong["X-S2T-Token"] = "1" * 32
raw = np.zeros(16000, dtype="<f4").tobytes()

started = time.perf_counter()
with TestClient(create_app()) as client:
    startup = time.perf_counter() - started
    health = client.get("/health")
    assert health.status_code == 200 and health.json() == {
        "status": "ok", "model_loaded": True
    }
    rejected = client.post("/transcribe", headers=wrong, content=raw)
    assert rejected.status_code == 401
    passed = client.post("/transcribe", headers=valid, content=raw)
    assert passed.status_code == 200
    result = passed.json()
    assert (isinstance(result["text"], str) and result["audio_seconds"] == 1.0
            and result["chunks"] == 1 and result["elapsed"] >= 0)
    invalid = client.post("/transcribe", headers=valid, content=b"abc")
    assert invalid.status_code == 400
    print("health:", health.status_code, "startup seconds:", round(startup, 5))
    print("wrong token:", rejected.status_code)
    print("valid synthetic audio:", passed.status_code,
          "inference seconds:", round(result["elapsed"], 5),
          "samples seconds:", result["audio_seconds"], "chunks:", result["chunks"])
    print("malformed audio:", invalid.status_code)
"""
try:
    subprocess.run([sys.executable, "-B", "-c", code],
                   env=env, cwd="/content", check=True)
finally:
    env.pop("TOKEN", None)
```

### Actual evidence from the completed run

| Check | Observed |
| --- | --- |
| GPU | Tesla T4, 15,360 MiB |
| Public source snapshot download | 17.4 seconds |
| CT2 model.bin size | 814,054,531 bytes |
| CT2 model.bin SHA-256 | `9d95fd199fcdd3f4423894a2b97d1e7939fb3164b02d76051111017ab3fe39ff` |
| CUDA model startup and health | 1.81 seconds; HTTP 200, model loaded |
| Wrong token | HTTP 401 |
| Valid synthetic 1-second audio | HTTP 200, 0.26357 seconds inference, 1 chunk |
| Malformed raw audio | HTTP 400 |

This verifies the actual GPU inference implementation and server application
HTTP contract in-process, not a network-facing Cloud API. There is no
external API base URL or stable token to enter in Windows Settings. A user
authorized proper HTTPS host (or a separate authenticated experimental
Colab API/Jupyter integration) is required for external Windows Cloud mode
verification. The official Colab programmatic API does not expose this
custom `/transcribe` endpoint. No private audio, transcript, or credential
was transmitted or persisted by this experiment. Colab runtimes may stop;
rerun only as needed and respect the account's dynamic free quota.
