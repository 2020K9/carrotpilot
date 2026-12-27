"""Offline planner and device shell tests. No device, network or Rust SDK needed."""
import copy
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

EXPECTED = [
  ("driving", 17, 23), ("pose", 3, 3), ("estimators", 3, 3),
  ("guidance", 5, 6), ("support", 13, 15), ("radar", 2, 2),
  ("xiaoge", 1, 2), ("recording", 4, 4), ("offline", 5, 9),
  ("connectivity", 5, 7), ("services", 8, 14),
]
FULL = [f"{name} 6 {count}" for name, _, count in EXPECTED]
CORE = set(("manager process-supervision runtime-launcher startup-ui ui-application carrot-man "
            "carrot-recovery pandad card controlsd plannerd selfdrived jetlink model-runtime "
            "driving-modeld dmonitoringd dmonitoringmodeld").split())


def metadata(root):
  # A shared library, a renamed dependency and an indirect dependent.
  owners = {}
  for stage in CONFIG["stages"]:
    packages = plan.values(stage["args"], "-p")
    for binary in plan.values(stage["args"], "--bin"):
      name = binary if binary in packages else packages[0]
      if binary == plan.HELPER:
        name = plan.INSTALLER
      elif name == "openpilot-carrot-server" and binary not in {
        "openpilot-carrot-server", "openpilot-carrot-command", "openpilot-vision-test"
      }:
        name = "openpilot-control-tools"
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
    self.assertEqual([(name, len(plan.values(args, "-p")), len(targets))
                      for name, args, targets in stages], EXPECTED)
    self.assertEqual(set(plan.values(stages[0][1], "-p")), {"openpilot-" + n for n in CORE})
    packages = [p for _, args, _ in stages for p in plan.values(args, "-p")]
    self.assertEqual((len(packages), len(set(packages))), (66, 66))
    self.assertEqual([b for _, _, targets in stages for b in targets], bins)
    for _, args, _ in stages:
      packages = plan.values(args, "-p")
      self.assertNotIn(plan.INSTALLER, packages)
      for group in plan.values(args, "--features"):
        self.assertTrue(all(f.split("/")[0] in packages for f in group.split(",")))


  def test_invalid_configs(self):
    def reject(data):
      with patch.object(plan, "CONFIG") as file:
        file.read_text.return_value = json.dumps(data)
        with self.assertRaises(ValueError):
          plan.config()

    for bad in ["", "../x", "a.b", "A", "a" * 17, "driving", "all", "count", "stages"]:
      data = copy.deepcopy(CONFIG)
      data["stages"][1]["name"] = bad
      reject(data)
    reject({"stages": CONFIG["stages"][:1]})
    for key in ("-p", "--bin"):
      data = copy.deepcopy(CONFIG)
      args = data["stages"][1]["args"]
      args[args.index(key) + 1] = plan.values(data["stages"][0]["args"], key)[0]
      reject(data)
    for item in (plan.HELPER, plan.INSTALLER):
      data = copy.deepcopy(CONFIG)
      args = data["stages"][-1]["args"]
      args[args.index(item)] = "unexpected"
      reject(data)

  def test_selected_commands(self):
    with patch.object(plan, "metadata", return_value=metadata(Path("/repo"))), \
         patch.object(plan, "ready", return_value=True):
      mode, stages, all_bins = plan.plan(CONFIG, ["rust/crates/card/src/main.rs"], None, None)
    self.assertEqual((mode, len(all_bins)), ("partial", 88))
    self.assertEqual([(name, plan.values(args, "-p")) for name, args, _ in stages],
                     [("driving", ["openpilot-card"]), ("services", ["openpilot-carrot-server"])])
    self.assertEqual(plan.values(stages[0][1], "--features"), ["openpilot-card/native"])
    self.assertEqual(plan.values(stages[1][1], "--features"), [])
    self.assertEqual(set(stages[1][2]), {"openpilot-carrot-server", "openpilot-carrot-command",
                                        "openpilot-vision-test"})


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
config = json.loads(Path("rust/ci/runtime/build-args.json").read_text())
packages = [args[i+1] for i,a in enumerate(args) if a=="-p"]
stage, = [s["name"] for s in config["stages"] if bins and packages and
          set(bins + packages).issubset(s["args"])]
assert "openpilot-runtime-installer" not in packages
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
  if name == "jetlinkd-rs":
    with target.open("ab") as out:
      for pin in sorted(Path("rust/crates/jetlink/data").glob("*.json")):
        out.write(pin.read_bytes())
  target.chmod(0o755)
if os.getenv("DROP") and packages == ["openpilot-carrot-server"]:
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
    for name in ["device_build.sh", "device_stage_update.sh", "device_build_plan.py",
                 "device_toolchain.sh", "device_cxx.sh"]:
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
    for name in ("host_release", "springbok_host_release", "noo-release"):
      self.commit(f"rust/crates/jetlink/data/{name}.json")
      (self.root / f"rust/crates/jetlink/data/{name}.json").write_text(name + "\n")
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
    if "CHOICE_ANSWERS" not in env:
      self.install_chooser()
      answers = self.root / "default_answers"
      answers.write_text("local\n")
      env.update(CHOICE_LOG=str(self.root / "default_log"), CHOICE_ANSWERS=str(answers))
    # The host running the tests may or may not have gcc; pin the compiler
    # detection so both device cases are deterministic.
    env.setdefault("CARROT_DEVICE_BUILD_CAN_COMPILE", "1")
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
    self.assertEqual(self.build(), FULL)
    messages = (self.store / "artifacts.jsonl").read_text().splitlines()
    self.assertEqual([json.loads(line)["stage"] for line in messages], [n for n, _, _ in EXPECTED])
    log = (self.store / "build.log").read_text()
    for i, (name, _, _) in enumerate(EXPECTED, 1):
      self.assertIn(f"[{i}/{len(EXPECTED)}] {name} complete", log)
    self.assertEqual(self.build(), [])
    self.commit("docs/test.md")
    self.assertEqual(self.build(), [])
    self.commit("rust/crates/common-test/src/lib.rs")
    self.assertEqual(self.build(), ["driving 6 1", "services 6 3"])
    self.assertFalse((self.store / "artifacts.jsonl").exists())
    self.commit("rust/crates/carrot-server/src/lib.rs")
    self.assertEqual(self.build(DROP="1"), ["services 6 3"] + FULL)
    (self.root / "rust/bin/openpilot-manager").write_bytes(b"")
    self.assertEqual(self.build(), FULL)

  def test_missing_cache_and_unknown_revision(self):
    self.assertEqual(self.build(), FULL)
    (self.store / "target/aarch64-unknown-linux-gnu/release/openpilot-card").unlink()
    self.commit("rust/crates/carrot-server/src/lib.rs")
    self.assertEqual(self.build(), FULL)
    self.stamp.write_text("a" * 40)
    self.assertEqual(self.build(), FULL)

  def test_stop_and_retry(self):
    self.assertEqual(self.build(False, FAIL="driving"),
                     ["driving %s 23" % j for j in (6, 4, 3, 2)])
    self.assertFalse((self.root / "rust/bin/openpilot-card").exists())
    self.assertEqual(self.build(False, FAIL="radar"),
                     FULL[:5] + ["radar %s 2" % j for j in (6, 4, 3, 2)])
    self.assertEqual(self.build(False, FAIL="services"),
                     FULL[:-1] + ["services %s 14" % j for j in (6, 4, 3, 2)])
    self.assertFalse((self.root / "rust/bin/openpilot-card").exists())
    self.build(False, OMIT="openpilot-manager")
    self.assertFalse((self.root / "rust/bin/openpilot-card").exists())

  def install_chooser(self):
    # A chooser that takes the next key from the answers file, like a tap.
    # "!timeout" answers like the 60 s timeout (key null, timeout true).
    path = self.root / "rust/bin/openpilot-text-window"
    path.write_text(
      "#!/bin/sh\n"
      "spec= answer=\n"
      "while [ $# -gt 0 ]; do case $1 in --choice) spec=$2; shift 2;; --answer) answer=$2; shift 2;; *) shift;; esac; done\n"
      "python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d[\"title\"]+\"|\"+\",\".join(o[\"key\"] for o in d[\"options\"]))' \"$spec\" >> \"$CHOICE_LOG\"\n"
      "key=$(head -n 1 \"$CHOICE_ANSWERS\")\n"
      "tail -n +2 \"$CHOICE_ANSWERS\" > \"$CHOICE_ANSWERS.tmp\" && mv \"$CHOICE_ANSWERS.tmp\" \"$CHOICE_ANSWERS\"\n"
      "timeout=false\n"
      "[ \"$key\" = \"!timeout\" ] && timeout=true\n"
      "printf '{\"key\":\"%s\",\"timeout\":%s}\\n' \"$key\" \"$timeout\" > \"$answer\"\n")
    path.chmod(0o755)

  def test_stamp_cannot_hide_stale_pins(self):
    self.assertEqual(self.build(), FULL)
    (self.root / "rust/bin/jetlinkd-rs").write_text("stale")
    self.assertEqual(self.build(), FULL)
    self.commit("rust/crates/jetlink/data/host_release.json")
    self.assertEqual(self.build(), FULL)

  def test_pin_commit_skip_accepts_parent_pin_set(self):
    # A [skip ci] pin commit has no set of its own; after the device installs
    # the parent's set, the next boot must skip the build instead of offering
    # the install screen again.
    self.git("add", "rust/crates/jetlink/data")
    self.git("commit", "-qm", "pins")
    self.assertEqual(self.build(), FULL)
    parent_jetlinkd = (self.root / "rust/bin/jetlinkd-rs").read_bytes()
    for name in ("host_release", "springbok_host_release", "noo-release"):
      with (self.root / f"rust/crates/jetlink/data/{name}.json").open("a") as out:
        out.write("new pin\n")
    self.git("add", "rust/crates/jetlink/data")
    self.git("commit", "-qm", "auto-pin jetson host [skip ci]")
    # The prebuild install of the parent set recorded the pin commit as built.
    self.stamp.write_text(self.git("rev-parse", "HEAD") + "\n")
    self.assertEqual(self.build(), [])
    self.assertEqual((self.root / "rust/bin/jetlinkd-rs").read_bytes(), parent_jetlinkd)

  def test_noo_release_pin_commit_skip_accepts_parent_pin_set(self):
    # The S2b manifest (noo-release.json) is embedded in jetlinkd-rs like the
    # two host pins, so a commit that changes only it reuses the parent's set.
    self.git("add", "rust/crates/jetlink/data")
    self.git("commit", "-qm", "pins")
    self.assertEqual(self.build(), FULL)
    parent_jetlinkd = (self.root / "rust/bin/jetlinkd-rs").read_bytes()
    with (self.root / "rust/crates/jetlink/data/noo-release.json").open("a") as out:
      out.write("new noo pin\n")
    self.git("add", "rust/crates/jetlink/data")
    self.git("commit", "-qm", "sync noo-release pin [skip ci]")
    self.stamp.write_text(self.git("rev-parse", "HEAD") + "\n")
    self.assertEqual(self.build(), [])
    self.assertEqual((self.root / "rust/bin/jetlinkd-rs").read_bytes(), parent_jetlinkd)

  def test_no_consent(self):
    self.install_chooser()
    answers = self.root / "answers"
    answers.write_text("prebuild\nlocal\n")
    chooser = self.root / "rust/bin/openpilot-text-window"
    chooser.write_text(chooser.read_text().replace("false", "true"))
    self.assertEqual(self.build(False, CHOICE_LOG=str(self.root / "log"), CHOICE_ANSWERS=str(answers)), [])

  def test_choice_window_flow(self):

    self.assertEqual(self.build(), FULL)
    log = self.root / "choice.log"
    answers = self.root / "answers"
    self.commit("rust/crates/common-test/src/lib.rs")
    self.install_chooser()
    answers.write_text("local\n")
    self.assertEqual(self.build(CHOICE_LOG=str(log), CHOICE_ANSWERS=str(answers)),
                     ["driving 6 1", "services 6 3"])
    spec = json.loads((self.store / "choice.json").read_text())
    self.assertEqual([option["key"] for option in spec["options"]], ["prebuild", "local"])
    self.assertEqual(spec["default"], "auto")
    self.assertEqual(len(log.read_text().splitlines()), 1)
    # Choosing the prebuild fails (no publisher in this fixture), the failure
    # screen leads to the previous list (empty here), then the local build.
    self.commit("rust/crates/common-test/src/lib.rs")
    self.install_chooser()
    answers.write_text("prebuild\nprevious\nlocal\n")
    self.assertEqual(self.build(CHOICE_LOG=str(log), CHOICE_ANSWERS=str(answers)),
                     ["driving 6 1", "services 6 3"])
    self.assertEqual(len(log.read_text().splitlines()), 4)

  def test_no_compiler_retry_stays_on_choice_screens(self):
    # AGNOS 20.8 has no compiler. A failed prebuild, Retry failing again, a
    # failed previous list and a 60 s timeout must return to the choice screens
    # instead of exiting (which reboots the comma into the same failure).
    self.install_chooser()
    prebuild = self.root / "rust/tools/device_prebuild.sh"
    counter = self.root / "prebuild_calls"
    prebuild.write_text(
      "#!/bin/sh\n"
      "case \"$*\" in *--list*) exit 5 ;; esac\n"
      f"n=0; [ -f {counter} ] && n=$(cat {counter})\n"
      "n=$((n + 1)); echo $n > " + str(counter) + "\n"
      "if [ $n -le 4 ]; then exit 6; fi\n"
      "exit 0\n")
    prebuild.chmod(0o755)
    log = self.root / "choice.log"
    answers = self.root / "answers"
    answers.write_text("prebuild\nretry\nlocal\nprevious\n!timeout\nprebuild\nretry\nretry\n")
    self.assertEqual(self.build(CHOICE_LOG=str(log), CHOICE_ANSWERS=str(answers),
                               CARROT_DEVICE_BUILD_CAN_COMPILE="0"), [])
    lines = log.read_text().splitlines()
    main = "Update install method|prebuild,previous"
    failed = "Prebuild install failed|retry,previous,reselect,local"
    self.assertEqual(lines, [main, failed, failed, failed, failed, main, failed, failed])
    self.assertEqual(counter.read_text().strip(), "5")
    self.assertFalse(self.calls.exists() and self.calls.read_text())

  def test_no_compiler_main_previous_opens_list(self):
    # The previous-prebuild button on the first screen opens the previous list
    # directly on an OS without a compiler.
    self.install_chooser()
    prebuild = self.root / "rust/tools/device_prebuild.sh"
    prebuild.write_text(
      "#!/bin/sh\n"
      "case \"$*\" in\n"
      "  *--list*) printf 'aaaaaaaaaaaa\\t2026-12-26\\tRust prebuilt aaaaaaaaaaaa (20.8-carrot-k9)\\n'; exit 0 ;;\n"
      "  *--from*) exit 0 ;;\n"
      "  *) exit 5 ;;\n"
      "esac\n")
    prebuild.chmod(0o755)
    log = self.root / "choice.log"
    answers = self.root / "answers"
    answers.write_text("previous\nfrom:aaaaaaaaaaaa\n")
    self.assertEqual(self.build(CHOICE_LOG=str(log), CHOICE_ANSWERS=str(answers),
                               CARROT_DEVICE_BUILD_CAN_COMPILE="0"), [])
    self.assertEqual(log.read_text().splitlines(), [
      "Update install method|prebuild,previous",
      "Select previous prebuild|from:aaaaaaaaaaaa",
    ])

  def test_choice_ui_text_is_ascii(self):
    # The choice window loads Pretendard without the Korean display font, so
    # Korean text in the device build/choice window renders as ????.
    for rel in ("rust/tools/device_build.sh",
                "rust/crates/startup-ui/src/choice.rs",
                "rust/crates/startup-ui/src/renderer.rs"):
      text = (SOURCE / rel).read_text(encoding="utf-8")
      self.assertEqual(sorted({c for c in text if ord(c) > 127}), [], rel)

  def test_visionipc_ion_required_in_build_args(self):
    import re
    repo_root = Path(__file__).resolve().parents[2]
    build_args = json.loads((repo_root / "rust/ci/runtime/build-args.json").read_text())
    built_pkgs = set()
    enabled_ion = set()
    for stage in build_args["stages"]:
      args = stage["args"]
      for i in range(0, len(args), 2):
        if args[i] == "-p":
          built_pkgs.add(args[i + 1])
        elif args[i] == "--features":
          for f in args[i + 1].split(","):
            if f.endswith("/visionipc-ion"):
              enabled_ion.add(f.split("/", 1)[0])

    missing = []
    for cargo_toml in sorted((repo_root / "rust/crates").glob("*/Cargo.toml")):
      text = cargo_toml.read_text()
      if "visionipc-ion =" not in text:
        continue
      m = re.search(r'^name\s*=\s*"([^"]+)"', text, re.M)
      if not m:
        continue
      pkg = m.group(1)
      if pkg in built_pkgs and pkg not in enabled_ion:
        missing.append(pkg)
    self.assertEqual(missing, [], f"visionipc-ion feature missing in build-args.json: {missing}")


if __name__ == "__main__":
  unittest.main()
