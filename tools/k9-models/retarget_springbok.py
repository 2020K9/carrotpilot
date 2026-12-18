"""Diagnostic for the original AMD capture. For Orin use prepare_jetson.py with Springbok ONNX."""
import argparse
import hashlib
import json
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("dest")
    ap.add_argument("--cross-compile", action="store_true", required=True,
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


if __name__ == "__main__":
    sys.exit(main())
