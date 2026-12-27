# K9 openpilot v1.0 models

## Scarab on comma 4

Scarab uses InternalDrivingModel index 3. The two A630 camera pipelines
are installed under rust/bin/driving-models-scarab. The original input is
openpilot v1.0 driving_supercombo.onnx, SHA-256
962396e7909556af6a9c7bfb7ad6db01a8d2c8da0760379eb71efda004cb3548.
The selection takes effect on the next drivingd start. The default and
fallback remain CD210. A previous scarab-v1 Orin pick resolves to the
default connection without changing the internal preference.

## Springbok 1.0 on Jetson Orin

The Jetson picker uses comma.ai's [official ONNX](https://huggingface.co/commaai/openpilot_driving_models/blob/64907183bd7315d3f263eed10e0339e611b4e1e0/96459b27-133d-440c-9c50-3eb0f95bcb58/32768/big_driving_supercombo.onnx).
The checkpoint ends in 96459b27-133d-440c-9c50-3eb0f95bcb58/32768.
The original is 766,137,036 bytes. The pinned JetLink contract is
`rust/crates/jetlink/data/springbok_onnx_v1.json`. The graph takes 12 control
floats, no navigation map, and returns 18,452 values plus recurrent state.

Select Springbok 1.0 under Jetson Orin USB while parked and reconnect.
Keep the original file identity for transfer. The host patches the image
inputs and builds a local TensorRT engine. The CI artifact is the patched
graph for inspection, never a replacement for the original download.
Return to the previous selection to roll back. No default is changed.

Run `python3 tools/k9-models/prepare_jetson.py SOURCE.onnx dist springbok`
to compare 12 frames in ONNX Runtime CPU. ARM64 CI also parses the last
frame in Rust. Device engine construction, latency and driving behavior
require separate validation on the target. Treat the entry as experimental.

The earlier AMD bundle is recorded separately in springbok_v1.json.
The pinned capture contains a native command stream with no recoverable
PROGRAM kernels. The experimental retargeter rejects it. No AMD WMMA
layout is reused by the ONNX path.

## Impala on Jetson Orin

The Jetson picker uses comma.ai's [official Impala ONNX](https://huggingface.co/commaai/openpilot_driving_models/blob/main/0468a55e-bf03-45c9-a32e-e5d05f42b412/24576/big_driving_supercombo.onnx)
(Hugging Face commit `579406b`, uploaded 2026-12-17; the PR #39613 ONNX `7b28765f` was
never uploaded, so `0468a55e` is the official latest Impala ONNX). The original is
764,143,646 bytes, SHA-256
`1c0b59d6b9e5a499cf491bdd7020303f30bd2b022a5fba68ca57d42f4cb2627d`. The pinned JetLink
contract is `rust/crates/jetlink/data/impala_onnx_v1.json`. Like Springbok 1.0 it is a
non-navigation stateful graph: 7 inputs, 4 outputs, 18,452 values with identical
output_slices and no navigation map (12 control floats per frame).

Select Impala under Jetson Orin USB while parked and reconnect; the comma downloads
it from the K9 GitHub release asset `k9-impala-1c0b59d6b9e5a499/impala_onnx_v1.onnx`.
The host patches its uint8 image inputs and builds a local TensorRT engine. Run
`python3 tools/k9-models/prepare_jetson.py SOURCE.onnx dist impala` (also the
`K9 Impala Orin` workflow) to compare 12 frames in ONNX Runtime CPU. Treat the entry as
experimental until the target build and a drive are measured.

The boot gate uses the current signed host release (`host_release.json`, S2b); the
Impala engine is uploaded/sent over JetLink after the runtime connects. A dedicated
K9-signed Impala host release can be prepared with `impala_release.py` (same base
bundle and key flow as Springbok below) once the signing host key is available.

## K9 signed Springbok boot release

The USB boot gate and the TensorRT engine request are separate. A null
`rust/crates/jetlink/data/springbok_host_release.json` means the dedicated
release has not been published. Until then Springbok uses the previous K9
boot release and requests the verified Springbok ONNX after reconnecting.
`springbok_pending_release` is true during that boot gate. The boot model
hash is not evidence of which engine is running.

2026-12-28 (준이님 "모든 모델이 동일하게 나오게 해야지"): every model pin now
shares the same signed host bundle and `source_commit`. The host bundle carries
all committed model specs in `openpilot/selfdrive/modeld/model_catalog`
(`springbock.json` = `833d8f96...`) and its `update_host.py` selects the model
from the manifest model field (`MODEL_SELECTION = 1`, `release_spec` checks the
catalog), so the Springbok pin is the host manifest with only its `model` field
changed to `k9-springbok-833d8f965c5db6dc/big_driving_supercombo.onnx` and
re-signed. No separate Springbok bundle/release is created, and the boot gate
accepts the shared `source_commit`.

On the K9 signing host, use a clean committed checkout with Python 3.11+
and PyCryptodome. Supply the exact runtime asset named in
`rust/crates/jetlink/data/host_release.json` (the shared host bundle).

```sh
python3 tools/k9-models/springbok_release.py \
  --base-bundle "$K9_BASE_BUNDLE" \
  --key "$K9_SIGNING_KEY" --out "$K9_OUT"
```

Omit `--key` only for an offline preview. Keep the key on the signing host.
Never edit a signed manifest. After a parked restart verify that the runtime
reports the full Springbok hash as loaded and the engine is ready. A cached
plan alone does not establish this.

The `K9 JetLink host release` workflow (`.github/workflows/k9-jetlink-release.yml`,
`springbok` job) runs this step for every host pin: it checks out the `rust`
branch, downloads the host bundle named in `host_release.json`, verifies that
the bundle carries the Springbok catalog spec and shared-model updater, signs
the unified manifest with the `K9_JETLINK_SIGNING_KEY` secret, and commits
`springbok_host_release.json` back to `rust`.
