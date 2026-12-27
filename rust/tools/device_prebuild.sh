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
#   bash rust/tools/device_prebuild.sh --head SHA --prefetch [--root .] ...
#   bash rust/tools/device_prebuild.sh --head SHA --from COMMIT [--root .] ...
#   bash rust/tools/device_prebuild.sh --list [--os VERSION] [--limit N] [--api URL]
#
# A release rust-prebuilt-<short> published by prebuild_arm64.sh carries one
# <binary>.zst per binary and a SHA-256 manifest (rust-prebuilt-<short>.json,
# with a plain manifest alongside). Only the binaries whose hash differs from
# the current rust/bin are downloaded; each is decompressed, checked against
# the manifest and moved into rust/bin after every file passed. --prefetch
# (called by the post-merge/post-checkout git hooks) stops after downloading
# into STORE/prebuilt/<commit>: rust/bin is not touched, so the boot choice
# window in device_build.sh still asks before installing and the prebuilt
# choice then installs from that cache at once.
#
# Older releases hold one whole-set archive (tar.zst/tar.gz) in their manifest
# archives field. Those still install through the original whole-bundle
# download path, including --from COMMIT selecting a previous bundle release.
#
# A set belongs to one commit, so a commit that has none is looked up among the
# last few ancestors whose difference to it is only docs, or only the signed
# Jetson pin files (host_release.json, springbok_host_release.json,
# noo-release.json; the first two are written by [skip ci] auto-pin commits,
# noo-release.json is synced to host_release.json by hand; they publish no set
# of their own; the older set runs with that commit's pin):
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

# unzstd_stream: decompress stdin to stdout. AGNOS 20.8 dropped the zstd
# program, so its Python environment's zstandard module is used instead.
unzstd_stream() {
  if command -v zstd > /dev/null; then
    zstd -dcq -T0
    return
  fi
  local python
  for python in /usr/local/venv/bin/python3 python3; do
    "$python" -I -c 'import zstandard' 2> /dev/null || continue
    "$python" -I -c '
import sys, zstandard
zstandard.ZstdDecompressor().copy_stream(sys.stdin.buffer, sys.stdout.buffer)
'
    return
  done
  echo 'Neither zstd nor the Python zstandard module is installed' >&2
  return 127
}
has_unzstd() {
  command -v zstd > /dev/null && return 0
  local python
  for python in /usr/local/venv/bin/python3 python3; do
    "$python" -I -c 'import zstandard' 2> /dev/null && return 0
  done
  return 1
}

head= root=. bin=rust/bin store= os=
base=${CARROT_PREBUILT_URL:-https://github.com/2020K9/carrotpilot/releases/download}
log= bundle= manifest_file= network_wait=20 network_interval=1 from= list=0 limit=4
api=https://api.github.com/repos/2020K9/carrotpilot/releases prefetch=0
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
    --prefetch) prefetch=1; shift ;;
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
if [[ -n $from && $prefetch == 1 ]]; then
  echo '--from cannot be combined with --prefetch' >&2; exit 2
fi
[[ $network_wait =~ ^[0-9]+$ ]] || { echo 'invalid network wait' >&2; exit 2; }
[[ $network_interval =~ ^[0-9]+(\.[0-9]+)?$ ]] || { echo 'invalid network interval' >&2; exit 2; }
[[ $network_interval =~ ^0*(\.0+)?$ ]] && network_interval=1
planner=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/device_build_plan.py
cd "$root" || { echo 'no checkout' >&2; exit 2; }
mkdir -p "$store" || exit 3
[[ -n $log ]] || log=/dev/null

note() { printf '[%s] prebuild: %s\n' "$(date '+%F %T')" "$*" >> "$log"; }
say() { printf 'prebuild: %s\n' "$*"; note "$*"; }
refuse() { say "$2"; exit "$1"; }
digest() { sha256sum "$1" 2>/dev/null | cut -d' ' -f1; }

started=$(cut -d. -f1 /proc/uptime)
elapsed() { echo $(($(cut -d. -f1 /proc/uptime) - ${started:-0})); }
# Centiseconds of uptime: sub-second wait timing without GNU date or bash 5.
now_cs() { awk '{printf "%d\n", int($1 * 100 + 0.5)}' /proc/uptime 2>/dev/null || echo 0; }

# Only a checkout that matches the commit, with the unpacked runtime files the
# download writes into, can take a prebuilt set. A dirty rust tree means the
# comma is running something no release was built from.
[[ -d $bin && ! -L $bin ]] || refuse 3 'no runtime directory to install into'
[[ -f $bin/.assets ]] || refuse 3 'runtime files are not unpacked yet'
if [[ ${CARROT_PREBUILT_IGNORE_LOCAL:-0} != 1 ]]; then
  git diff --quiet HEAD -- . ':(exclude)docs/**' ':(exclude)*.onnx' \
    ':(exclude)openpilot/selfdrive/carrot/web/assets/alert_camera.svg' \
    ':(exclude)openpilot/selfdrive/carrot/web/assets/alert_police.svg' ||
    refuse 3 'the checkout has local changes'
fi
[[ $(git rev-parse HEAD 2>/dev/null) == "$head" ]] || refuse 3 'the checkout moved'

for tool in sha256sum python3 tar; do
  command -v "$tool" > /dev/null || refuse 3 "no $tool on this device"
done
[[ -n $bundle ]] || command -v curl > /dev/null || refuse 3 'no curl on this device'

work=$(mktemp -d "$store/prebuild.XXXXXXXX") || exit 3
trap 'rm -rf -- "$work"' EXIT

# Per-commit download cache (STORE/prebuilt/<commit>). The git hooks prefetch
# into it; install moves the changed binaries from it into rust/bin. One lock
# keeps a hook prefetch and a boot install from writing the same cache at once
# (fd 9; flock from util-linux is present on the comma, tests use it too).
acquire_cache_lock() {
  mkdir -p "$store/prebuilt" || return 1
  command -v flock > /dev/null 2>&1 || return 0
  exec 9> "$store/prebuilt/.lock" || return 1
  flock -w 1800 9 || return 1
}
release_cache_lock() { exec 9>&- 2>/dev/null || true; }

# This commit first, then the last few ancestors whose difference to it does
# not touch any Rust binary build inputs: those cannot change a binary, so
# their set is this checkout's set. The signed Jetson pins (host_release.json,
# springbok_host_release.json, noo-release.json) are embedded in jetlinkd-rs,
# but their [skip ci] commits publish no set of their own, so a set built
# before the pin change is reused and verified against that commit's pins
# (see pins_match).
compatible() {
  git diff --quiet --no-renames "$1" "$head" -- . ':(exclude)docs/**' \
    ':(exclude)rust/crates/jetlink/data/host_release.json' \
    ':(exclude)rust/crates/jetlink/data/springbok_host_release.json' \
    ':(exclude)rust/crates/jetlink/data/noo-release.json'
}
candidates=("$head")
if [[ -n $from ]]; then
  compatible "$from" || refuse 5 'previous build inputs differ or cannot be verified'
  candidates=("$from")
elif [[ -z $manifest_file ]]; then
  while IFS= read -r older; do
    compatible "$older" && candidates+=("$older")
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
# Set once a lookup found GitHub unreachable: later candidates (for example a
# compatible ancestor whose set the git hook already prefetched) must still be
# tried, but without another network wait.
network_down=0

# fetch_binaries COMMIT SHORT PLAN MANIFEST
# Download only the binaries whose manifest hash differs from rust/bin into
# STORE/prebuilt/COMMIT, verifying every .zst after decompression. Returns 0
# when the cache is complete (also when nothing differs), 1 for "not usable,
# try the next commit", 2 for "this device cannot take any set".
fetch_binaries() {
  local commit=$1 short=$2 plan=$3 manifest=$4
  local tag=rust-prebuilt-$short cache=$store/prebuilt/$commit
  local path size sha name old total=0 bytes=0
  declare -A want_sha=() want_size=()
  acquire_cache_lock || { note 'prebuild cache is busy'; mark 6; return 2; }
  # Only this commit's cache is useful: a comma asks for its own commit.
  for old in "$store"/prebuilt/*; do
    [[ -d $old && $old != "$cache" ]] && rm -rf -- "$old"
  done
  mkdir -p "$cache" || { release_cache_lock; mark 3; return 2; }
  # A cache the prefetch hook (or an interrupted run) already completed stays
  # valid for the same manifest; check it before downloading anything.
  if [[ -f $cache/.complete ]]; then
    local valid=1
    while IFS=$'\t' read -r path size sha; do
      name=${path##*/}
      if [[ -f $cache/$name ]]; then
        [[ $(digest "$cache/$name") == "$sha" ]] || { valid=0; break; }
      elif [[ -f $bin/$name && $(digest "$bin/$name") == "$sha" ]]; then
        :
      else
        valid=0; break
      fi
    done < "$plan/files.tsv"
    if (( valid )); then
      say "prebuild cache for $short is already complete"
      release_cache_lock
      return 0
    fi
    rm -rf -- "$cache"
    mkdir -p "$cache" || { release_cache_lock; mark 3; return 2; }
  fi
  local need=() count=0
  while IFS=$'\t' read -r path size sha; do
    name=${path##*/}
    want_sha[$name]=$sha
    want_size[$name]=$size
    [[ -f $bin/$name && $(digest "$bin/$name") == "$sha" ]] && continue
    [[ -f $cache/$name && $(digest "$cache/$name") == "$sha" ]] && continue
    need+=("$name")
    bytes=$((bytes + size))
  done < "$plan/files.tsv"
  total=${#need[@]}
  local all=$(( $(wc -l < "$plan/files.tsv") ))
  if (( total == 0 )); then
    cp -- "$manifest" "$cache/manifest.json" || { release_cache_lock; return 2; }
    touch "$cache/.complete"
    say "all $all binaries already match $short; nothing to download"
    release_cache_lock
    return 0
  fi
  # Room for the unpacked binaries before anything is written.
  local free_store
  free_store=$(df -Pm "$store" | awk 'NR == 2 {print $4}')
  if [[ -n $free_store && $free_store -lt $(( bytes / 1000000 + 100 )) ]]; then
    note "not enough free space in the store for the $short binaries (${free_store} MB)"
    release_cache_lock
    mark 3
    return 1
  fi
  has_unzstd || { note 'neither zstd nor Python zstandard for the .zst binaries'; release_cache_lock; mark 6; return 1; }
  say "prebuilt runtime: $total of $all binaries to download ($((bytes / 1000000)) MB unpacked)"
  for name in "${need[@]}"; do
    count=$((count + 1))
    say "downloading $count/$total $name"
    local out=$cache/.$name.tmp
    if ! curl -fsSL --retry 2 --connect-timeout 10 --max-time 600 \
         --speed-limit 50000 --speed-time 30 "$base/$tag/$name.zst" 2>> "$log" |
         unzstd_stream > "$out"; then
      note "download or decompression of $name failed"
      rm -f -- "$out"
      release_cache_lock
      mark 6
      return 1
    fi
    if [[ $(stat -c %s "$out" 2>/dev/null) != "${want_size[$name]}" ||
          $(digest "$out") != "${want_sha[$name]}" ]]; then
      note "verification failed for $name"
      rm -f -- "$out"
      release_cache_lock
      mark 6
      return 1
    fi
    chmod 755 "$out" && mv -f -- "$out" "$cache/$name" ||
      { release_cache_lock; return 2; }
  done
  cp -- "$manifest" "$cache/manifest.json" || { release_cache_lock; return 2; }
  touch "$cache/.complete"
  say "downloaded $total binaries ($((bytes / 1000000)) MB unpacked) for $short"
  release_cache_lock
  return 0
}

# install_binaries COMMIT SHORT PLAN
# Verify the cached set against the manifest, check the embedded Jetson host
# pins and the libraries, then move the changed binaries into rust/bin.
install_binaries() {
  local commit=$1 short=$2 plan=$3
  local cache=$store/prebuilt/$commit
  local path size sha name candidate moved=0 bytes=0
  acquire_cache_lock || { note 'prebuild cache is busy'; mark 6; return 2; }
  if [[ ! -f $cache/.complete ]]; then
    note "no completed cache for $short"
    release_cache_lock
    return 1
  fi
  # Everything is checked before rust/bin changes: a cached copy or the
  # binary already in rust/bin must carry the manifest's sum.
  while IFS=$'\t' read -r path size sha; do
    name=${path##*/}
    if [[ -f $cache/$name ]]; then
      if [[ $(digest "$cache/$name") != "$sha" ]]; then
        note "cached $name failed digest verification"
        rm -f -- "$cache/.complete"
        release_cache_lock
        mark 6
        return 1
      fi
    elif [[ -f $bin/$name && $(digest "$bin/$name") == "$sha" ]]; then
      :
    else
      note "missing verified copy of $name"
      release_cache_lock
      mark 6
      return 1
    fi
  done < "$plan/files.tsv"

  # jetlinkd embeds both signed Jetson host manifests; check the binary that
  # will be in rust/bin after this install.
  mkdir -p "$work/pincheck" || { release_cache_lock; return 2; }
  if [[ -f $cache/jetlinkd-rs ]]; then
    cp -f -- "$cache/jetlinkd-rs" "$work/pincheck/jetlinkd-rs" || { release_cache_lock; return 2; }
  else
    cp -f -- "$bin/jetlinkd-rs" "$work/pincheck/jetlinkd-rs" || { release_cache_lock; return 2; }
  fi
  if ! python3 -I "$planner" pins "$work/pincheck" "$commit"; then
    note 'embedded Jetson host pin mismatch'
    release_cache_lock
    mark 4
    return 1
  fi

  # The device is the only place where every library exists, so this is the
  # one real dependency check: a binary that cannot resolve a library here
  # would not start, and compiling locally is the better answer.
  while IFS=$'\t' read -r path size sha; do
    name=${path##*/}
    if [[ -f $cache/$name ]]; then candidate=$cache/$name; else candidate=$bin/$name; fi
    if ldd "$candidate" 2>&1 | grep -Fq 'not found'; then
      note "unresolved library in $name"
      release_cache_lock
      mark 7
      return 1
    fi
  done < "$plan/files.tsv"

  # Nothing is written into rust/bin until every file has been verified.
  while IFS=$'\t' read -r path size sha; do
    name=${path##*/}
    [[ -f $cache/$name ]] || continue
    mv -f -- "$cache/$name" "$bin/.$name.tmp" && mv -f -- "$bin/.$name.tmp" "$bin/$name" ||
      { release_cache_lock; refuse 6 "could not install $name"; }
    moved=$((moved + 1))
    bytes=$((bytes + size))
  done < "$plan/files.tsv"
  rm -rf -- "$cache"
  release_cache_lock
  if (( moved )); then
    say "installed $short runtime: replaced $moved changed binaries ($((bytes / 1000000)) MB) in $(elapsed)s"
  else
    say "installed $short runtime: all binaries already current in $(elapsed)s"
  fi
  return 0
}

# install_bundle COMMIT SHORT PLAN MANIFEST
# The original whole-set download for releases that publish one tar.zst or
# tar.gz archive in the manifest's archives field (older releases and the
# --from previous prebuild choice when that release was a bundle).
install_bundle() {
  local commit=$1 short=$2 plan=$3 manifest=$4
  local tag=rust-prebuilt-$short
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
    [[ $(digest "$candidate") == "$want_sha" ]] || { note "$key digest of $short mismatched"; mark 6; continue; }
    if [[ $key == tar.zst ]]; then
      has_unzstd || { note 'neither zstd nor Python zstandard for the zst archive'; mark 6; continue; }
      unzstd_stream < "$candidate" > /dev/null 2>> "$log" || { note "the zst archive of $short is corrupt"; mark 6; continue; }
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
    [[ $(digest "$tree/$path") == "$sha" ]] || { note "wrong digest: $path"; mark 4; return 1; }
    [[ -x $tree/$path ]] || chmod 755 "$tree/$path"
  done < "$plan/files.tsv"

  if ! python3 -I "$planner" pins "$tree/rust/bin" "$commit"; then
    note "embedded Jetson host pin mismatch"
    mark 4
    return 1
  fi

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

# One commit's set: fetch, check, unpack, install. Returns 1 for "not usable,
# try the next", 2 for "this device cannot take any set".
try_commit() {
  local commit=$1 short=${1:0:12} tag=rust-prebuilt-${1:0:12}
  local manifest=$work/manifest-$short.json plan=$work/plan-$short
  local cache=$store/prebuilt/$commit
  mkdir -p "$plan" || return 2
  if [[ -n $manifest_file && $commit == "$head" ]]; then
    cp -- "$manifest_file" "$manifest" || return 2
  elif [[ -z $manifest_file && -f $cache/.complete && -f $cache/manifest.json ]]; then
    # The git hook prefetched this commit: its cached manifest and binaries
    # let the boot build install without waiting on the network at all.
    cp -- "$cache/manifest.json" "$manifest" || return 2
    note "using the prefetched manifest for $short"
  elif (( network_down )); then
    # An earlier candidate already found GitHub unreachable; only cached sets
    # can still work, and this one has none.
    note "GitHub is unreachable and $short has no cached set"
    mark 5
    return 1
  else
    # Boot starts this script before wifi and DNS have attached: curl then
    # fails at once with "Could not resolve host" (http_code 000). That is not
    # "no set published", so keep asking for up to $network_wait seconds,
    # $network_interval apart, until GitHub answers. A network that is already
    # up answers the first request and nothing is waited. 404 is the normal
    # answer for a commit that has no prebuild yet.
    local code wait_start deadline waited wait_noted=
    local wait_seconds=$network_wait
    (( network_down )) && wait_seconds=0
    wait_start=$(now_cs)
    deadline=$((wait_start + wait_seconds * 100))
    while :; do
      code=$(curl -sS -fL --connect-timeout 5 --max-time 30 --speed-limit 200 --speed-time 20 \
                  -o "$manifest" -w '%{http_code}' "$base/$tag/$tag.json" 2>> "$log") ||
        code=${code:-000}
      [[ $code == 000 ]] || break
      (( $(now_cs) < deadline )) || break
      if [[ -z $wait_noted ]]; then
        note "network is not up yet; waiting up to ${network_wait}s for the prebuild lookup"
        wait_noted=1
      fi
      sleep "$network_interval"
    done
    waited=$(( ($(now_cs) - wait_start) / 100 ))
    case $code in
      200) ;;
      404) note "no set published for $short"; mark 5; return 1 ;;
      000) note "GitHub is unreachable after ${waited}s wait"; network_down=1; mark 5; return 1 ;;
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
has_archive = False
for key in ('tar.zst', 'tar.gz'):
  item = archives.get(key)
  if not item:
    continue
  has_archive = True
  if not isinstance(item.get('size'), int) or len(item.get('sha256') or '') != 64:
    fail('bad archive entry ' + key)
# New releases publish one .zst per binary and no archive; older releases
# carry a whole-set archive in archives and install through the bundle path.
layout = 'bundle' if has_archive else 'per-binary'
if layout == 'per-binary' and data.get('package') not in (None, '', 'per-binary'):
  fail('unknown package layout')

abi = data.get('abi') or {}
plan = pathlib.Path(plan)
(plan / 'files.tsv').write_text(''.join(
  f"{item['path']}\t{item['size']}\t{item['sha256']}\n" for item in files))
(plan / 'mode').write_text(layout + '\n')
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

  local layout
  layout=$(<"$plan/mode")
  if (( prefetch )); then
    if [[ $layout != per-binary ]]; then
      note "$short is a whole-set release; nothing to prefetch"
      mark 5
      return 1
    fi
    fetch_binaries "$commit" "$short" "$plan" "$manifest"
    case $? in 0) return 0 ;; 2) return 2 ;; *) return 1 ;; esac
  fi
  if [[ $layout == bundle ]]; then
    install_bundle "$commit" "$short" "$plan" "$manifest"
    return $?
  fi
  fetch_binaries "$commit" "$short" "$plan" "$manifest"
  case $? in
    0) ;;
    2) return 2 ;;
    *) return 1 ;;
  esac
  install_binaries "$commit" "$short" "$plan"
  return $?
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
elif (( prefetch )); then
  say "no prefetched set for ${head:0:12}"
else
  say "no usable set for ${head:0:12}"
fi
exit "${refuse_code:-5}"
