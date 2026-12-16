# K9 openpilot v1.0 models for Jetson

## Scarab (done)

`prepare_jetson.py` takes the pinned official `driving_supercombo.onnx`
(SHA-256 in `rust/crates/jetlink/data/scarab_v1.json`), patches it into a
JetLink TensorRT input, and compares 12 recurrent frames against the
original. CI job `models` uploads `scarab-v1-jetson-onnx`; job `rust` runs
the ARM64 JetLink tests against its outputs.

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
