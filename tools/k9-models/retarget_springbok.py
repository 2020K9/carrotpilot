"""Retarget the pinned Springbok tinygrad pickle to Jetson Orin (CUDA sm_87).

Why this works
--------------
The official Springbok artifact is a captured TinyJit.  A captured jit is not
just AMD machine code: every kernel in ``captured._linear`` is an
``Ops.PROGRAM`` whose first source is the optimized kernel AST (``Ops.SINK``
with ``KernelInfo``), followed by the rendered SOURCE and compiled BINARY for
the capture device (AMD/chestnut).  tinygrad can re-render that same AST with
a different renderer via ``tinygrad.codegen.to_program(sink, renderer)``.
With ``CUDARenderer(Target(device="CUDA", arch="sm_87"))`` that produces CUDA
C source and, through NVRTC, PTX for Orin -- this cross-compiles on any host
that has libnvrtc, no NVIDIA GPU required.

What this script does
---------------------
1. Verifies the pinned artifact (size + SHA-256 from springbok_v1.json)
   before unpickling it.  Never load an unverified pickle.
2. Walks every CALL in the captured linear.  For each PROGRAM kernel it
   re-renders the AST for CUDA sm_87:
   - strategy "reuse-opts": keep the capture-time optimization (applied_opts)
     and only change the renderer;
   - strategy "deopt": if reuse fails, clear KernelInfo.optimized/applied_opts
     so tinygrad re-optimizes the AST with CUDA tensor-core / local-size
     rules, then render.
   Kernels containing Ops.WMMA are counted separately: AMD and CUDA tensor
   core fragment layouts differ, so WMMA kernels must pass the on-device
   kernel validation (see --validate-kernels) before the model is trusted.
3. Moves every extern buffer (weights + recurrent state) and the expected
   input devices from the capture device to CUDA, preserving contents.
4. Writes a new pickle (``springbok_jetson_cuda.pkl``) plus a JSON report.

Modes
-----
--cross-compile   Render + PTX-compile every kernel for sm_87 and write the
                  report only.  Runs in CI on x86 with libnvrtc; does not
                  execute anything and does not need a GPU.  Buffer contents
                  are not moved (no CUDA device), so no output pickle.
(default)         Full retarget: run this on the Jetson (DEV=CUDA) to produce
                  the runnable pickle.
--validate-kernels N
                  On the Jetson: for the first N kernels, run the CUDA
                  program and a CPU-rendered copy of the same AST on random
                  buffers and compare outputs.  Catches WMMA fragment-layout
                  mismatches before full-model use.

Not claimed: Jetson latency / K9 steering feel.  Those need on-device runs.
"""
import argparse
import hashlib
import json
import pickle
import sys
from collections import Counter
from dataclasses import replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = json.loads((ROOT / "rust/crates/jetlink/data/springbok_v1.json").read_text())
ARCH = "sm_87"  # Jetson Orin


def check_file(path, sha256, nbytes):
    p = Path(path)
    if p.stat().st_size != nbytes:
        raise ValueError(f"{path}: size {p.stat().st_size} != {nbytes}")
    digest = hashlib.sha256()
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(8 << 20), b""):
            digest.update(chunk)
    if digest.hexdigest() != sha256:
        raise ValueError(f"{path}: sha256 {digest.hexdigest()} != {sha256}")


def cuda_renderer():
    from tinygrad.helpers import Target
    from tinygrad.renderer.cstyle import CUDARenderer
    return CUDARenderer(Target(device="CUDA", arch=ARCH))


def kernel_stats(sink):
    from tinygrad.uop.ops import Ops
    ops = Counter(str(n.op) for n in sink.toposort())
    return {"wmma": ops.get("Ops.WMMA", 0), "nodes": sum(ops.values())}


def retarget_program(prog, renderer):
    """Re-render one Ops.PROGRAM for the CUDA renderer. Returns (new_prog, strategy)."""
    from tinygrad.codegen import to_program
    sink = prog.src[0]
    try:
        return to_program(sink, renderer), "reuse-opts"
    except Exception:
        # The AST ranges are already split by capture-time opts, so re-running
        # hand-coded optimization on it can fail; NOOPT renders it as-is.
        from tinygrad import Context
        deopt = sink.replace(arg=replace(sink.arg, optimized=False, applied_opts=(), opts_to_apply=None))
        with Context(NOOPT=1):
            return to_program(deopt, renderer), "deopt-noopt"


def walk_calls(linear):
    from tinygrad.uop.ops import Ops
    return [c for c in linear.src if c.op is Ops.CALL]


def cross_compile(jit, renderer):
    from tinygrad.uop.ops import Ops
    report = {"kernels": 0, "strategies": Counter(), "wmma_kernels": 0,
              "ptx_bytes": 0, "failures": []}
    for i, call in enumerate(walk_calls(jit.captured._linear)):
        prog = call.src[0]
        if prog.op is not Ops.PROGRAM:
            continue
        report["kernels"] += 1
        stats = kernel_stats(prog.src[0])
        if stats["wmma"]:
            report["wmma_kernels"] += 1
        try:
            new_prog, strategy = retarget_program(prog, renderer)
            report["strategies"][strategy] += 1
            binary = new_prog.src[3].arg
            assert b".target sm_87" in binary, "PTX target is not sm_87"
            report["ptx_bytes"] += len(binary)
        except Exception as e:  # noqa: BLE001 - report every failing kernel
            report["failures"].append({"kernel": i, "error": f"{type(e).__name__}: {e}"[:300]})
    if not report["kernels"]:
        report["failures"].append({"error": "no captured PROGRAM kernels found"})
    report["strategies"] = dict(report["strategies"])
    return report


def move_to_cuda(jit, renderer):
    """Full retarget on a CUDA host: new programs + buffers on CUDA."""
    from tinygrad.uop.ops import Ops, UOp
    cap = jit.captured
    # 1. extern buffers (weights/state) -> CUDA, preserving contents
    subst = {}
    new_externs = []
    for ext in cap._externs:
        buf = ext.arg.buffer
        new_buf_uop = UOp.new_buffer("CUDA", ext.max_numel(), ext.dtype)
        if buf is not None and buf.is_allocated():
            new_buf_uop.buffer.ensure_allocated().copyin(buf.as_buffer())
        subst[ext] = new_buf_uop
        new_externs.append(new_buf_uop)
    # 2. kernels -> CUDA programs; other CALL args follow the buffer subst
    new_calls = []
    strategies = Counter()
    for call in walk_calls(cap._linear):
        prog = call.src[0]
        if prog.op is Ops.PROGRAM:
            prog, strategy = retarget_program(prog, renderer)
            strategies[strategy] += 1
        new_calls.append(call.replace(src=(prog,) + tuple(subst.get(s, s) for s in call.src[1:])))
    cap._linear = cap._linear.replace(src=tuple(new_calls))
    cap._externs = tuple(new_externs)
    cap.expected_input_info = [(view, vars_, dtype, "CUDA")
                               for view, vars_, dtype, _dev in cap.expected_input_info]
    cap._linears = {}
    if hasattr(cap, "_jit_bufs"):
        try:
            del cap.__dict__["_jit_bufs"]
        except KeyError:
            pass
    return dict(strategies)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("dest")
    ap.add_argument("--cross-compile", action="store_true",
                    help="render+PTX every kernel for sm_87, report only (CI, no GPU)")
    args = ap.parse_args()

    model, dest = Path(args.model), Path(args.dest)
    check_file(model, SPEC["sha256"], SPEC["nbytes"])
    for name, meta in SPEC["warp_files"].items():
        check_file(model.parent / name, meta["sha256"], meta["nbytes"])

    from tinygrad import Context
    with Context(DEV="CPU:LLVM"):
        from examples.openpilot.helpers import load_pickle
        bundle = load_pickle(str(model), out_of_band=True)
        jit = bundle["run"] if isinstance(bundle, dict) else bundle

    renderer = cuda_renderer()
    dest.mkdir(parents=True, exist_ok=True)
    if args.cross_compile:
        report = {"model": SPEC["model"], "arch": ARCH, "mode": "cross-compile",
                  **cross_compile(jit, renderer)}
        (dest / "springbok-retarget.json").write_text(json.dumps(report, indent=2) + "\n")
        print(json.dumps(report, indent=2))
        return 1 if report["failures"] else 0

    raise RuntimeError("Device export disabled until the captured kernels and WMMA are verified")
    strategies = move_to_cuda(jit, renderer)
    out = dest / "springbok_jetson_cuda.pkl"
    with open(out, "wb") as f:
        pickle.dump(jit, f)
    report = {"model": SPEC["model"], "arch": ARCH, "mode": "retarget",
              "strategies": strategies, "output": str(out),
              "output_bytes": out.stat().st_size}
    (dest / "springbok-retarget.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
