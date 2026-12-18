"""Verify the pinned official Springbok artifact and inspect its tinygrad graph.

Springbok (openpilot 1.0 big model) ships only as a tinygrad TinyJit pickle,
not ONNX, so there is no TensorRT input to build for Jetson yet. This script
proves the artifact identity (size + SHA-256) and that the pinned tinygrad
version can load the captured graph, then reports the program targets so the
Jetson conversion blocker is measured instead of assumed.
"""
import hashlib
import json
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = json.loads((ROOT / "rust/crates/jetlink/data/springbok_v1.json").read_text())


def check_file(path, sha256, nbytes):
    data = Path(path)
    if data.stat().st_size != nbytes:
        raise ValueError(f"{path}: size {data.stat().st_size} != {nbytes}")
    digest = hashlib.sha256()
    with data.open("rb") as f:
        for chunk in iter(lambda: f.read(8 << 20), b""):
            digest.update(chunk)
    if digest.hexdigest() != sha256:
        raise ValueError(f"{path}: sha256 {digest.hexdigest()} != {sha256}")


def inspect_graph(path):
    from tinygrad import Context
    from examples.openpilot.helpers import load_pickle

    with Context(DEV="CPU:LLVM"):
        jit = load_pickle(str(path), out_of_band=True)
    if isinstance(jit, dict):
        print("bundle keys", list(jit))
        jit = jit["run"]
    captured = getattr(jit, "captured", None)
    report = {"jit_type": type(jit).__name__, "captured": captured is not None}
    if captured is not None:
        report["expected_names"] = list(getattr(captured, "expected_names", []) or [])
        linear = getattr(captured, "_linear", None)
        print("linear", linear.op, len(linear.src))
        print("calls", Counter(str(c.src[0].op) if c.src else str(c.op) for c in linear.src))
        print("ops", Counter(str(n.op) for n in linear.toposort()))
        targets = Counter()
        programs = 0
        seen = set()
        stack = [linear] if linear is not None else []
        while stack:
            node = stack.pop()
            if node is None or id(node) in seen:
                continue
            seen.add(id(node))
            arg = getattr(node, "arg", None)
            target = getattr(arg, "target", None)
            if target is not None:
                programs += 1
                targets[str(getattr(target, "device", target))] += 1
            stack.extend(getattr(node, "src", ()) or ())
        report["programs"] = programs
        report["program_targets"] = dict(targets)
    return report


def main():
    model, dest = Path(sys.argv[1]), Path(sys.argv[2])
    check_file(model, SPEC["sha256"], SPEC["nbytes"])
    for name, meta in SPEC["warp_files"].items():
        check_file(model.parent / name, meta["sha256"], meta["nbytes"])
    report = {
        "model": SPEC["model"],
        "source_commit": SPEC["source_commit"],
        "sha256": SPEC["sha256"],
        "nbytes": SPEC["nbytes"],
        "jetson_tensorrt_onnx": False,
        "blocker": SPEC["blocker"],
        "graph": inspect_graph(model),
    }
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "springbok-verification.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
