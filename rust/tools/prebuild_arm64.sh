#!/usr/bin/env bash
# Build the comma runtime binaries on a Linux ARM64 host (GitHub Actions
# ubuntu-24.04-arm) and package each binary as its own <binary>.zst asset with
# a SHA-256 manifest, so an updated comma downloads only the binaries whose hash
# differs from its rust/bin instead of compiling for minutes.
# rust/tools/device_prebuild.sh does the device side of this.
#
#   bash rust/tools/prebuild_arm64.sh AGNOS_VERSION OUTPUT_DIR
#
# AGNOS_VERSION is the /VERSION of the rootfs the binaries must run on:
#   19.8-carrot-bt1   the older rootfs (manual run)
#   20.8-carrot-k9    the AGNOS 20.8 image (tools/agnos-k9), default for a push
# .github/workflows/rust-prebuild-arm64.yml picks it and uploads OUTPUT_DIR
# (manifest, rust-prebuilt-<commit>.json and one .zst per binary) to the
# release rust-prebuilt-<commit>.
#
# Nothing here is downloaded from the network: the toolchain, the vendored
# crates, ffmpeg, opencv and the runtime libraries all come from the commit's
# own device-inputs bundles, unpacked and used with the same
# rust/tools/device_toolchain.sh the device build uses. The same commit and the
# same flags therefore produce the same binaries the comma would compile.
# The cargo target directory is rust/target, restored by actions/cache between
# runs; rust/tools/prebuilt_mtime.py gives unchanged files back the old mtime
# from the previous successful build so cargo rebuilds only the changed crates.
set -uo pipefail

os_version=${1:?usage: prebuild_arm64.sh AGNOS_VERSION OUTPUT_DIR}
dist=${2:?usage: prebuild_arm64.sh AGNOS_VERSION OUTPUT_DIR}
root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P) || exit 1
cd "$root" || exit 1
head=$(git rev-parse HEAD) || exit 1
short=${head:0:12}
started=$SECONDS
status() { printf '[%ss] %s\n' "$((SECONDS - started))" "$*"; }
die() { printf 'prebuild: %s\n' "$*" >&2; exit 1; }

[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] ||
  die 'this build needs a Linux aarch64 host'
[[ ! -e /AGNOS ]] || die 'refusing to build on the comma itself'
[[ -f rust/tools/device_toolchain.sh ]] || die 'rust/tools/device_toolchain.sh is missing'
[[ -f rust/ci/runtime/build-args.json ]] || die 'rust/ci/runtime/build-args.json is missing'
mkdir -p "$dist" || die 'could not create the output directory'

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/rust-prebuild.XXXXXXXX") || die 'no temporary directory'
trap 'rm -rf -- "$work"' EXIT
store=$work/store
sdk=$store/sdk
plan=$work/plan
mkdir -p "$sdk" "$plan" || die 'could not prepare the build store'

status 'Unpacking build tools from device-inputs/sdk'
cat device-inputs/sdk.tar.zst.* | zstd -dc -T0 | tar -xf - -C "$sdk" ||
  die 'the SDK bundle could not be unpacked'
status 'Unpacking runtime files from device-inputs/assets'
cat device-inputs/assets.tar.zst.* | zstd -dc -T0 | tar -xf - -C "$root" ||
  die 'the runtime bundle could not be unpacked'
[[ -d rust/bin && ! -L rust/bin ]] || die 'the runtime bundle left no rust/bin'

export LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
# Same compiler, linker, feature flags, SDK paths and cargo profile as the
# device build; the file is shared so the two cannot drift apart.
# shellcheck source=/dev/null
source rust/tools/device_toolchain.sh || die "the $os_version toolchain is incomplete on this host"
[[ "$(command -v cargo)" == "$sdk/rust/bin/cargo" ]] ||
  die 'cargo is not the one from the SDK bundle'

# GitHub Actions caches rust/target (key rust-20.8-target-<sha>). A fresh
# checkout makes every source newer than the cached outputs, so set unchanged
# files and directories back to an old fixed mtime before compiling. The index
# of the previous successful build is removed now and written only after this
# build finishes; a cache saved from a failed build has none and rebuilds as
# before.
export CARGO_TARGET_DIR=$root/rust/target
mkdir -p "$CARGO_TARGET_DIR" || die 'could not create the cargo target directory'
source_index=$CARGO_TARGET_DIR/.prebuilt-source-index
if [[ -f $source_index ]]; then
  status 'Restoring mtimes of unchanged sources from the cached build'
  python3 -I rust/tools/prebuilt_mtime.py "$root" "$source_index" ||
    die 'could not apply the cached source mtimes'
fi
rm -f "$source_index"
artifacts=$work/artifacts.jsonl
: > "$artifacts" || die 'could not record build artifacts'
# device_toolchain.sh asks for the libclang of the AGNOS rootfs (llvm-18 on
# 19.8, llvm-20 on 20.8). A runner usually carries one of them; bindgen only
# needs a libclang that parses the same headers.
if [[ ! -e ${LIBCLANG_PATH:-/nonexistent}/libclang.so ]]; then
  found=
  for candidate in /usr/lib/llvm-*/lib/libclang.so /usr/lib/aarch64-linux-gnu/libclang.so*; do
    [[ -e $candidate ]] || continue
    found=${candidate%/libclang.so}
    found=${found%/libclang.so.*}
    break
  done
  [[ -n $found ]] || die 'no libclang is installed for bindgen'
  status "Using $found for libclang instead of $LIBCLANG_PATH"
  export LIBCLANG_PATH=$found
fi

# The SDK's ffmpeg links against codec libraries that the AGNOS rootfs carries
# (libx264.so.164 among them) and a plain runner does not. The device resolves
# them when it starts the binary; the link in the runner only needs to record
# libavcodec as a dependency, so shared-library symbols may stay open. The ldd
# check further down still refuses a binary that cannot resolve a library.
RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,--allow-shlib-undefined"
export RUSTFLAGS

output=$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release
mkdir -p "$output" || die 'could not create the cargo target directory'
# A full plan, never a partial one: a release asset must hold every binary.
python3 -I rust/tools/device_build_plan.py full '' '' "$plan" "$output" ||
  die 'could not plan the build'
mapfile -t common < "$plan/common" || die 'missing build options'
mapfile -t stages < "$plan/stages" || die 'missing build stages'
mapfile -t bins < "$plan/all" || die 'missing runtime list'
[[ ${#stages[@]} == 11 && ${#bins[@]} == 88 ]] ||
  die "unexpected build plan: ${#stages[@]} stages, ${#bins[@]} binaries"

jobs=${PREBUILD_JOBS:-3}
status "Compiling ${#stages[@]} stages with $jobs jobs for $os_version"
for stage in "${stages[@]}"; do
  mapfile -t arguments < "$plan/$stage" || die "missing arguments for $stage"
  status "Building $stage"
  built=
  for count in "$jobs" 2 1; do
    if cargo --config 'source.crates-io.replace-with="device-vendor"' \
        --config "source.device-vendor.directory=\"$sdk/vendor\"" \
        build "${common[@]}" --offline --message-format=json-render-diagnostics \
        -j "$count" "${arguments[@]}" >> "$artifacts"; then
      built=1
      break
    fi
    status "$stage stopped with $count jobs"
  done
  [[ -n $built ]] || die "compilation failed: $stage"
done

for bin in "${bins[@]}"; do
  [[ -x $output/$bin && -s $output/$bin ]] || die "missing build output: $bin"
  install -m 755 "$output/$bin" "rust/bin/.$bin.tmp" &&
    mv -f "rust/bin/.$bin.tmp" "rust/bin/$bin" ||
    die "could not install $bin"
done
status "Installed ${#bins[@]} binaries into rust/bin"

# What the device cannot check before trusting the download: every library the
# binaries ask for must come from the bundles or the AGNOS rootfs. A library the
# bundles do provide but this host cannot find is a packaging error.
: > "$work/unresolved"
for bin in "${bins[@]}"; do
  ldd "$output/$bin" 2>&1 | grep -F 'not found' >> "$work/unresolved"
done
unresolved=$(sort -u "$work/unresolved" | wc -l)
provided=
while read -r line; do
  [[ -n $line ]] || continue
  soname=${line%% *}
  for directory in rust/bin/lib "$sdk/ffmpeg/lib" "$sdk/opencv/install/lib" \
                   "$sdk/capnp/usr/lib/aarch64-linux-gnu" "$sdk/ort" "$sdk/raylib"; do
    [[ -d $directory ]] || continue
    if [[ -n $(find "$directory" -maxdepth 2 -name "$soname" -print -quit 2>/dev/null) ]]; then
      provided+="$soname "
    fi
  done
done < <(sort -u "$work/unresolved")
[[ -z $provided ]] || die "the bundle should have provided: $provided"
status "$unresolved libraries are left to the AGNOS rootfs; the device checks them again"

: > "$work/names.txt"
for bin in "${bins[@]}"; do
  printf '%s\n' "$bin" >> "$work/names.txt"
done
stamp=$(git show -s --format=%ct "$head")
# One .zst per binary: the device downloads and replaces only the binaries
# whose hash differs from its rust/bin.
for bin in "${bins[@]}"; do
  zstd -19 -T0 -q -f "rust/bin/$bin" -o "$dist/$bin.zst" ||
    die "could not compress $bin with zstd"
done
status 'Per-binary .zst assets written'

python3 - "$root" "$dist" "$head" "$short" "$os_version" "$sdk" "$output" "$stamp" \
         "$jobs" "$work/unresolved" "$provided" "${stages[*]}" "$work/names.txt" \
         <<'PY' || die 'could not write the manifest'
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import time

root = pathlib.Path(sys.argv[1])
dist = pathlib.Path(sys.argv[2])
head = sys.argv[3]
short = sys.argv[4]
os_version = sys.argv[5]
sdk = pathlib.Path(sys.argv[6])
output = pathlib.Path(sys.argv[7])
stamp = int(sys.argv[8])
jobs = sys.argv[9]
unresolved_names = sorted({line.split()[0] for line in
                           pathlib.Path(sys.argv[10]).read_text().splitlines() if line.strip()})
unresolved = len(unresolved_names)
provided = sys.argv[11]
stages = sys.argv[12]


def digest(path):
  h = hashlib.sha256()
  with open(path, 'rb') as handle:
    for block in iter(lambda: handle.read(1 << 20), b''):
      h.update(block)
  return h.hexdigest()


def symbol_versions(path):
  # The versioned symbol names sit in the dynamic string table, so the file
  # itself carries the requirement. Reading the bytes needs no binutils, which
  # a runner image may not have for every format.
  try:
    data = path.read_bytes()
  except OSError:
    return set()
  return {match.group(0).decode() for match in
          re.finditer(rb'(?:GLIBC|GLIBCXX|CXXABI)_\d+(?:\.\d+)+', data)}


def newest(names, prefix):
  versions = []
  for name in names:
    if not name.startswith(prefix):
      continue
    parts = name[len(prefix):].split('.')
    if all(part.isdigit() for part in parts):
      versions.append(tuple(int(part) for part in parts))
  return '.'.join(str(part) for part in max(versions)) if versions else ''


def run(*command):
  try:
    return subprocess.run(command, capture_output=True, text=True, check=True).stdout.strip()
  except (OSError, subprocess.CalledProcessError):
    return ''


files = []
symbols = set()
names = pathlib.Path(sys.argv[13]).read_text().split()
for name in names:
  path = root / 'rust/bin' / name
  if not path.is_file() or not os.access(path, os.X_OK):
    raise SystemExit('missing build output: ' + name)
  files.append({'path': 'rust/bin/' + name, 'size': path.stat().st_size,
                'sha256': digest(path), 'mode': '755'})
  symbols |= symbol_versions(path)

libs = []
lib_dir = root / 'rust/bin/lib'
if lib_dir.is_dir():
  for path in sorted(lib_dir.iterdir()):
    if path.is_file() and not path.name.startswith('.'):
      libs.append({'path': str(path.relative_to(root)), 'size': path.stat().st_size,
                   'sha256': digest(path)})

# The manifest is the SHA-256 list of the binaries. No whole-set archive is
# published; device_prebuild.sh detects this layout by the missing archives
# field and downloads only the binaries whose hash differs from rust/bin.
assets_bytes = 0
for item in files:
  name = pathlib.Path(item['path']).name
  zst = dist / (name + '.zst')
  if not zst.is_file() or zst.stat().st_size <= 0:
    raise SystemExit('missing compressed asset: ' + zst.name)
  item['zst_size'] = zst.stat().st_size
  assets_bytes += zst.stat().st_size

# Also write the plain manifest form (commit, then sha256 size name lines),
# the same layout the upstream prebuilt runner publishes.
(dist / 'manifest').write_text(
  'commit ' + head + '\n' +
  ''.join(f"{item['sha256']} {item['size']} {pathlib.Path(item['path']).name}\n" for item in files))

manifest = {
  'schema': 1,
  'kind': 'comma-rust-runtime',
  'package': 'per-binary',
  'commit': head,
  'short': short,
  'branch': os.environ.get('GITHUB_REF_NAME', run('git', 'rev-parse', '--abbrev-ref', 'HEAD')),
  'os': os_version,
  'arch': 'aarch64',
  'built_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
  'commit_time': stamp,
  'builder': {
    'runner': os.environ.get('RUNNER_NAME', run('uname', '-n')),
    'host': run('uname', '-sr') or 'Linux aarch64',
    'gcc': run('gcc', '-dumpfullversion') or run('gcc', '--version'),
    'rustc': run(str(sdk / 'rust/bin/rustc'), '--version'),
    'cargo': run(str(sdk / 'rust/bin/cargo'), '--version'),
    'glibc': run('getconf', 'GNU_LIBC_VERSION').replace('glibc ', ''),
    'jobs': jobs,
    'stages': stages.split(),
    'profile': {'lto': 'false', 'codegen_units': '16', 'debug': '0', 'incremental': '0'},
  },
  'abi': {
    'glibc_max': newest(symbols, 'GLIBC_'),
    'glibcxx_max': newest(symbols, 'GLIBCXX_'),
    'cxxabi_max': newest(symbols, 'CXXABI_'),
    'unresolved_on_builder': unresolved_names,
    'bundle_missing': provided,
  },
  'counts': {'binaries': len(files), 'libs': len(libs)},
  'installed_bytes': sum(item['size'] for item in files),
  'assets_bytes': assets_bytes,
  'files': files,
  'libs': {'count': len(libs), 'bytes': sum(item['size'] for item in libs),
           'inventory': libs},
  'archives': {},
}
(dist / f'rust-prebuilt-{short}.json').write_text(
  json.dumps(manifest, indent=2, sort_keys=True) + '\n')

lines = [
  f"commit {head}",
  f"os {os_version}",
  f"binaries {len(files)} ({manifest['installed_bytes'] / 1e6:.1f} MB in rust/bin)",
  f"libs {len(libs)} ({manifest['libs']['bytes'] / 1e6:.1f} MB in rust/bin/lib)",
  f"zst {len(files)} files ({assets_bytes / 1e6:.1f} MB)",
]
lines.append(f"abi glibc<={manifest['abi']['glibc_max']} glibcxx<={manifest['abi']['glibcxx_max']}")
(dist / 'summary.txt').write_text('\n'.join(lines) + '\n')
print('\n'.join(lines))
PY

# Keep only this build's outputs in the cache and record the source index for
# the next run's prebuilt_mtime.py. Written last: a failed build saves a cache
# without an index, so the next run rebuilds everything.
python3 -I rust/tools/device_sweep_target.py "$CARGO_TARGET_DIR" "$artifacts" ||
  die 'could not sweep the cargo target directory'
git ls-files -s -z > "$source_index" || die 'could not record the source index'
status "Prebuild finished (${#bins[@]} binaries, $(($(du -sb "$dist" | cut -f1) >> 20)) MB of assets)"
