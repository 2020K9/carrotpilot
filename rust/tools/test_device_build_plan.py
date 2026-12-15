"""Offline planner and device shell tests. No device, network or Rust SDK needed."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
import device_build_plan as plan

SOURCE = TOOLS.parent.parent
CONFIG = json.loads((SOURCE / plan.CONFIG).read_text())


def metadata(root):
  # A shared library, a renamed dependency and an indirect dependent.
  owners = {}
  for stage in CONFIG["stages"]:
    packages = plan.values(stage["args"], "-p")
    for binary in plan.values(stage["args"], "--bin"):
      name = binary if binary in packages else packages[0]
      owners.setdefault(name, []).append(binary)
    for name in packages:
      owners.setdefault(name, [])
  owners["openpilot-common-test"] = []
  edges = {"openpilot-card": "common-test", "openpilot-carrot-server": "card"}
  packages = []
  for name, bins in owners.items():
    folder = root / "rust/crates" / name[len("openpilot-"):]
    deps = [] if name not in edges else [
      {"kind": None, "rename": "alias", "path": str(folder.parent / edges[name])}]
    packages.append({"name": name, "manifest_path": str(folder / "Cargo.toml"),
                     "dependencies": deps, "targets": [{"kind": ["bin"], "name": b} for b in bins]})
  return {"workspace_root": str(root / "rust"), "workspace_members": list(owners),
          "packages": packages}


class Planner(unittest.TestCase):
  def test_graph(self):
    nodes, _ = plan.select(["rust/crates/common-test/src/lib.rs"], metadata(Path("/repo")),
                           CONFIG["stages"])
    self.assertEqual(nodes, {"openpilot-common-test", "openpilot-card", "openpilot-carrot-server"})

  def test_unselected_package_can_share_binary_name(self):
    meta = metadata(Path("/repo"))
    meta["workspace_members"].append("other")
    meta["packages"].append({"name": "other", "manifest_path": "/repo/rust/crates/other/Cargo.toml",
                             "dependencies": [], "targets": [{"kind": ["bin"], "name": "openpilot-card"}]})
    _, owners = plan.select(["rust/crates/card/src/main.rs"], meta, CONFIG["stages"])
    self.assertEqual(owners["openpilot-card"], "openpilot-card")

  def test_unavailable_or_shared_inputs(self):
    with patch.object(plan, "ready", return_value=True), patch.object(plan, "metadata") as meta:
      meta.return_value = metadata(Path("/repo"))
      for paths in (None, ["rust/Cargo.lock"], ["rust/crates/card/Cargo.toml"],
                    ["rust/crates/removed/src/main.rs"], ["openpilot/cereal/log.capnp"]):
        self.assertEqual(plan.plan(CONFIG, paths, None, None)[0], "full")
      meta.side_effect = OSError("no metadata")
      self.assertEqual(plan.plan(CONFIG, ["rust/crates/card/src/lib.rs"], None, None)[0], "full")

  def test_inventory(self):
    mode, stages, bins = plan.plan(CONFIG, None, None, None)
    self.assertEqual((mode, len(bins), len(set(bins))), ("full", 88, 88))
    self.assertNotIn(plan.HELPER, bins)
    self.assertEqual([s[0] for s in stages], ["driving", "services"])
    for _, args, _ in stages:
      packages = plan.values(args, "-p")
      self.assertNotIn(plan.INSTALLER, packages)
      for group in plan.values(args, "--features"):
        self.assertTrue(all(f.split("/")[0] in packages for f in group.split(",")))


FAKE = r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
if "metadata" in args:
  print(Path("meta.json").read_text())
  sys.exit(0)
assert "--offline" in args and "--locked" in args and "--release" in args
bins = [args[i+1] for i,a in enumerate(args) if a=="--bin"]
assert "openpilot-runtime-install" not in bins
stage = "driving" if "openpilot-card" in bins else "services"
with open("calls", "a") as out:
  print(stage, args[args.index("-j")+1], len(bins), file=out)
if os.getenv("FAIL")==stage:
  sys.exit(1)
folder = Path(os.environ["CARGO_TARGET_DIR"]) / "aarch64-unknown-linux-gnu/release"
folder.mkdir(parents=True, exist_ok=True)
for name in bins:
  target = folder / name
  if os.getenv("OMIT") == name:
    target.unlink(missing_ok=True)
    continue
  target.write_text("#!/bin/sh\nexit 0\n")
  target.chmod(0o755)
if os.getenv("DROP") and len(bins)==1:
  (folder / "openpilot-manager").unlink(missing_ok=True)
print(json.dumps({"stage":stage}))
"""


@unittest.skipIf(Path("/AGNOS").exists(), "use an isolated host for shell tests")
class Device(unittest.TestCase):
  def setUp(self):
    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    self.root = Path(tmp.name)
    self.store = self.root / "store"
    self.stamp = self.root / "rust/.device-built"
    self.calls = self.root / "calls"
    for path in ["rust/tools", "rust/ci/runtime", "rust/bin/usbgpu-assets/models",
                 "device-inputs/usbgpu-models", "store/sdk/rust/bin", "mock"]:
      (self.root / path).mkdir(parents=True)
    for name in ["device_build.sh", "device_stage_update.sh", "device_build_plan.py"]:
      shutil.copy(TOOLS / name, self.root / "rust/tools")
    shutil.copy(SOURCE / plan.CONFIG, self.root / plan.CONFIG)
    (self.root / "rust/tools/device_cleanup.sh").write_text("exit 0\n")
    (self.root / "meta.json").write_text(json.dumps(metadata(self.root)))
    (self.root / "device-inputs/MANIFEST").write_text("")
    for path in ["store/sdk/.id", "rust/bin/.assets"]:
      (self.root / path).write_text(hashlib.sha256(b"").hexdigest())
    for name, body in [("cargo", FAKE), ("taskset", '#!/bin/sh\nshift 2\nexec "$@"\n')]:
      tool = self.root / "mock" / name
      tool.write_text(body)
      tool.chmod(0o755)
    self.git("init", "-q")
    self.commit("rust/crates/common-test/src/lib.rs")

  def git(self, *args):
    return subprocess.check_output(["git", "-c", "user.name=test", "-c",
                                    "user.email=test@example.invalid", *args],
                                   cwd=self.root, text=True).strip()

  def commit(self, path):
    f = self.root / path
    f.parent.mkdir(parents=True, exist_ok=True)
    with f.open("a") as out:
      out.write("change\n")
    self.git("add", path)
    self.git("commit", "-qm", "fixture")

  def build(self, success=True, **env):
    self.calls.write_text("")
    result = subprocess.run(["bash", "rust/tools/device_build.sh"], cwd=self.root,
                            env=dict(os.environ, OPENPILOT_BUILD_STORE=str(self.store),
                                     PATH=str(self.root / "mock") + ":" + os.environ["PATH"], **env),
                            capture_output=True, text=True, timeout=30)
    self.assertEqual(result.returncode == 0, success,
                     result.stderr + (self.store / "build.log").read_text())
    if success:
      self.assertEqual(self.stamp.read_text().strip(), self.git("rev-parse", "HEAD"))
    else:
      self.assertFalse(self.stamp.exists())
    return self.calls.read_text().splitlines()

  def test_cycle(self):
    self.assertEqual(self.build(), ["driving 6 48", "services 6 40"])
    self.assertEqual(len((self.store / "artifacts.jsonl").read_text().splitlines()), 2)
    self.assertEqual(self.build(), [])
    self.commit("docs/test.md")
    self.assertEqual(self.build(), [])
    self.commit("rust/crates/common-test/src/lib.rs")
    self.assertEqual(self.build(), ["driving 6 1", "services 6 1"])
    self.assertFalse((self.store / "artifacts.jsonl").exists())
    self.commit("rust/crates/carrot-server/src/lib.rs")
    self.assertEqual(self.build(DROP="1"), ["services 6 1", "driving 6 48", "services 6 40"])
    (self.root / "rust/bin/openpilot-manager").write_bytes(b"")
    self.assertEqual(self.build(), ["driving 6 48", "services 6 40"])

  def test_missing_cache_and_unknown_revision(self):
    both = ["driving 6 48", "services 6 40"]
    self.assertEqual(self.build(), both)
    (self.store / "target/aarch64-unknown-linux-gnu/release/openpilot-card").unlink()
    self.commit("rust/crates/carrot-server/src/lib.rs")
    self.assertEqual(self.build(), both)
    self.stamp.write_text("a" * 40)
    self.assertEqual(self.build(), both)

  def test_stop_and_retry(self):
    self.assertEqual(self.build(False, FAIL="driving"),
                     ["driving %s 48" % j for j in (6, 4, 3, 2)])
    self.assertFalse((self.root / "rust/bin/openpilot-card").exists())
    self.assertEqual(len(self.build(False, FAIL="services")), 5)
    self.assertFalse((self.root / "rust/bin/openpilot-card").exists())
    self.build(False, OMIT="openpilot-manager")
    self.assertFalse((self.root / "rust/bin/openpilot-card").exists())


if __name__ == "__main__":
  unittest.main()
