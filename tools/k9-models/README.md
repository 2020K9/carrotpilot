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

## K9 signed Springbok boot release

The USB boot gate and the TensorRT engine request are separate. A null
`rust/crates/jetlink/data/springbok_host_release.json` means the dedicated
release has not been published. Until then Springbok uses the previous K9
boot release and requests the verified Springbok ONNX after reconnecting.
`springbok_pending_release` is true during that boot gate. The boot model
hash is not evidence of which engine is running.

On the K9 signing host, use a clean committed checkout with Python 3.11+
and PyCryptodome. Supply the exact runtime asset named in
`rust/crates/jetlink/data/host_release.json` and the original Springbok ONNX.
The Rust branch is not a complete Python Jetson host checkout. The release
tool reuses the verified K9 archive including the HUD, changes both model
pins, and uses the current recipe commit as a distinct release revision.

```sh
python3 tools/k9-models/springbok_release.py \
  --base-bundle "$K9_BASE_BUNDLE" --onnx "$SPRINGBOK_ONNX" \
  --key "$K9_SIGNING_KEY" --out "$K9_OUT"
```

Omit `--key` only for an offline packaging preview. Keep the key on the
signing host. Publish the two immutable assets at their signed K9 GitHub
release URLs and confirm their sizes and SHA-256 before committing the
generated signed JSON over the null file. Never edit a signed manifest.
Other selections continue to use the original K9 release. After a parked
restart verify that the runtime reports the full Springbok hash as loaded
and the engine is ready. A cached plan alone does not establish this.

The `K9 JetLink host release` workflow (`.github/workflows/k9-jetlink-release.yml`,
`springbok` job) runs this step for every host pin: it checks out the `rust`
branch, downloads the host bundle named in `host_release.json` and the
Springbok ONNX, runs the command above with the `K9_JETLINK_SIGNING_KEY`
secret, creates the release, and commits the signed
`springbok_host_release.json` back to `rust`. The `source_commit` of that
manifest is the `rust` commit the job ran on, which also keeps it distinct
from the host pin's source commit as the boot gate requires.
