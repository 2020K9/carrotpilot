#!/usr/bin/env bash
# Build the comma runtime binaries on a Linux ARM64 host (GitHub Actions
# ubuntu-24.04-arm) and package them as one GitHub Release asset, so an updated
# comma downloads them instead of compiling for minutes.
# rust/tools/device_prebuild.sh does the device side of this.
#
#   bash rust/tools/prebuild_arm64.sh AGNOS_VERSION OUTPUT_DIR
#
# AGNOS_VERSION is the /VERSION of the rootfs the binaries must run on:
#   19.8-carrot-bt1   rust branch
#   20.8-carrot-k9    1.0러스트 branch
# .github/workflows/rust-prebuild-arm64.yml picks it from the branch and
# uploads OUTPUT_DIR to the release rust-prebuilt-<commit>.
#
# Nothing here is downloaded from the network: the toolchain, the vendored
# crates, ffmpeg, opencv and the runtime libraries all come from the commit's
# own device-inputs bundles, unpacked and used with the same
# rust/tools/device_toolchain.sh the device build uses. The same commit and the
# same flags therefore produce the same binaries the comma would compile.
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
        build "${common[@]}" --offline -j "$count" "${arguments[@]}"; then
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

paths=()
: > "$work/names.txt"
for bin in "${bins[@]}"; do
  paths+=("rust/bin/$bin")
  printf '%s\n' "$bin" >> "$work/names.txt"
done
tar -C "$root" --owner=0 --group=0 --numeric-owner --sort=name \
    --mtime="@$(git show -s --format=%ct "$head")" -cf "$work/runtime.tar" "${paths[@]}" ||
  die 'could not archive the binaries'
stamp=$(git show -s --format=%ct "$head")
zstd -q -10 -T0 -f "$work/runtime.tar" -o "$dist/rust-prebuilt-$short.tar.zst" ||
  die 'could not compress with zstd'
gzip -9 -n -c "$work/runtime.tar" > "$dist/rust-prebuilt-$short.tar.gz" ||
  die 'could not compress with gzip'
status 'Archives written'

python3 - "$root" "$dist" "$head" "$short" "$os_version" "$sdk" "$output" "$stamp" \
         "$jobs" "$work/unresolved" "$provided" "${stages[*]}" "$work/names.txt" \
         <<'PY' || die 'could not write the manifest'
import hashlib
import json
import os
import pathlib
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
  text = ''
  # binutils of the target architecture, the host's, then a raw look at the
  # dynamic strings: whichever of them the runner has.
  for command in (['aarch64-linux-gnu-objdump', '-T'], ['objdump', '-T'],
                  ['aarch64-linux-gnu-readelf', '--dyn-syms', '--wide'],
                  ['readelf', '--dyn-syms', '--wide']):
    try:
      text = subprocess.run(command + [str(path)], capture_output=True,
                            text=True, check=True).stdout
      break
    except (OSError, subprocess.CalledProcessError):
      continue
  if not text:
    try:
      text = subprocess.run(['strings', '-a', str(path)], capture_output=True,
                            text=True, check=True).stdout
    except (OSError, subprocess.CalledProcessError):
      return set()
  found = set()
  for token in text.replace('\t', ' ').split():
    if token.startswith(('GLIBC_', 'GLIBCXX_', 'CXXABI_')):
      found.add(token.rstrip(','))
  return found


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

archives = {}
for name in (f'rust-prebuilt-{short}.tar.zst', f'rust-prebuilt-{short}.tar.gz'):
  path = dist / name
  key = 'tar.zst' if name.endswith('.zst') else 'tar.gz'
  archives[key] = {'name': name, 'size': path.stat().st_size, 'sha256': digest(path)}

manifest = {
  'schema': 1,
  'kind': 'comma-rust-runtime',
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
  'files': files,
  'libs': {'count': len(libs), 'bytes': sum(item['size'] for item in libs),
           'inventory': libs},
  'archives': archives,
}
(dist / f'rust-prebuilt-{short}.json').write_text(
  json.dumps(manifest, indent=2, sort_keys=True) + '\n')

lines = [
  f"commit {head}",
  f"os {os_version}",
  f"binaries {len(files)} ({manifest['installed_bytes'] / 1e6:.1f} MB in rust/bin)",
  f"libs {len(libs)} ({manifest['libs']['bytes'] / 1e6:.1f} MB in rust/bin/lib)",
]
for key, item in archives.items():
  lines.append(f"{key} {item['name']} {item['size'] / 1e6:.1f} MB")
lines.append(f"abi glibc<={manifest['abi']['glibc_max']} glibcxx<={manifest['abi']['glibcxx_max']}")
(dist / 'summary.txt').write_text('\n'.join(lines) + '\n')
print('\n'.join(lines))
PY

status 'Prebuild finished'
