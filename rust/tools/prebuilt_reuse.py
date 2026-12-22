#!/usr/bin/env python3
"""Reuse the newest rust-prebuilt release when this commit changed no binary input.

usage: prebuilt_reuse.py OUTPUT_DIR OS_VERSION

Exit 0 when the release assets were downloaded to OUTPUT_DIR and rewritten for
this commit (the workflow skips the build). Exit 1 (with a reason on stdout)
for any full-build condition: manual workflow_dispatch is handled by the
workflow, no previous release, another AGNOS version, a missing / invalid
manifest or any changed path that feeds the binaries.
"""
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import time

# Paths whose change can alter a compiled binary. Anything else (Python, web,
# docs, signed Jetson pin JSON, workflows, tools) leaves the binaries identical,
# except rust/crates/** which holds the Rust sources, the embedded data (Jetson
# host pins, weights, alerts) and C/C++ build scripts.
BINARY_PREFIXES = (
    "rust/crates/",
    "device-inputs/",
    "opendbc_repo/",
    "rednose_repo/",
    "third_party/linux/",
    "rust/ci/",
    "openpilot/cereal/",
    "openpilot/common/",
    "openpilot/tools/replay/",
    "openpilot/system/loggerd/encoder/",
)
BINARY_FILES = {
    "rust/Cargo.toml",
    "rust/Cargo.lock",
    "rust/rust-toolchain.toml",
    "rust/tools/prebuild_arm64.sh",
    "rust/tools/device_toolchain.sh",
}


def is_binary_input(path):
    return path in BINARY_FILES or any(path.startswith(prefix) for prefix in BINARY_PREFIXES)


def run(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kwargs)


def expected_binaries():
    build = json.loads(pathlib.Path("rust/ci/runtime/build-args.json").read_text())
    names = set()
    for stage in build["stages"]:
        args = stage["args"]
        names |= {args[i + 1] for i in range(0, len(args), 2) if args[i] == "--bin"}
    names.discard("openpilot-runtime-install")
    return names


def previous_release(repo, head):
    out = run("gh", "api", "--paginate", f"repos/{repo}/releases?per_page=100").stdout
    # --paginate may concatenate pages; parse each JSON document separately.
    decoder = json.JSONDecoder()
    releases, index = [], 0
    while index < len(out):
        while index < len(out) and out[index].isspace():
            index += 1
        if index >= len(out):
            break
        value, index = decoder.raw_decode(out, index)
        if isinstance(value, list):
            releases.extend(value)
    candidates = [
        release
        for release in releases
        if not release.get("draft")
        and str(release.get("tag_name", "")).startswith("rust-prebuilt-")
        and re.fullmatch(r"[0-9a-f]{40}", str(release.get("target_commitish", "")))
        and release["target_commitish"] != head
    ]
    candidates.sort(key=lambda release: release.get("created_at", ""), reverse=True)
    return candidates[0] if candidates else None


def validate_manifest(manifest, prev_sha, os_version):
    if manifest.get("schema") != 1 or manifest.get("kind") != "comma-rust-runtime":
        return "unknown manifest format"
    if manifest.get("commit") != prev_sha:
        return "manifest commit does not match the release target"
    if manifest.get("arch") != "aarch64":
        return "manifest is not aarch64"
    if manifest.get("os") != os_version:
        return f"built for AGNOS {manifest.get('os')}, need {os_version}"
    if manifest.get("archives"):
        return "previous release is a whole-set bundle, not per-binary"
    if manifest.get("package") not in (None, "", "per-binary"):
        return "unknown package layout"
    files = manifest.get("files") or []
    names = set()
    for item in files:
        path = item.get("path", "")
        if not path.startswith("rust/bin/") or "/" in path[len("rust/bin/"):]:
            return f"unexpected path {path}"
        names.add(path[len("rust/bin/"):])
        if not isinstance(item.get("size"), int) or item["size"] <= 0:
            return f"bad size for {path}"
        if len(item.get("sha256", "")) != 64:
            return f"bad digest for {path}"
    want = expected_binaries()
    if names != want:
        return "the manifest and this commit name different binaries"
    return None


def changed_paths(prev_sha, head):
    run("git", "fetch", "--no-tags", "--depth=1", "origin", prev_sha)
    run("git", "cat-file", "-e", f"{prev_sha}^{{commit}}")
    out = run("git", "diff", "--name-only", prev_sha, head).stdout
    return [line for line in out.splitlines() if line]


def patch_dist(dist, prev_short, new_short, prev_sha, head, branch, manifest):
    stamp = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    old_json = dist / f"rust-prebuilt-{prev_short}.json"
    manifest["commit"] = head
    manifest["short"] = new_short
    manifest["branch"] = branch
    manifest["built_at"] = stamp
    manifest["reused_from"] = prev_sha
    new_json = dist / f"rust-prebuilt-{new_short}.json"
    new_json.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    if old_json != new_json and old_json.exists():
        old_json.unlink()
    plain = dist / "manifest"
    lines = plain.read_text().splitlines() if plain.exists() else []
    if lines and lines[0].startswith("commit "):
        lines[0] = f"commit {head}"
    else:
        lines.insert(0, f"commit {head}")
    plain.write_text("\n".join(lines) + "\n")
    summary = dist / "summary.txt"
    text = summary.read_text() if summary.exists() else ""
    rows = text.splitlines()
    if rows and rows[0].startswith("commit "):
        rows[0] = f"commit {head}"
    else:
        rows.insert(0, f"commit {head}")
    rows.append(f"reused binaries from rust-prebuilt-{prev_short} ({prev_sha}); no binary inputs changed")
    summary.write_text("\n".join(rows) + "\n")


def main():
    if len(sys.argv) != 3:
        print("usage: prebuilt_reuse.py OUTPUT_DIR OS_VERSION")
        return 1
    dist = pathlib.Path(sys.argv[1])
    os_version = sys.argv[2]
    repo = os.environ.get("GITHUB_REPOSITORY", "2020K9/carrotpilot")
    head = os.environ.get("GITHUB_SHA") or run("git", "rev-parse", "HEAD").stdout.strip()
    branch = os.environ.get("GITHUB_REF_NAME") or run("git", "rev-parse", "--abbrev-ref", "HEAD").stdout.strip()
    try:
        release = previous_release(repo, head)
    except Exception as error:  # noqa: BLE001 - any lookup failure means a full build
        print(f"reuse: cannot list releases: {error}")
        return 1
    if release is None:
        print("reuse: no previous rust-prebuilt release")
        return 1
    prev_sha = release["target_commitish"]
    prev_short = prev_sha[:12]
    tag = release["tag_name"]
    print(f"reuse: previous release {tag} ({prev_sha})")
    try:
        paths = changed_paths(prev_sha, head)
    except Exception as error:  # noqa: BLE001
        print(f"reuse: cannot diff against {prev_sha}: {error}")
        return 1
    binary = [path for path in paths if is_binary_input(path)]
    if binary:
        shown = ", ".join(binary[:12]) + (" ..." if len(binary) > 12 else "")
        print(f"reuse: {len(binary)} binary inputs changed ({shown}); building")
        return 1
    print(f"reuse: {len(paths)} changed paths, none binary")
    work = dist.parent / "reuse-tmp"
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True)
    try:
        manifest_name = f"rust-prebuilt-{prev_short}.json"
        run("gh", "release", "download", tag, "-R", repo, "-p", manifest_name, "-D", str(work), "--clobber")
        manifest = json.loads((work / manifest_name).read_text())
        problem = validate_manifest(manifest, prev_sha, os_version)
        if problem:
            print(f"reuse: {problem}; building")
            return 1
        shutil.rmtree(dist, ignore_errors=True)
        dist.mkdir(parents=True)
        run("gh", "release", "download", tag, "-R", repo, "-D", str(dist), "--clobber")
        patch_dist(dist, prev_short, head[:12], prev_sha, head, branch, manifest)
    except Exception as error:  # noqa: BLE001
        print(f"reuse: download failed: {error}; building")
        shutil.rmtree(dist, ignore_errors=True)
        return 1
    print(f"reuse: prepared rust-prebuilt-{head[:12]} from {prev_sha}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
