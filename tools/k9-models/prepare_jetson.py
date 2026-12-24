"""Build a JetLink TensorRT input and compare recurrent outputs to the pinned original."""
import base64
import hashlib
import io
import json
import pickle
import sys
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "third_party/jetlink/jetlink"))
from onnx_patch import patch_file


class Slices(pickle.Unpickler):
    def find_class(self, module, name):
        if (module, name) == ("builtins", "slice"):
            return slice
        raise ValueError("unexpected metadata type")


def session(path, spec):
    onnx.checker.check_model(str(path), full_check=True)
    engine = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
    for fields, key in [(engine.get_inputs(), "input_shapes"), (engine.get_outputs(), "output_shapes")]:
        if {x.name: x.shape for x in fields} != spec[key]:
            raise ValueError(key)
    return engine


def build(src, dest, model="scarab"):
    name = {"scarab": "scarab_v1.json", "springbok": "springbok_onnx_v1.json",
            "impala": "impala_onnx_v1.json"}[model]
    spec = json.loads((ROOT / "rust/crates/jetlink/data" / name).read_text())
    if src.stat().st_size != spec["nbytes"] or hashlib.sha256(src.read_bytes()).hexdigest() != spec["sha256"]:
        raise ValueError(f"expected pinned {model} ONNX")
    ref = session(src, spec)
    meta = ref.get_modelmeta().custom_metadata_map
    slices = Slices(io.BytesIO(base64.b64decode(meta["output_slices"]))).load()
    if meta["model_checkpoint"] != spec["checkpoint"] or {
        k: [v.start, v.stop] for k, v in slices.items() if v.step in (None, 1)
    } != spec["output_slices"]:
        raise ValueError("checkpoint or output layout mismatch")
    dest.mkdir(exist_ok=True, parents=True)
    out = dest / f"{model}-v1-jetson.onnx"
    if out.resolve() == src.resolve():
        raise ValueError("keep original intact")
    patch_file(str(src), str(out))
    trt_input = session(out, spec)
    rng = np.random.default_rng(42)
    feeds = []
    for engine in (ref, trt_input):
        feeds.append({x.name: np.zeros(x.shape, dtype={"tensor(uint8)": np.uint8,
                      "tensor(float16)": np.float16, "tensor(float)": np.float32}[x.type])
                      for x in engine.get_inputs()})
    for key in ("new_img", "state_img_q"):
        if feeds[1][key].dtype != np.float16:
            raise ValueError(key)
    worst = 0.
    for frame in range(12):
        img = rng.integers(256, size=spec["input_shapes"]["new_img"], dtype=np.uint8)
        results = []
        for engine, feed in zip((ref, trt_input), feeds):
            feed["new_img"][:] = img
            feed["traffic_convention"][:] = [1, 0]
            feed["action_t"][:] = [0.2, 0.3]
            feed["desire"][3] = int(frame == 4)
            result = dict(zip([o.name for o in engine.get_outputs()], engine.run(None, feed)))
            for key, value in result.items():
                if not np.isfinite(value).all():
                    raise ValueError((frame, key))
                if key.startswith("next_"):
                    feed[key[5:]][:] = value
            results.append(result)
        for k, a in results[0].items():
            b = results[1][k]
            np.testing.assert_allclose(a, b, atol=1e-5, rtol=1e-5, err_msg=k)
            worst = max(worst, float(np.max(np.abs(a.astype(float) - b))))
    results[1]["outputs"].astype("<f4").tofile(dest / "outputs.f32")
    report = dict(source=spec["sha256"], patched=hashlib.sha256(out.read_bytes()).hexdigest(),
                  frames=12, max_abs_error=worst, runtime="ONNX Runtime CPU")
    print(report)
    (dest / "verification.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    build(Path(sys.argv[1]), Path(sys.argv[2]), *sys.argv[3:])
