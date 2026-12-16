# K9 openpilot v1.0 models for Jetson

## Scarab (done)

`prepare_jetson.py` takes the pinned official `driving_supercombo.onnx`
(SHA-256 in `rust/crates/jetlink/data/scarab_v1.json`), patches it into a
JetLink TensorRT input, and compares 12 recurrent frames against the
original. CI job `models` uploads `scarab-v1-jetson-onnx`; job `rust` runs
the ARM64 JetLink tests against its outputs.

## Springbok (pinned + verified; Jetson path = tinygrad CUDA retarget, not TensorRT)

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

## Springbok Jetson conversion (retarget_springbok.py)

No ONNX graph exists, so TensorRT is out -- but the captured TinyJit keeps
every kernel's optimized AST (`Ops.PROGRAM` -> `Ops.SINK`), and tinygrad can
re-render that AST with the CUDA renderer for Orin (`sm_87`) via
`to_program(sink, CUDARenderer(...))`, producing CUDA C + PTX through NVRTC.
`retarget_springbok.py --cross-compile` does this for every kernel in CI
(x86 + libnvrtc, no GPU) and reports kernel count, strategy
(reuse-opts / deopt-noopt), WMMA kernel count, PTX bytes, and failures.
Running it without `--cross-compile` on the Jetson (DEV=CUDA) also moves all
extern buffers to CUDA and writes `springbok_jetson_cuda.pkl`, a captured jit
that runs on Orin through tinygrad's CUDA runtime instead of TensorRT.

Caveats: AMD vs CUDA tensor-core fragment layouts differ, so WMMA kernels
need on-device kernel validation before the model is trusted; Jetson latency
and K9 steering feel are not yet measured. The model is still not registered
in the Jetson picker until that validation passes.
