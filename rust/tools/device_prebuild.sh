#!/usr/bin/env bash
# Install the runtime built for this exact commit instead of compiling it.
#
# rust/tools/device_build.sh calls this right before the local cargo build. It
# exits 0 only when rust/bin now holds the commit's own binaries, verified
# against the manifest the build published; every other result means "no usable
# download" and the caller compiles locally exactly as it did before. Nothing
# here can make the update fail: an offline comma, a missing release, a hash
# mismatch or an ABI the rootfs cannot run all end in a few seconds.
#
#   bash rust/tools/device_prebuild.sh --head SHA [--root .] [--bin rust/bin]
#        [--store DIR] [--os VERSION] [--base URL] [--log FILE]
#
# --bundle/--manifest read a local pair instead of GitHub, so the same checks
# can be tested without a network.
#
# exit 0 installed, 3 not applicable, 4 manifest refused, 5 not published,
# 6 download or digest failed, 7 ABI or dependency check failed.
set -uo pipefail

head= root=. bin=rust/bin store= os= base=https://github.com/2020K9/carrotpilot/releases/download
log= bundle= manifest_file=
while [[ $# -gt 0 ]]; do
  case $1 in
    --head) head=$2; shift 2 ;;
    --root) root=$2; shift 2 ;;
    --bin) bin=$2; shift 2 ;;
    --store) store=$2; shift 2 ;;
    --os) os=$2; shift 2 ;;
    --base) base=$2; shift 2 ;;
    --log) log=$2; shift 2 ;;
    --bundle) bundle=$2; shift 2 ;;
    --manifest) manifest_file=$2; shift 2 ;;
    *) echo "unsupported option: $1" >&2; exit 2 ;;
  esac
done
[[ -n $head && -n $store ]] || { echo 'usage: device_prebuild.sh --head SHA --store DIR' >&2; exit 2; }
[[ ${#head} == 40 && $head != *[!0-9a-f]* ]] || { echo 'invalid commit' >&2; exit 2; }
cd "$root" || { echo 'no checkout' >&2; exit 2; }
mkdir -p "$store" || exit 3
[[ -n $log ]] || log=/dev/null

note() { printf '[%s] prebuild: %s\n' "$(date '+%F %T')" "$*" >> "$log"; }
say() { printf 'prebuild: %s\n' "$*"; note "$*"; }
refuse() { say "$2"; exit "$1"; }

started=$(cut -d. -f1 /proc/uptime)
elapsed() { echo $(($(cut -d. -f1 /proc/uptime) - ${started:-0})); }

short=${head:0:12}
tag=rust-prebuilt-$short
# Only a checkout that matches the commit, with the unpacked runtime files the
# download writes into, can take a prebuilt set. A dirty rust tree means the
# comma is running something no release was built from.
[[ -d $bin && ! -L $bin ]] || refuse 3 'no runtime directory to install into'
[[ -f $bin/.assets ]] || refuse 3 'runtime files are not unpacked yet'
[[ -z $(git status --porcelain --untracked-files=no -- rust/ 2>/dev/null) ]] ||
  refuse 3 'the rust tree has local changes'
[[ $(git rev-parse HEAD 2>/dev/null) == "$head" ]] || refuse 3 'the checkout moved'

for tool in sha256sum python3 tar; do
  command -v "$tool" > /dev/null || refuse 3 "no $tool on this device"
done
[[ -n $bundle ]] || command -v curl > /dev/null || refuse 3 'no curl on this device'

work=$(mktemp -d "$store/prebuild.XXXXXXXX") || exit 3
trap 'rm -rf -- "$work"' EXIT
manifest=$work/manifest.json
if [[ -n $manifest_file ]]; then
  cp -- "$manifest_file" "$manifest" || exit 3
else
  url=$base/$tag/$tag.json
  # 404 is the normal answer for a commit that has no prebuild yet.
  code=$(curl -sS -fL --connect-timeout 5 --max-time 30 --speed-limit 200 --speed-time 20 \
              -o "$manifest" -w '%{http_code}' "$url" 2>> "$log") || code=${code:-000}
  case $code in
    200) ;;
    404) refuse 5 "no prebuild published for ${short}" ;;
    000) refuse 5 'GitHub is unreachable' ;;
    *) refuse 5 "GitHub answered $code" ;;
  esac
fi

# The manifest is the one thing a device reads before trusting the download:
# it must describe this commit, this OS and this architecture only.
python3 - "$manifest" "$head" "$os" "$work" <<'PY' || refuse 4 'the manifest does not describe this device'
import json
import pathlib
import sys

manifest, head, os_version, work = sys.argv[1:5]
data = json.loads(pathlib.Path(manifest).read_text())


def fail(reason):
  print('prebuild: ' + reason, file=sys.stderr)
  sys.exit(1)


if data.get('schema') != 1 or data.get('kind') != 'comma-rust-runtime':
  fail('unknown manifest format')
if data.get('commit') != head:
  fail('built for another commit')
if data.get('arch') != 'aarch64':
  fail('built for another architecture')
device_os = os_version if os_version not in ('', 'host', 'unknown') else ''
if device_os and data.get('os') != device_os:
  fail(f"built for AGNOS {data.get('os')}, this is {device_os}")

files = data.get('files') or []
expected = set()
try:
  plan = json.loads(pathlib.Path('rust/ci/runtime/build-args.json').read_text())
  for stage in plan['stages']:
    args = stage['args']
    expected |= {args[i + 1] for i in range(0, len(args), 2) if args[i] == '--bin'}
except (OSError, ValueError, KeyError, IndexError):
  fail('cannot read this commit\'s build plan')
expected.discard('openpilot-runtime-install')
if len(files) != len(expected) or len(expected) != 88:
  fail(f'{len(files)} binaries in the manifest, this commit builds {len(expected)}')
names = set()
for item in files:
  path = item.get('path') or ''
  if not path.startswith('rust/bin/') or path.count('/') != 2 or '..' in path:
    fail('unexpected path ' + path)
  name = path.split('/', 2)[2]
  if name in names:
    fail('duplicate ' + name)
  names.add(name)
  if not isinstance(item.get('size'), int) or item['size'] <= 0:
    fail('bad size for ' + name)
  digest = item.get('sha256') or ''
  if len(digest) != 64:
    fail('bad digest for ' + name)
if names != expected:
  fail('the manifest and this commit name different binaries')

archives = data.get('archives') or {}
for key in ('tar.zst', 'tar.gz'):
  item = archives.get(key)
  if item and (not isinstance(item.get('size'), int) or len(item.get('sha256') or '') != 64):
    fail('bad archive entry ' + key)
if not any(archives.get(key) for key in ('tar.zst', 'tar.gz')):
  fail('no archive in the manifest')

abi = data.get('abi') or {}
work = pathlib.Path(work)
(work / 'files.tsv').write_text(''.join(
  f"{item['path']}\t{item['size']}\t{item['sha256']}\n" for item in files))
(work / 'plan.env').write_text(''.join([
  f"OS={data.get('os', '')}\n",
  f"INSTALLED_BYTES={int(data.get('installed_bytes') or 0)}\n",
  f"GLIBC_MAX={abi.get('glibc_max', '')}\n",
  f"GLIBCXX_MAX={abi.get('glibcxx_max', '')}\n",
]))
PY

# shellcheck disable=SC1090
source "$work/plan.env" || refuse 4 'unreadable manifest'
[[ -n ${OS:-} ]] || refuse 4 'the manifest names no operating system'

# The binaries link against the rootfs: a newer library requirement than the
# device has would fail at start, not at build, so it is refused here.
version_ge() { [[ $(printf '%s\n%s\n' "$1" "$2" | sort -V | head -1) == "$2" ]]; }
device_glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')
if [[ -n ${GLIBC_MAX:-} && -n $device_glibc ]] && ! version_ge "$device_glibc" "$GLIBC_MAX"; then
  refuse 7 "the binaries need glibc $GLIBC_MAX, this rootfs has $device_glibc"
fi
if [[ -n ${GLIBCXX_MAX:-} ]]; then
  libstdcxx=$(ls /usr/lib/aarch64-linux-gnu/libstdc++.so.6 /usr/lib/libstdc++.so.6 2>/dev/null | head -1)
  if [[ -n $libstdcxx ]]; then
    device_cxx=$(strings "$libstdcxx" | sed -n 's/^GLIBCXX_\([0-9.]*\)$/\1/p' |
                 sort -V | tail -1)
    if [[ -n $device_cxx ]] && ! version_ge "$device_cxx" "$GLIBCXX_MAX"; then
      refuse 7 "the binaries need libstdc++ $GLIBCXX_MAX, this rootfs has $device_cxx"
    fi
  fi
fi

# Enough room for the archive and the unpacked set, twice the installed size.
free_mb=$(df -Pm "$bin" | awk 'NR == 2 {print $4}')
need_mb=$(( (${INSTALLED_BYTES:-0} * 2) / 1000000 ))
if [[ -n $free_mb && $free_mb -lt $need_mb ]]; then
  refuse 3 "only ${free_mb} MB free, the runtime needs ${need_mb} MB"
fi

key=tar.zst
archive_name=$tag.tar.zst
archive=
tree=
for key in tar.zst tar.gz; do
  read -r archive_name want_size want_sha < <(python3 - "$manifest" "$key" <<'PY'
import json
import sys
item = (json.load(open(sys.argv[1])).get('archives') or {}).get(sys.argv[2]) or {}
print(item.get('name', ''), item.get('size', ''), item.get('sha256', ''))
PY
)
  [[ -n $archive_name && -n $want_sha ]] || continue
  if [[ -n $bundle ]]; then
    candidate=$bundle
  else
    candidate=$work/$archive_name
    # A set is about 220 MB. Below 1 MB/s it takes longer than compiling, so the
    # download gives up after 20 s of that and the local build runs instead.
    curl -sS -fL --connect-timeout 5 --max-time 420 --speed-limit 1000000 --speed-time 20 \
         -o "$candidate" "$base/$tag/$archive_name" 2>> "$log" || {
      note "the $key download failed or was too slow"; rm -f "$candidate"; continue; }
  fi
  # Digest and size come from the manifest: a partial or swapped file is refused.
  got_size=$(stat -c %s "$candidate" 2>/dev/null)
  [[ $got_size == "$want_size" ]] || { note "$key is $got_size bytes, manifest says $want_size"; continue; }
  [[ $(sha256sum "$candidate" | cut -d' ' -f1) == "$want_sha" ]] || {
    note "$key digest mismatch"; continue; }
  [[ $key != tar.zst ]] || { command -v zstd > /dev/null || { note 'no zstd for the zst archive'; continue; }
    zstd -t -q "$candidate" >> "$log" 2>&1 || { note 'the zstd archive is corrupt'; continue; }; }
  candidate_tree=$work/tree-$key
  mkdir -p "$candidate_tree" || exit 3
  tar -x -f "$candidate" -C "$candidate_tree" >> "$log" 2>&1 || {
    note "$key did not unpack"; continue; }
  archive=$candidate
  tree=$candidate_tree
  say "downloaded $((got_size / 1000000)) MB ($key) in $(elapsed)s"
  break
done
[[ -n $tree ]] || refuse 6 'no usable archive for this commit'

while IFS=$'\t' read -r path size sha; do
  [[ -f $tree/$path ]] || refuse 4 "missing from the archive: $path"
  [[ $(stat -c %s "$tree/$path") == "$size" ]] || refuse 4 "wrong size: $path"
  [[ $(sha256sum "$tree/$path" | cut -d' ' -f1) == "$sha" ]] || refuse 4 "wrong digest: $path"
  [[ -x $tree/$path ]] || chmod 755 "$tree/$path"
done < "$work/files.tsv"

# The device is the only place where every library exists, so this is the one
# real dependency check: a binary that cannot resolve a library here would not
# start, and compiling locally is the better answer.
while IFS=$'\t' read -r path _; do
  if ldd "$tree/$path" 2>&1 | grep -Fq 'not found'; then
    refuse 7 "unresolved library in ${path##*/}"
  fi
done < "$work/files.tsv"

# Nothing is written into rust/bin until every file has been verified.
while IFS=$'\t' read -r path _; do
  name=${path##*/}
  mv -f "$tree/$path" "$bin/.$name.tmp" && mv -f "$bin/.$name.tmp" "$bin/$name" ||
    refuse 6 "could not install $name"
done < "$work/files.tsv"

say "installed ${OS} runtime for ${short} in $(elapsed)s"
exit 0
