#!/usr/bin/env bash
# Install the runtime built for this commit instead of compiling it.
#
# rust/tools/device_build.sh calls this right before the local cargo build. It
# exits 0 only when rust/bin now holds binaries that belong to this checkout,
# verified against the manifest the build published; every other result means
# "no usable download" and the caller compiles locally exactly as it did
# before. Nothing here can make the update fail: an offline comma, a missing
# release, a hash mismatch or an ABI the rootfs cannot run all end in seconds.
#
#   bash rust/tools/device_prebuild.sh --head SHA [--root .] [--bin rust/bin]
#        [--store DIR] [--os VERSION] [--base URL] [--log FILE]
#        [--network-wait SECONDS] [--network-interval SECONDS]
#   bash rust/tools/device_prebuild.sh --head SHA --from COMMIT [--root .] ...
#   bash rust/tools/device_prebuild.sh --list [--os VERSION] [--limit N] [--api URL]
#
# A set belongs to one commit, so a commit that has none is looked up among the
# last few ancestors whose difference to it is only docs and device scripts:
# those cannot change a binary. --from COMMIT installs the set published for
# another commit (the "previous prebuild" choice on the device); it still has
# to name exactly this checkout's binaries, match the OS and pass every digest
# and library check. --list prints the recent published sets for one OS as
# `short<TAB>date<TAB>title` lines. --bundle/--manifest read a local pair
# instead of GitHub, so the same checks can be tested without a network.
#
# Right after boot wifi and DNS attach a moment behind this script, so the
# lookup is retried every --network-interval seconds (default 1) for up to
# --network-wait seconds (default 20) until GitHub answers at all. A network
# that is already up answers the first request, so nothing is waited for.
#
# exit 0 installed, 3 not applicable, 4 manifest refused, 5 not published,
# 6 download or digest failed, 7 ABI or dependency check failed.
set -uo pipefail

head= root=. bin=rust/bin store= os= base=https://github.com/2020K9/carrotpilot/releases/download
log= bundle= manifest_file= network_wait=20 network_interval=1 from= list=0 limit=4
api=https://api.github.com/repos/2020K9/carrotpilot/releases
while [[ $# -gt 0 ]]; do
  case $1 in
    --head) head=$2; shift 2 ;;
    --from) from=$2; shift 2 ;;
    --root) root=$2; shift 2 ;;
    --bin) bin=$2; shift 2 ;;
    --store) store=$2; shift 2 ;;
    --os) os=$2; shift 2 ;;
    --base) base=$2; shift 2 ;;
    --log) log=$2; shift 2 ;;
    --bundle) bundle=$2; shift 2 ;;
    --manifest) manifest_file=$2; shift 2 ;;
    --network-wait) network_wait=$2; shift 2 ;;
    --network-interval) network_interval=$2; shift 2 ;;
    --list) list=1; shift ;;
    --limit) limit=$2; shift 2 ;;
    --api) api=$2; shift 2 ;;
    *) echo "unsupported option: $1" >&2; exit 2 ;;
  esac
done
# The release list for the device's choice screen. No checkout or store is
# needed; a failure to reach GitHub is exit 5 and prints nothing.
if (( list )); then
  [[ $limit =~ ^[0-9]+$ && $limit -ge 1 ]] || { echo 'invalid limit' >&2; exit 2; }
  command -v curl > /dev/null || exit 5
  work=$(mktemp -d "${TMPDIR:-/tmp}/prebuild-list.XXXXXXXX") || exit 5
  trap 'rm -rf -- "$work"' EXIT
  code=$(curl -sS -fL --connect-timeout 5 --max-time 20 -o "$work/releases.json" \
              -w '%{http_code}' "$api?per_page=50" 2>/dev/null) || code=${code:-000}
  [[ $code == 200 ]] || exit 5
  python3 - "$work/releases.json" "$os" "$limit" <<'PY'
import json
import sys

path, os_version, limit = sys.argv[1], sys.argv[2], int(sys.argv[3])
try:
    data = json.load(open(path, encoding='utf-8'))
except (OSError, ValueError):
    sys.exit(5)
if not isinstance(data, list):
    sys.exit(5)
rows = 0
for item in data:
    if not isinstance(item, dict) or item.get('draft'):
        continue
    tag = item.get('tag_name') or ''
    name = item.get('name') or ''
    if not tag.startswith('rust-prebuilt-'):
        continue
    short = tag[len('rust-prebuilt-'):]
    if len(short) != 12 or any(c not in '0123456789abcdef' for c in short):
        continue
    if os_version not in ('', 'host', 'unknown') and f'({os_version})' not in name:
        continue
    date = (item.get('published_at') or item.get('created_at') or '')[:10]
    print(f"{short}\t{date}\t{name.replace(chr(9), ' ')}")
    rows += 1
    if rows >= limit:
        break
PY
  exit $?
fi
[[ -n $head && -n $store ]] || { echo 'usage: device_prebuild.sh --head SHA --store DIR' >&2; exit 2; }
[[ ${#head} == 40 && $head != *[!0-9a-f]* ]] || { echo 'invalid commit' >&2; exit 2; }
if [[ -n $from && ! $from =~ ^[0-9a-f]{7,40}$ ]]; then
  echo 'invalid previous commit' >&2; exit 2
fi
[[ $network_wait =~ ^[0-9]+$ ]] || { echo 'invalid network wait' >&2; exit 2; }
[[ $network_interval =~ ^[0-9]+(\.[0-9]+)?$ ]] || { echo 'invalid network interval' >&2; exit 2; }
[[ $network_interval =~ ^0*(\.0+)?$ ]] && network_interval=1
cd "$root" || { echo 'no checkout' >&2; exit 2; }
mkdir -p "$store" || exit 3
[[ -n $log ]] || log=/dev/null

note() { printf '[%s] prebuild: %s\n' "$(date '+%F %T')" "$*" >> "$log"; }
say() { printf 'prebuild: %s\n' "$*"; note "$*"; }
refuse() { say "$2"; exit "$1"; }

started=$(cut -d. -f1 /proc/uptime)
elapsed() { echo $(($(cut -d. -f1 /proc/uptime) - ${started:-0})); }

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

# This commit first, then the last few ancestors whose difference to it does
# not touch any Rust binary build inputs: those cannot change a binary, so
# their set is this checkout's set.
candidates=("$head")
if [[ -n $from ]]; then
  candidates=("$from")
elif [[ -z $manifest_file ]]; then
  while IFS= read -r older; do
    [[ -n $older ]] || continue
    close=1
    while IFS= read -r path; do
      [[ -n $path ]] || continue
      case $path in
        # Signed Jetson host pins: the auto-pin commits touch only these two
        # data files and are pushed with [skip ci], so they never publish a
        # set of their own. Everything else under rust/crates/ changes a
        # binary.
        rust/crates/jetlink/data/host_release.json | rust/crates/jetlink/data/springbok_host_release.json)
          ;;
        rust/crates/* | rust/Cargo.toml | rust/Cargo.lock | rust/build.rs | rust/ci/* | device-inputs/*)
          close=; break ;;
        *) ;;
      esac
    done < <(git diff --name-only "$older" "$head" 2>/dev/null)
    [[ -n $close ]] && candidates+=("$older")
  done < <(git rev-list --max-count=30 "$head" 2>/dev/null | tail -n +2)
fi

version_ge() { [[ $(printf '%s\n%s\n' "$1" "$2" | sort -V | head -1) == "$2" ]]; }
device_glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')
libstdcxx=$(ls /usr/lib/aarch64-linux-gnu/libstdc++.so.6 /usr/lib/libstdc++.so.6 2>/dev/null | head -1)
device_cxx=
if [[ -n $libstdcxx ]]; then
  device_cxx=$(strings "$libstdcxx" 2>/dev/null | sed -n 's/^GLIBCXX_\([0-9.]*\)$/\1/p' |
               sort -V | tail -1)
fi

# Why the last candidate was refused, so the caller and the log can tell a
# missing release from a hash mismatch. The first specific reason is kept.
refuse_code=
mark() { [[ -n $refuse_code ]] || refuse_code=$1; }

# One commit's set: fetch, check, unpack, install. Returns 1 for "not usable,
# try the next", 2 for "this device cannot take any set".
try_commit() {
  local commit=$1 short=${1:0:12} tag=rust-prebuilt-${1:0:12}
  local manifest=$work/manifest-$short.json plan=$work/plan-$short
  mkdir -p "$plan" || return 2
  if [[ -n $manifest_file && $commit == "$head" ]]; then
    cp -- "$manifest_file" "$manifest" || return 2
  else
    # Boot starts this script before wifi and DNS have attached: curl then
    # fails at once with "Could not resolve host" (http_code 000). That is not
    # "no set published", so keep asking for up to $network_wait seconds,
    # $network_interval apart, until GitHub answers. A network that is already
    # up answers the first request and nothing is waited. 404 is the normal
    # answer for a commit that has no prebuild yet.
    local code wait_start=$SECONDS deadline waited wait_noted=
    deadline=$((wait_start + network_wait))
    while :; do
      code=$(curl -sS -fL --connect-timeout 5 --max-time 30 --speed-limit 200 --speed-time 20 \
                  -o "$manifest" -w '%{http_code}' "$base/$tag/$tag.json" 2>> "$log") ||
        code=${code:-000}
      [[ $code == 000 && $SECONDS -lt $deadline ]] || break
      if [[ -z $wait_noted ]]; then
        note "network is not up yet; waiting up to ${network_wait}s for the prebuild lookup"
        wait_noted=1
      fi
      sleep "$network_interval"
    done
    waited=$((SECONDS - wait_start))
    case $code in
      200) ;;
      404) note "no set published for $short"; mark 5; return 1 ;;
      000) note "GitHub is unreachable after ${waited}s wait"; mark 5; return 2 ;;
      *) note "GitHub answered $code for $short"; mark 5; return 1 ;;
    esac
  fi

  # The manifest is what a device reads before trusting the download: it must
  # describe this commit, this OS and this architecture only.
  if ! python3 - "$manifest" "$commit" "$os" "$plan" <<'PY' >> "$log" 2>&1
import json
import pathlib
import sys

manifest, head, os_version, plan = sys.argv[1:5]
data = json.loads(pathlib.Path(manifest).read_text())


def fail(reason):
  print('prebuild: ' + reason, file=sys.stderr)
  sys.exit(1)


if data.get('schema') != 1 or data.get('kind') != 'comma-rust-runtime':
  fail('unknown manifest format')
built_for = data.get('commit')
if not isinstance(built_for, str) or not built_for:
  fail('manifest names no commit')
if len(head) == 40:
  if built_for != head:
    fail('built for another commit')
elif not built_for.startswith(head):
  fail('built for another commit')
if data.get('arch') != 'aarch64':
  fail('built for another architecture')
device_os = os_version if os_version not in ('', 'host', 'unknown') else ''
if device_os and data.get('os') != device_os:
  fail(f"built for AGNOS {data.get('os')}, this is {device_os}")

files = data.get('files') or []
expected = set()
try:
  build = json.loads(pathlib.Path('rust/ci/runtime/build-args.json').read_text())
  for stage in build['stages']:
    args = stage['args']
    expected |= {args[i + 1] for i in range(0, len(args), 2) if args[i] == '--bin'}
except (OSError, ValueError, KeyError, IndexError):
  fail("cannot read this commit's build plan")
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
  if len(item.get('sha256') or '') != 64:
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
plan = pathlib.Path(plan)
(plan / 'files.tsv').write_text(''.join(
  f"{item['path']}\t{item['size']}\t{item['sha256']}\n" for item in files))
(plan / 'plan.env').write_text(''.join([
  f"OS={data.get('os', '')}\n",
  f"INSTALLED_BYTES={int(data.get('installed_bytes') or 0)}\n",
  f"GLIBC_MAX={abi.get('glibc_max', '')}\n",
  f"GLIBCXX_MAX={abi.get('glibcxx_max', '')}\n",
]))
PY
  then
    note "manifest for $short refused"
    mark 4
    return 1
  fi
  # shellcheck disable=SC1090
  source "$plan/plan.env" || return 1
  [[ -n ${OS:-} ]] || { note 'the manifest names no operating system'; mark 4; return 1; }

  # The binaries link against the rootfs: a newer library requirement than the
  # device has would fail at start, not at build, so it is refused here.
  if [[ -n ${GLIBC_MAX:-} && -n $device_glibc ]] && ! version_ge "$device_glibc" "$GLIBC_MAX"; then
    note "the $short set needs glibc $GLIBC_MAX, this rootfs has $device_glibc"
    mark 7
    return 1
  fi
  if [[ -n ${GLIBCXX_MAX:-} && -n $device_cxx ]] && ! version_ge "$device_cxx" "$GLIBCXX_MAX"; then
    note "the $short set needs libstdc++ $GLIBCXX_MAX, this rootfs has $device_cxx"
    mark 7
    return 1
  fi

  local key archive_name want_size want_sha candidate archive= tree=
  for key in tar.zst tar.gz; do
    read -r archive_name want_size want_sha < <(python3 - "$manifest" "$key" <<'PY'
import json
import sys
item = (json.load(open(sys.argv[1])).get('archives') or {}).get(sys.argv[2]) or {}
print(item.get('name', ''), item.get('size', ''), item.get('sha256', ''))
PY
)
    [[ -n $archive_name && -n $want_sha ]] || continue
    if [[ -n $bundle && $commit == "$head" ]]; then
      candidate=$bundle
    else
      candidate=$work/$archive_name
      # A set is about 220 MB. Below 1 MB/s it takes longer than compiling, so
      # the download gives up after 20 s of that and the local build runs.
      curl -sS -fL --connect-timeout 5 --max-time 420 --speed-limit 1000000 --speed-time 20 \
           -o "$candidate" "$base/$tag/$archive_name" 2>> "$log" || {
        note "the $key download of $short failed or was too slow"; mark 6; rm -f "$candidate"; continue; }
    fi
    # Room for the archive and the unpacked set before anything is written.
    local free_bin free_store
    free_bin=$(df -Pm "$bin" | awk 'NR == 2 {print $4}')
    free_store=$(df -Pm "$store" | awk 'NR == 2 {print $4}')
    if [[ -n $free_bin && $free_bin -lt $(( ${INSTALLED_BYTES:-0} / 1000000 + 50 )) ]] ||
       [[ -n $free_store && $free_store -lt $(( (${INSTALLED_BYTES:-0} + want_size) / 1000000 + 50 )) ]]; then
      note "not enough free space for the $short set (${free_bin} MB, ${free_store} MB)"
      mark 3
      return 1
    fi
    local got_size
    got_size=$(stat -c %s "$candidate" 2>/dev/null)
    [[ $got_size == "$want_size" ]] || { note "$key of $short is $got_size bytes, manifest says $want_size"; mark 6; continue; }
    [[ $(sha256sum "$candidate" | cut -d' ' -f1) == "$want_sha" ]] || { note "$key digest of $short mismatched"; mark 6; continue; }
    if [[ $key == tar.zst ]]; then
      command -v zstd > /dev/null || { note 'no zstd for the zst archive'; mark 6; continue; }
      zstd -t -q "$candidate" >> "$log" 2>&1 || { note "the zst archive of $short is corrupt"; mark 6; continue; }
    fi
    local tree_candidate=$work/tree-$short-$key
    mkdir -p "$tree_candidate" || return 2
    tar -x -f "$candidate" -C "$tree_candidate" >> "$log" 2>&1 || { note "$key of $short did not unpack"; mark 6; continue; }
    archive=$candidate
    tree=$tree_candidate
    say "downloaded $((got_size / 1000000)) MB ($key, set for $short) in $(elapsed)s"
    break
  done
  [[ -n $tree ]] || return 1

  local path size sha
  while IFS=$'\t' read -r path size sha; do
    [[ -f $tree/$path ]] || { note "missing from the archive: $path"; mark 4; return 1; }
    [[ $(stat -c %s "$tree/$path") == "$size" ]] || { note "wrong size: $path"; mark 4; return 1; }
    [[ $(sha256sum "$tree/$path" | cut -d' ' -f1) == "$sha" ]] || { note "wrong digest: $path"; mark 4; return 1; }
    [[ -x $tree/$path ]] || chmod 755 "$tree/$path"
  done < "$plan/files.tsv"

  # The device is the only place where every library exists, so this is the one
  # real dependency check: a binary that cannot resolve a library here would not
  # start, and compiling locally is the better answer.
  while IFS=$'\t' read -r path _; do
    if ldd "$tree/$path" 2>&1 | grep -Fq 'not found'; then
      note "unresolved library in ${path##*/}"
      mark 7
      return 1
    fi
  done < "$plan/files.tsv"

  # Nothing is written into rust/bin until every file has been verified.
  local name
  while IFS=$'\t' read -r path _; do
    name=${path##*/}
    mv -f "$tree/$path" "$bin/.$name.tmp" && mv -f "$bin/.$name.tmp" "$bin/$name" ||
      refuse 6 "could not install $name"
  done < "$plan/files.tsv"

  say "installed ${OS} runtime for $short in $(elapsed)s"
  return 0
}

for commit in "${candidates[@]}"; do
  try_commit "$commit"
  case $? in
    0) exit 0 ;;
    2) exit 5 ;;
    *) continue ;;
  esac
done
if [[ -n $from ]]; then
  say "no usable set for ${from:0:12}"
else
  say "no usable set for ${head:0:12}"
fi
exit "${refuse_code:-5}"
