# K9 openpilot v1.0 models for Jetson

## Scarab (done)

`prepare_jetson.py` takes the pinned official `driving_supercombo.onnx`
(SHA-256 in `rust/crates/jetlink/data/scarab_v1.json`), patches it into a
JetLink TensorRT input, and compares 12 recurrent frames against the
original. CI job `models` uploads `scarab-v1-jetson-onnx`; job `rust` runs
the ARM64 JetLink tests against its outputs.

## Springbok (pinned + verified, not convertible to TensorRT yet)

The official big model at the same pinned commit is
`big_driving_tinygrad.pkl` (764,648,487 bytes, SHA-256
`165e00a350b6361bf8fb06c296fb8e5f1f5b65464b48836bb88080f32d2b1ed0`).
It is a tinygrad TinyJit pickle built for chestnut (AMD), loaded upstream
with `DEV=USB+AMD:LLVM`. There is no official ONNX graph for Springbok, and
tinygrad has no ONNX exporter, so a JetLink TensorRT engine cannot be built
from this artifact. Registering it in the Jetson model picker would offer a
model that cannot run, so it is deliberately not registered.

CI job `springbok` downloads the pinned artifact plus both warp files,
verifies size and SHA-256 against
`rust/crates/jetlink/data/springbok_v1.json`, loads the captured graph with
the pinned tinygrad commit, and uploads `springbok-v1-verification` with the
program target devices. That keeps the blocker measured: when upstream
publishes an ONNX export, or a tinygrad CUDA runtime path for Jetson is
adopted, this spec is the input contract to convert from.

Not verified: Springbok inference on Jetson hardware, latency, and K9
steering feel. No comma device was touched for this work.
