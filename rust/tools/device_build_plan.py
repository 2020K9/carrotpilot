"""Plan offline builds. Run from the checkout root with the device Python."""
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

CONFIG = Path("rust/ci/runtime/build-args.json")
HELPER = "openpilot-runtime-install"
INSTALLER = "openpilot-runtime-installer"
BIN = Path("rust/bin")


def values(args, key):
  return [args[i + 1] for i in range(0, len(args), 2) if args[i] == key]


def config():
  data = json.loads(CONFIG.read_text())
  stages = data["stages"]
  if not isinstance(stages, list) or len(stages) < 2:
    raise ValueError("expected at least two device stages")
  # Stage arguments share a directory with these plan files.
  names = {"common", "all", "install", "stages", "count"}
  seen = set()
  for stage in stages:
    name = stage["name"]
    if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9_-]{1,16}", name) or name in names:
      raise ValueError("invalid or duplicate stage name")
    names.add(name)
    args = stage["args"]
    if len(args) % 2 or not {"-p", "--bin"} <= set(args[::2]) <= {"-p", "--bin", "--features"}:
      raise ValueError("invalid build options")
    packages = set(values(args, "-p"))
    binaries = set(values(args, "--bin"))
    if not packages - {INSTALLER} or not binaries - {HELPER}:
      raise ValueError("stage has no device targets")
    if (INSTALLER in packages) != (HELPER in binaries):
      raise ValueError("installer and helper must share a stage")
    for group in values(args, "--features"):
      for feature in group.split(","):
        owner, _, flag = feature.partition("/")
        if owner not in packages or not flag:
          raise ValueError("feature outside its stage: " + feature)
    for key in ("-p", "--bin"):
      for name in values(args, key):
        if not re.fullmatch(r"[A-Za-z0-9_-]+", name) or (key, name) in seen:
          raise ValueError("invalid or duplicate target: " + name)
        seen.add((key, name))
  if ("--bin", HELPER) not in seen or ("-p", INSTALLER) not in seen:
    raise ValueError("missing installer entry")
  if sum(key == "-p" for key, _ in seen) != 67 or sum(key == "--bin" for key, _ in seen) != 89:
    raise ValueError("expected 66 packages and 88 binaries plus the installer pair")
  return data


def ready(folder, names):
  for name in names:
    path = folder / name
    try:
      if not path.is_file() or not os.access(path, os.X_OK) or not path.stat().st_size:
        return False
    except OSError:
      return False
  return True


def changed(old, head):
  if not re.fullmatch("[0-9a-f]{40}", old):
    return None
  if old == head:
    return []
  try:
    raw = subprocess.check_output(["git", "diff", "--name-only", "--no-renames", "-z",
                                   old, head, "--"])
  except (OSError, subprocess.CalledProcessError):
    return None
  # Include deletions and both ends of moves. Unknown inputs (schemas, SDK,
  # workspace config, assets, DBCs, etc.) must go through the full path.
  return [os.fsdecode(p) for p in raw.split(b"\0") if p and not p.startswith(b"docs/")]


def metadata():
  return json.loads(subprocess.check_output([
    "cargo", "metadata", "--format-version", "1", "--no-deps", "--offline",
    "--locked", "--manifest-path", "rust/Cargo.toml"]))


def select(paths, meta, stages):
  root = Path(meta["workspace_root"]).parent
  members = {Path(p["manifest_path"]).parent: p for p in meta["packages"]}
  if not members or len(members) != len(meta["workspace_members"]):
    raise ValueError("incomplete workspace")
  reverse = defaultdict(set)
  owners = {}
  # Only -p roots can own a requested --bin. Other members may share the name.
  roots = {n for stage in stages for n in values(stage["args"], "-p")}
  for folder, pkg in members.items():
    for dep in pkg["dependencies"]:
      if dep["kind"] == "dev":
        continue
      if dep.get("path"):
        source = Path(dep["path"])
        if source in members:
          reverse[members[source]["name"]].add(pkg["name"])
        elif (root / "rust/crates") in source.parents:
          raise ValueError("unknown local dependency")
    for target in pkg["targets"]:
      if pkg["name"] in roots and "bin" in target["kind"]:
        name = target["name"]
        if name in owners:
          raise ValueError("ambiguous binary " + name)
        owners[name] = pkg["name"]
  for stage in stages:
    packages = set(values(stage["args"], "-p"))
    for name in values(stage["args"], "--bin"):
      if owners.get(name) not in packages:
        raise ValueError("unknown binary " + name)
  pending = []
  for path in paths:
    parts = Path(path).parts
    if len(parts) < 4 or parts[:2] != ("rust", "crates") or parts[-1] == "Cargo.toml":
      raise ValueError("shared input or changed manifest")
    folder = root.joinpath(*parts[:3])
    pending.append(members[folder]["name"])
  affected = set()
  while pending:
    name = pending.pop()
    if name not in affected:
      affected.add(name)
      pending.extend(reverse[name])
  return affected, owners


def plan(data, paths, output, installed):
  stages = data["stages"]
  bins = [b for s in stages for b in values(s["args"], "--bin") if b != HELPER]
  selected = None
  owners = {}
  if paths is not None and ready(installed, bins + [HELPER]) and ready(output, bins):
    try:
      selected, owners = select(paths, metadata(), stages) if paths else (set(), {})
    except (OSError, subprocess.CalledProcessError, KeyError, TypeError, ValueError) as exc:
      print("Full build:", exc, file=sys.stderr)
  result = []
  for stage in stages:
    args = stage["args"]
    packages = [n for n in values(args, "-p") if n != INSTALLER
                and (selected is None or n in selected)]
    if not packages:
      continue
    targets = [b for b in values(args, "--bin") if b != HELPER
               and (selected is None or owners[b] in packages)]
    if not targets:
      raise ValueError("empty target set")
    features = [f for group in values(args, "--features") for f in group.split(",")
                if f.partition("/")[0] in packages]
    command = [v for n in packages for v in ("-p", n)]
    command += [v for n in targets for v in ("--bin", n)]
    if features:
      command += ["--features", ",".join(features)]
    result.append((stage["name"], command, targets))
  return "full" if selected is None else "partial", result, bins


def lines(path, items):
  path.write_text("".join(item + "\n" for item in items))


PIN_FILES = ("host_release.json", "springbok_host_release.json", "noo-release.json")


def pins_match(folder, commit=None):
  # jetlinkd embeds the three signed manifests (host_release.json for the
  # default path, springbok_host_release.json for springbok-v1 and
  # noo-release.json for springbock-noo-v8) with include_bytes!. A set taken
  # from an ancestor commit (a [skip ci] pin commit publishes none of its own)
  # carries that commit's pins, so compare against the pins of the commit the
  # set belongs to rather than the checkout's newer ones.
  try:
    binary = (folder / "jetlinkd-rs").read_bytes()
    for name in PIN_FILES:
      rel = f"rust/crates/jetlink/data/{name}"
      if commit:
        pin = subprocess.check_output(["git", "show", f"{commit}:{rel}"],
                                      stderr=subprocess.DEVNULL)
      else:
        pin = Path(rel).read_bytes()
      if not pin or pin not in binary:
        return False
    return True
  except (OSError, subprocess.CalledProcessError):
    return False


def pins_match_ancestor(folder, head):
  # A [skip ci] pin commit has no set of its own; its device installs the
  # latest compatible ancestor's set, whose embedded pins are that ancestor's.
  # The build stamp then names the pin commit, so skip must accept such a set.
  try:
    binary = (folder / "jetlinkd-rs").read_bytes()
    commits = subprocess.check_output(
      ["git", "rev-list", "--max-count=30", head], stderr=subprocess.DEVNULL).decode().split()
  except (OSError, subprocess.CalledProcessError):
    return False
  for commit in commits:
    try:
      pins = [subprocess.check_output(
        ["git", "show", f"{commit}:rust/crates/jetlink/data/{name}"],
        stderr=subprocess.DEVNULL) for name in PIN_FILES]
    except (OSError, subprocess.CalledProcessError):
      continue
    if not all(pins) or any(pin not in binary for pin in pins):
      continue
    try:
      if subprocess.call(["git", "diff", "--quiet", "--no-renames", commit, head, "--", ".",
                          ":(exclude)docs/**",
                          ":(exclude)rust/crates/jetlink/data/host_release.json",
                          ":(exclude)rust/crates/jetlink/data/springbok_host_release.json",
                          ":(exclude)rust/crates/jetlink/data/noo-release.json"],
                         stderr=subprocess.DEVNULL) == 0:
        return True
    except OSError:
      return False
  return False


def main():
  if sys.argv[1] == "pins":
    commit = sys.argv[3] if len(sys.argv) > 3 else None
    return int(not pins_match(Path(sys.argv[2]), commit))
  action, old, head = sys.argv[1:4]
  data = config()
  if action == "skip":
    names = [b for s in data["stages"] for b in values(s["args"], "--bin")]
    pins = pins_match(BIN) or (old == head and pins_match_ancestor(BIN, head))
    return int(not (ready(BIN, names) and changed(old, head) == [] and pins))
  directory, output = map(Path, sys.argv[4:6])
  paths = None if action == "full" else changed(old, head)
  if paths is not None and not pins_match(BIN):
    paths = None
  mode, stages, bins = plan(data, paths, output, BIN)
  common = data["common"]
  if common[:2] != ["cargo", "build"] or "--locked" not in common:
    raise ValueError("invalid common command")
  lines(directory / "count", [str(len(data["stages"]))])
  lines(directory / "common", common[2:])
  lines(directory / "all", bins)
  lines(directory / "install", [name for _, _, targets in stages for name in targets])
  lines(directory / "stages", [name for name, _, _ in stages])
  for name, args, _ in stages:
    lines(directory / name, args)
  print(mode)


if __name__ == "__main__":
  sys.exit(main())
