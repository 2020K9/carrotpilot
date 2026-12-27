#!/usr/bin/env bash
# Local checks for rust/tools/device_prebuild.sh: a fake checkout, a fake
# manifest and a fake bundle, and a loopback release host on 127.0.0.1, without
# a real network or a comma. The real names, count and order come from
# rust/ci/runtime/build-args.json.
#
#   bash rust/tools/tests/test_device_prebuild.sh
set -uo pipefail
here=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
target=${1:-$here/device_prebuild.sh}
python3 - "$here/../ci/runtime/build-args.json" > /tmp/prebuild-names.txt <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
names = [s['args'][i + 1] for s in data['stages'] for i in range(0, len(s['args']), 2) if s['args'][i] == '--bin']
runtime = [n for n in names if n != 'openpilot-runtime-install']
print('\n'.join(runtime))
PY
readarray -t names < /tmp/prebuild-names.txt
[[ ${#names[@]} == 88 ]] || { echo "expected 88 names, got ${#names[@]}"; exit 1; }

pass=0 fail=0
check() { # name expected actual
  if [[ $2 == "$3" ]]; then pass=$((pass + 1)); else fail=$((fail + 1)); echo "FAIL $1: expected $2 got $3"; fi
}

make_repo() { # dir
  local dir=$1
  rm -rf "$dir" && mkdir -p "$dir/rust/bin/lib" "$dir/rust/ci/runtime" || return 1
  git -C "$dir" init -q
  mkdir -p "$dir/rust/crates/jetlink/data"
  for pin in host_release springbok_host_release noo-release; do
    echo "manifest-$pin-end" > "$dir/rust/crates/jetlink/data/$pin.json"
  done
  : > "$dir/rust/bin/.assets"
  mkdir -p "$dir/rust/ci/runtime"
  cp "$here/../ci/runtime/build-args.json" "$dir/rust/ci/runtime/build-args.json"
  git -C "$dir" -c user.name=t -c user.email=t@t config user.name t
  git -C "$dir" config user.email t@t
  printf 'marker\n' > "$dir/rust/tools-placeholder" 2>/dev/null || { mkdir -p "$dir/rust"; printf 'marker\n' > "$dir/rust/tools-placeholder"; }
  git -C "$dir" add -A >/dev/null
  git -C "$dir" commit -qm base
}

make_bundle() { # repo dir bundle manifest os
  local repo=$1 bundle=$2 manifest=$3 os=$4
  : > "$repo/rust/bin/.assets"
  local stage=$repo/.stage
  rm -rf "$stage" && mkdir -p "$stage/rust/bin"
  local name
  for name in "${names[@]}"; do
    printf '#!/bin/sh\necho %s-v2\n' "$name" > "$stage/rust/bin/$name"
    chmod 755 "$stage/rust/bin/$name"
  done
  if [[ -z ${omit_pins:-} ]]; then
    cat "$repo"/rust/crates/jetlink/data/*.json >> "$stage/rust/bin/jetlinkd-rs"
  fi
  tar -C "$stage" -czf "$bundle" $(cd "$stage" && ls rust/bin/*) || return 1
  python3 - "$stage" "$bundle" "$manifest" "$os" "$(git -C "$repo" rev-parse HEAD)" <<'PY'
import hashlib, json, pathlib, sys
stage, bundle, manifest, os_version, head = sys.argv[1:6]
stage = pathlib.Path(stage)
def sha(path):
  return hashlib.sha256(path.read_bytes()).hexdigest()
files = []
for path in sorted((stage / 'rust/bin').iterdir()):
  files.append({'path': 'rust/bin/' + path.name, 'size': path.stat().st_size,
                'sha256': sha(path), 'mode': '755'})
archive = pathlib.Path(bundle)
data = {'schema': 1, 'kind': 'comma-rust-runtime', 'commit': head, 'short': head[:12],
        'os': os_version, 'arch': 'aarch64',
        'abi': {'glibc_max': '2.17', 'glibcxx_max': '3.4.1', 'cxxabi_max': '1.3'},
        'counts': {'binaries': len(files)}, 'installed_bytes': sum(f['size'] for f in files),
        'files': files,
        'archives': {'tar.gz': {'name': archive.name, 'size': archive.stat().st_size,
                                'sha256': sha(archive)}}}
pathlib.Path(manifest).write_text(json.dumps(data, indent=2))
PY
}

run() { # repo args...
  local repo=$1; shift
  PATH="$work/mock:$PATH" bash "$target" --root "$repo" --bin "$repo/rust/bin" --store "$repo/.store" "$@"
  echo "exit=$?"
}

now_ms() { python3 -c 'import time; print(int(time.monotonic() * 1000))'; }

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(('127.0.0.1', 0))
print(s.getsockname()[1])
s.close()
PY
}

server_pids=()
kill_servers() {
  local pid
  for pid in "${server_pids[@]}"; do kill "$pid" 2>/dev/null; done
  wait 2>/dev/null
}

# A local release host. With a delay it is a wifi link that attaches after the
# script has already started asking, as right after boot.
serve() { # root port delay_seconds
  python3 - "$1" "$2" "$3" <<'PY' &
import functools, http.server, sys, time
root, port, delay = sys.argv[1], int(sys.argv[2]), float(sys.argv[3])
time.sleep(delay)


class Quiet(http.server.SimpleHTTPRequestHandler):
  def log_message(self, *args):
    pass


http.server.ThreadingHTTPServer.allow_reuse_address = True
handler = functools.partial(Quiet, directory=root)
with http.server.ThreadingHTTPServer(('127.0.0.1', port), handler) as srv:
  srv.serve_forever()
PY
  server_pids+=("$!")
}

publish() { # repo servedir
  local repo=$1 servedir=$2 head short
  head=$(git -C "$repo" rev-parse HEAD)
  short=${head:0:12}
  make_bundle "$repo" "$work/$short-bundle.tar.gz" "$work/$short.json" 19.8-carrot-bt1 || return 1
  mkdir -p "$servedir/rust-prebuilt-$short" &&
    cp "$work/$short.json" "$servedir/rust-prebuilt-$short/rust-prebuilt-$short.json" &&
    cp "$work/$short-bundle.tar.gz" "$servedir/rust-prebuilt-$short/"
}

# A per-binary release like prebuild_arm64.sh publishes: one <name>.zst per
# binary, the JSON manifest (no archives) and the plain manifest. The test's
# mock zstd decodes these gzip streams, so no zstd tool is needed here.
publish_bins() { # repo servedir [os]
  local repo=$1 servedir=$2 os_version=${3:-19.8-carrot-bt1}
  local head short tagdir stage name
  head=$(git -C "$repo" rev-parse HEAD)
  short=${head:0:12}
  tagdir=$servedir/rust-prebuilt-$short
  stage=$work/bins-$short-$$
  rm -rf "$stage" "$tagdir" && mkdir -p "$stage/rust/bin" "$tagdir" || return 1
  for name in "${names[@]}"; do
    printf '#!/bin/sh\necho %s-v3\n' "$name" > "$stage/rust/bin/$name"
    chmod 755 "$stage/rust/bin/$name"
  done
  if [[ -z ${omit_pins:-} ]]; then
    cat "$repo"/rust/crates/jetlink/data/*.json >> "$stage/rust/bin/jetlinkd-rs"
  fi
  for name in "${names[@]}"; do
    gzip -9 -n -c "$stage/rust/bin/$name" > "$tagdir/$name.zst" || return 1
  done
  python3 - "$stage" "$tagdir" "$head" "$short" "$os_version" <<'PY'
import hashlib, json, pathlib, sys
stage, tagdir, head, short, os_version = sys.argv[1:6]
stage = pathlib.Path(stage)
tagdir = pathlib.Path(tagdir)
def sha(path):
  return hashlib.sha256(path.read_bytes()).hexdigest()
files = []
for path in sorted((stage / 'rust/bin').iterdir()):
  files.append({'path': 'rust/bin/' + path.name, 'size': path.stat().st_size,
                'sha256': sha(path), 'mode': '755',
                'zst_size': (tagdir / (path.name + '.zst')).stat().st_size})
data = {'schema': 1, 'kind': 'comma-rust-runtime', 'package': 'per-binary',
        'commit': head, 'short': short, 'os': os_version, 'arch': 'aarch64',
        'abi': {'glibc_max': '2.17', 'glibcxx_max': '3.4.1', 'cxxabi_max': '1.3'},
        'counts': {'binaries': len(files)}, 'installed_bytes': sum(f['size'] for f in files),
        'files': files, 'archives': {}}
(tagdir / ('rust-prebuilt-%s.json' % short)).write_text(json.dumps(data, indent=2))
(tagdir / 'manifest').write_text('commit ' + head + '\n' + ''.join(
  '%s %d %s\n' % (f['sha256'], f['size'], pathlib.Path(f['path']).name) for f in files))
PY
}

work=$(mktemp -d) || exit 1
trap 'kill_servers; rm -rf "$work"' EXIT
mkdir -p "$work/mock"
cat > "$work/mock/zstd" <<'SH'
#!/usr/bin/env bash
for arg in "$@"; do
  case $arg in
    -dcq) exec gzip -dc ;;
    -t) exec gzip -t ;;
  esac
done
echo "mock zstd: unsupported $*" >&2
exit 1
SH
chmod 755 "$work/mock/zstd"

# 1. A matching bundle installs and replaces the old binaries.
make_repo "$work/ok"
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/ok/rust/bin/$name"; done
chmod 755 "$work/ok"/rust/bin/*
make_bundle "$work/ok" "$work/ok-bundle.tar.gz" "$work/ok.json" 19.8-carrot-bt1
head=$(git -C "$work/ok" rev-parse HEAD)
out=$(run "$work/ok" --head "$head" --os 19.8-carrot-bt1 --bundle "$work/ok-bundle.tar.gz" \
      --manifest "$work/ok.json")
check 'install' 0 "${out##*exit=}"
[[ $("$work/ok/rust/bin/${names[0]}" 2>/dev/null) == *-v2* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL install: binary was not replaced'; }
check 'install log' 1 "$(grep -c 'installed 19.8-carrot-bt1 runtime' <<<"$out")"

# 2. Another commit is refused, and nothing is written.
make_repo "$work/other"
head=$(git -C "$work/other" rev-parse HEAD)
out=$(run "$work/other" --head 0000000000000000000000000000000000000000 --os 19.8-carrot-bt1 \
      --bundle "$work/ok-bundle.tar.gz" --manifest "$work/ok.json")
check 'wrong commit' 3 "${out##*exit=}"

# 3. Another OS is refused.
out=$(run "$work/ok" --head "$(git -C "$work/ok" rev-parse HEAD)" --os 20.8-carrot-k9 \
      --bundle "$work/ok-bundle.tar.gz" --manifest "$work/ok.json")
check 'wrong os' 4 "${out##*exit=}"

# 4. A corrupt archive is refused.
cp "$work/ok-bundle.tar.gz" "$work/bad.tar.gz" && printf 'x' >> "$work/bad.tar.gz"
out=$(run "$work/ok" --head "$(git -C "$work/ok" rev-parse HEAD)" --os 19.8-carrot-bt1 \
      --bundle "$work/bad.tar.gz" --manifest "$work/ok.json")
check 'corrupt archive' 6 "${out##*exit=}"

# 5. A manifest with a wrong file digest is refused, not installed.
make_bundle "$work/ok" "$work/ok-bundle.tar.gz" "$work/ok2.json" 19.8-carrot-bt1
python3 - "$work/ok2.json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
data['files'][0]['sha256'] = '0' * 64
json.dump(data, open(sys.argv[1], 'w'))
PY
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/ok/rust/bin/$name"; done
chmod 755 "$work/ok"/rust/bin/*
out=$(run "$work/ok" --head "$(git -C "$work/ok" rev-parse HEAD)" --os 19.8-carrot-bt1 \
      --bundle "$work/ok-bundle.tar.gz" --manifest "$work/ok2.json")
check 'wrong digest' 4 "${out##*exit=}"
[[ $("$work/ok/rust/bin/${names[0]}") == *-old* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL wrong digest: a binary was replaced anyway'; }

# 6. A missing release (unreachable base) falls back at once when no wait is asked.
out=$(run "$work/ok" --head "$(git -C "$work/ok" rev-parse HEAD)" --os 19.8-carrot-bt1 \
      --base "https://127.0.0.1:9/nowhere" --network-wait 0 2>/dev/null)
check 'offline' 5 "${out##*exit=}"

# 7. A dirty rust tree is left alone.
printf 'local\n' > "$work/ok/rust/local.txt" && git -C "$work/ok" add -A >/dev/null 2>&1 &&
  git -C "$work/ok" -c user.name=t -c user.email=t@t commit -qm local
printf 'edit\n' >> "$work/ok/rust/local.txt"
out=$(run "$work/ok" --head "$(git -C "$work/ok" rev-parse HEAD)" --os 19.8-carrot-bt1 \
      --bundle "$work/ok-bundle.tar.gz" --manifest "$work/ok.json")
check 'dirty tree' 3 "${out##*exit=}"

# 8. A network that is already up answers the first request: nothing is waited.
make_repo "$work/net"
publish "$work/net" "$work/srv"
port=$(free_port)
serve "$work/srv" "$port" 0
sleep 1
head=$(git -C "$work/net" rev-parse HEAD)
t0=$(now_ms)
out=$(run "$work/net" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 10 --network-interval 0.2 --log "$work/net.log" 2>/dev/null)
dt=$(($(now_ms) - t0))
check 'network up installs' 0 "${out##*exit=}"
# The no-wait condition is checked in the log below; this bound only catches
# an actual 10 s wait. Keep it loose so slow ARM64 runners do not flake.
if [[ $dt -lt 3000 ]]; then pass=$((pass+1)); else
  fail=$((fail+1)); echo "FAIL network up: waited ${dt} ms with the network already up"; fi
check 'network up does not wait' 0 "$(grep -c 'waiting' "$work/net.log" 2>/dev/null)"

# 9. A network that attaches a moment after the start is waited for and then used.
make_repo "$work/late"
publish "$work/late" "$work/srv-late"
port=$(free_port)
serve "$work/srv-late" "$port" 0.8
head=$(git -C "$work/late" rev-parse HEAD)
t0=$(now_ms)
out=$(run "$work/late" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 12 --network-interval 0.2 --log "$work/late.log" 2>/dev/null)
dt=$(($(now_ms) - t0))
check 'late network installs' 0 "${out##*exit=}"
check 'late network waits for it' 1 "$(grep -c 'waiting up to 12s' "$work/late.log" 2>/dev/null)"
[[ -x $work/late/rust/bin/${names[0]} ]] && grep -q -- '-v2' "$work/late/rust/bin/${names[0]}" &&
  pass=$((pass+1)) || { fail=$((fail+1)); echo 'FAIL late network: bundle was not installed'; }

# 10. DNS/network that never comes up ends the wait and falls back.
t0=$(now_ms)
out=$(run "$work/net" --head "$(git -C "$work/net" rev-parse HEAD)" --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:9/nowhere" --network-wait 2 --network-interval 0.25 \
      --log "$work/down.log" 2>/dev/null)
dt=$(($(now_ms) - t0))
check 'network timeout falls back' 5 "${out##*exit=}"
if [[ $dt -ge 1500 && $dt -lt 5000 ]]; then pass=$((pass+1)); else
  fail=$((fail+1)); echo "FAIL network timeout: gave up after ${dt} ms with a 2 s wait"; fi
check 'network timeout waits first' 1 "$(grep -c 'waiting up to 2s' "$work/down.log" 2>/dev/null)"
check 'network timeout logged' 1 "$(grep -c 'unreachable after' "$work/down.log" 2>/dev/null)"

# 11. A matching manifest digest cannot compensate for a stale embedded pin.
make_repo "$work/pin"
omit_pins=1 make_bundle "$work/pin" "$work/stale.tar.gz" "$work/stale.json" 19.8-carrot-bt1
out=$(run "$work/pin" --head "$(git -C "$work/pin" rev-parse HEAD)" --os 19.8-carrot-bt1 \
      --bundle "$work/stale.tar.gz" --manifest "$work/stale.json")
check 'wrong embedded pins' 4 "${out##*exit=}"

for path in rust/crates/jetlink/data/{host_release,springbok_host_release,noo-release}.json \
            openpilot/cereal/log.capnp rust/vendor/a.rs rust/tools/prebuild_arm64.sh rust/crates/a/build.rs docs/readme.md; do
  repo="$work/test-${path##*/}"
  make_repo "$repo"
  publish "$repo" "$repo-server"
  port=$(free_port)
  serve "$repo-server" "$port" 0
  sleep 0.3
  mkdir -p "$repo/$(dirname "$path")"
  echo changed >> "$repo/$path"
  git -C "$repo" add "$path" && git -C "$repo" commit -qm change
  head=$(git -C "$repo" rev-parse HEAD)
  out=$(run "$repo" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
        --network-wait 2 --network-interval 0.2 --log "$repo.log" 2>/dev/null)
  expected=5
  # Docs and the [skip ci] signed Jetson pin files cannot change a binary, so
  # the parent's set is still this checkout's set (the pins are checked against
  # the commit the set was built for).
  [[ $path == docs/* || $path == rust/crates/jetlink/data/* ]] && expected=0
  check "$path ancestor" "$expected" "${out##*exit=}"
done

# 11b. A [skip ci] pin commit has no release of its own: the per-binary set of
# the parent commit is installed even though the checkout now carries newer
# pins, because the embedded pins are checked against the parent commit.
make_repo "$work/skipci"
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/skipci/rust/bin/$name"; done
chmod 755 "$work/skipci"/rust/bin/*
publish_bins "$work/skipci" "$work/skipci-srv"
skip_parent=$(git -C "$work/skipci" rev-parse HEAD)
port=$(free_port)
serve "$work/skipci-srv" "$port" 0
sleep 0.3
for pin in host_release springbok_host_release noo-release; do
  echo "parent-2-$pin" >> "$work/skipci/rust/crates/jetlink/data/$pin.json"
done
git -C "$work/skipci" add rust/crates/jetlink/data >/dev/null
git -C "$work/skipci" -c user.name=t -c user.email=t@t commit -qm 'auto-pin jetson host [skip ci]'
skip_head=$(git -C "$work/skipci" rev-parse HEAD)
out=$(run "$work/skipci" --head "$skip_head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 2 --network-interval 0.2 --log "$work/skipci.log" 2>/dev/null)
check 'skip ci pin commit uses parent set' 0 "${out##*exit=}"
[[ $("$work/skipci/rust/bin/${names[1]}" 2>/dev/null) == *-v3* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL skip ci pin commit: parent binaries were not installed'; }

# 11c. HEAD's own set still wins when the pin commit has one.
publish_bins "$work/skipci" "$work/skipci-srv"
out=$(run "$work/skipci" --head "$skip_head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 2 --network-interval 0.2 --log "$work/skipci2.log" 2>/dev/null)
check 'skip ci pin commit prefers its own set' 0 "${out##*exit=}"
check 'skip ci pin commit own set installed' 1 "$(grep -c "installed ${skip_head:0:12} runtime" <<<"$out")"
grep -q "parent-2-host_release" "$work/skipci/rust/bin/jetlinkd-rs" && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL skip ci pin commit: HEAD set with its own pins was not installed'; }

# 11d. The git hook prefetches the compatible ancestor's cache for a pin
# commit, and the boot install then uses it with no network at all.
make_repo "$work/skipci-pre"
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/skipci-pre/rust/bin/$name"; done
chmod 755 "$work/skipci-pre"/rust/bin/*
publish_bins "$work/skipci-pre" "$work/skipci-pre-srv"
pre_parent=$(git -C "$work/skipci-pre" rev-parse HEAD)
port=$(free_port)
serve "$work/skipci-pre-srv" "$port" 0
sleep 0.3
for pin in host_release springbok_host_release noo-release; do
  echo "prefetch-2-$pin" >> "$work/skipci-pre/rust/crates/jetlink/data/$pin.json"
done
git -C "$work/skipci-pre" add rust/crates/jetlink/data >/dev/null
git -C "$work/skipci-pre" -c user.name=t -c user.email=t@t commit -qm 'auto-pin jetson host 2 [skip ci]'
pre_head=$(git -C "$work/skipci-pre" rev-parse HEAD)
out=$(run "$work/skipci-pre" --prefetch --head "$pre_head" --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:$port" --network-wait 2 --network-interval 0.2 \
      --log "$work/skipci-pre.log" 2>/dev/null)
check 'skip ci prefetch exits 0' 0 "${out##*exit=}"
[[ -f $work/skipci-pre/.store/prebuilt/$pre_parent/.complete ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL skip ci prefetch: parent cache is not complete'; }
out=$(run "$work/skipci-pre" --head "$pre_head" --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:9/nowhere" --network-wait 0 --log "$work/skipci-pre2.log" 2>/dev/null)
check 'skip ci cached install offline' 0 "${out##*exit=}"
[[ $("$work/skipci-pre/rust/bin/${names[1]}" 2>/dev/null) == *-v3* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL skip ci cached install: parent binaries were not installed'; }

# 12. --list prints the recent published sets for the device OS only.
mkdir -p "$work/api"
cat > "$work/api/releases" <<'JSON'
[
  {"tag_name": "rust-prebuilt-aaaaaaaaaaaa", "name": "Rust prebuilt aaaaaaaaaaaa (19.8-carrot-bt1)", "published_at": "2026-12-18T16:09:36Z"},
  {"tag_name": "rust-prebuilt-bbbbbbbbbbbb", "name": "Rust prebuilt bbbbbbbbbbbb (20.8-carrot-k9)", "published_at": "2026-12-19T08:56:16Z"},
  {"tag_name": "k9-jetlink-host-cccccccccccc", "name": "other release", "published_at": "2026-12-19T08:56:16Z"},
  {"tag_name": "rust-prebuilt-dddddddddddd", "name": "Rust prebuilt dddddddddddd (19.8-carrot-bt1)", "published_at": "2026-12-17T22:46:54Z"}
]
JSON
list_port=$(free_port)
serve "$work/api" "$list_port" 0
sleep 0.5
out=$(bash "$target" --list --os 19.8-carrot-bt1 --limit 4 --api "http://127.0.0.1:$list_port/releases" 2>/dev/null)
check 'list lines' 2 "$(grep -c . <<<"$out")"
check 'list first' 1 "$(grep -c $'^aaaaaaaaaaaa\t2026-12-18\t' <<<"$out")"
check 'list hides other os' 0 "$(grep -c bbbbbbbbbbbb <<<"$out")"
check 'list hides other releases' 0 "$(grep -c cccccccccccc <<<"$out")"
check 'list limit' 1 "$(bash "$target" --list --os 19.8-carrot-bt1 --limit 1 --api "http://127.0.0.1:$list_port/releases" 2>/dev/null | grep -c .)"
bash "$target" --list --os 19.8-carrot-bt1 --api "http://127.0.0.1:9/nowhere" >/dev/null 2>&1
check 'list unreachable' 5 "$?"

# 13. --from installs the set of another commit for the same binaries.
make_repo "$work/from"
publish "$work/from" "$work/srv-from"
from_port=$(free_port)
serve "$work/srv-from" "$from_port" 0
sleep 0.5
first=$(git -C "$work/from" rev-parse HEAD)
first_short=${first:0:12}
mkdir -p "$work/from/rust/crates/common-test/src"
printf '// moved on\n' > "$work/from/rust/crates/common-test/src/lib.rs"
git -C "$work/from" add -A >/dev/null && git -C "$work/from" commit -qm 'later'
head=$(git -C "$work/from" rev-parse HEAD)
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/from/rust/bin/$name"; done
chmod 755 "$work/from"/rust/bin/*
out=$(run "$work/from" --head "$head" --from "$first_short" --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:$from_port" --network-wait 2 --network-interval 0.2 --log "$work/from.log" 2>/dev/null)
check 'previous set with changed inputs refused' 5 "${out##*exit=}"
out=$(run "$work/from" --head "$head" --from ffffffffffff --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:$from_port" --network-wait 1 --network-interval 0.2 --log "$work/from2.log" 2>/dev/null)
check 'unknown previous set' 5 "${out##*exit=}"

# 14. A per-binary release downloads only the binaries whose hash differs
# from rust/bin.
make_repo "$work/partial"
head=$(git -C "$work/partial" rev-parse HEAD)
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/partial/rust/bin/$name"; done
chmod 755 "$work/partial"/rust/bin/*
for name in "${names[10]}" "${names[20]}" "${names[30]}"; do
  [[ $name != jetlinkd-rs ]] || { echo 'FAIL partial setup: jetlinkd-rs chosen as unchanged'; exit 1; }
  printf '#!/bin/sh\necho %s-v3\n' "$name" > "$work/partial/rust/bin/$name"
done
publish_bins "$work/partial" "$work/partial-srv"
port=$(free_port)
serve "$work/partial-srv" "$port" 0
sleep 0.3
out=$(run "$work/partial" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 2 --network-interval 0.2 --log "$work/partial.log" 2>/dev/null)
check 'per-binary install' 0 "${out##*exit=}"
check 'per-binary downloads only changed' 1 "$(grep -c 'downloaded 85 binaries' <<<"$out")"
check 'per-binary replaces changed' 1 "$(grep -c 'replaced 85 changed binaries' <<<"$out")"
[[ $("$work/partial/rust/bin/${names[1]}" 2>/dev/null) == *-v3* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL per-binary: binary was not replaced'; }
[[ ! -d $work/partial/.store/prebuilt/$head ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL per-binary: cache was not removed after install'; }

# 15. --prefetch fills the cache but leaves rust/bin alone; the boot install
# then uses the cached manifest and binaries with no network at all.
make_repo "$work/pre"
head=$(git -C "$work/pre" rev-parse HEAD)
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/pre/rust/bin/$name"; done
chmod 755 "$work/pre"/rust/bin/*
publish_bins "$work/pre" "$work/pre-srv"
port=$(free_port)
serve "$work/pre-srv" "$port" 0
sleep 0.3
out=$(run "$work/pre" --prefetch --head "$head" --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:$port" --network-wait 2 --network-interval 0.2 \
      --log "$work/pre.log" 2>/dev/null)
check 'prefetch exits 0' 0 "${out##*exit=}"
check 'prefetch downloads the changed set' 1 "$(grep -c 'downloaded 88 binaries' <<<"$out")"
[[ $("$work/pre/rust/bin/${names[1]}") == *-old* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL prefetch: rust/bin was overwritten'; }
[[ -f $work/pre/.store/prebuilt/$head/.complete && -f $work/pre/.store/prebuilt/$head/manifest.json ]] &&
  pass=$((pass+1)) || { fail=$((fail+1)); echo 'FAIL prefetch: cache is not complete'; }
out=$(run "$work/pre" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:9/nowhere" \
      --network-wait 0 --log "$work/pre2.log" 2>/dev/null)
check 'cached install offline' 0 "${out##*exit=}"
[[ $("$work/pre/rust/bin/${names[1]}") == *-v3* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL cached install: binary was not replaced'; }
[[ ! -d $work/pre/.store/prebuilt/$head ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL cached install: cache was not removed'; }

# 16. A wrong digest in a per-binary manifest stops the install unwritten.
make_repo "$work/badbin"
head=$(git -C "$work/badbin" rev-parse HEAD)
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/badbin/rust/bin/$name"; done
chmod 755 "$work/badbin"/rust/bin/*
publish_bins "$work/badbin" "$work/badbin-srv"
python3 - "$work/badbin-srv/rust-prebuilt-${head:0:12}/rust-prebuilt-${head:0:12}.json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
data['files'][0]['sha256'] = '0' * 64
json.dump(data, open(sys.argv[1], 'w'))
PY
port=$(free_port)
serve "$work/badbin-srv" "$port" 0
sleep 0.3
out=$(run "$work/badbin" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 2 --network-interval 0.2 --log "$work/badbin.log" 2>/dev/null)
check 'per-binary wrong digest' 6 "${out##*exit=}"
[[ $("$work/badbin/rust/bin/${names[1]}") == *-old* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL per-binary wrong digest: a binary was replaced anyway'; }

# 17. A per-binary set with a stale embedded Jetson pin is refused.
make_repo "$work/pinbin"
head=$(git -C "$work/pinbin" rev-parse HEAD)
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/pinbin/rust/bin/$name"; done
chmod 755 "$work/pinbin"/rust/bin/*
omit_pins=1 publish_bins "$work/pinbin" "$work/pinbin-srv"
port=$(free_port)
serve "$work/pinbin-srv" "$port" 0
sleep 0.3
out=$(run "$work/pinbin" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 2 --network-interval 0.2 --log "$work/pinbin.log" 2>/dev/null)
check 'per-binary stale pins' 4 "${out##*exit=}"
[[ $("$work/pinbin/rust/bin/${names[1]}") == *-old* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL per-binary stale pins: a binary was replaced anyway'; }

# 18. The git hooks install and prefetch into the store cache only; the
# post-checkout file flag (0) does not prefetch.
make_repo "$work/hookrepo"
mkdir -p "$work/hookrepo/rust/tools"
cp "$here/device_prebuild_hook.sh" "$here/device_prebuild.sh" "$here/device_build_plan.py" \
  "$work/hookrepo/rust/tools/"
head=$(git -C "$work/hookrepo" rev-parse HEAD)
for name in "${names[@]}"; do printf '#!/bin/sh\necho %s-old\n' "$name" > "$work/hookrepo/rust/bin/$name"; done
chmod 755 "$work/hookrepo"/rust/bin/*
publish_bins "$work/hookrepo" "$work/hook-srv"
port=$(free_port)
serve "$work/hook-srv" "$port" 0
sleep 0.3
bash "$here/device_prebuild_hook.sh" install "$work/hookrepo"
[[ -x $work/hookrepo/.git/hooks/post-merge && -x $work/hookrepo/.git/hooks/post-checkout ]] &&
  pass=$((pass+1)) || { fail=$((fail+1)); echo 'FAIL hook install: hooks missing'; }
(cd "$work/hookrepo" && CARROT_PREBUILD_HOOK_FOREGROUND=1 \
  OPENPILOT_BUILD_STORE="$work/hookrepo/.store" CARROT_PREBUILT_URL="http://127.0.0.1:$port" \
  CARROT_PREBUILD_HOOK_WAIT=2 PATH="$work/mock:$PATH" \
  bash .git/hooks/post-checkout 0000000000000000000000000000000000000000 "$head" 0) >/dev/null 2>&1
[[ ! -d $work/hookrepo/.store/prebuilt/$head ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL post-checkout file flag prefetched'; }
(cd "$work/hookrepo" && CARROT_PREBUILD_HOOK_FOREGROUND=1 \
  OPENPILOT_BUILD_STORE="$work/hookrepo/.store" CARROT_PREBUILT_URL="http://127.0.0.1:$port" \
  CARROT_PREBUILD_HOOK_WAIT=2 PATH="$work/mock:$PATH" \
  bash .git/hooks/post-merge 0) >/dev/null 2>&1
hook_rc=$?
check 'post-merge hook exits 0' 0 "$hook_rc"
[[ -f $work/hookrepo/.store/prebuilt/$head/.complete ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL hook prefetch: cache is not complete'; }
[[ $("$work/hookrepo/rust/bin/${names[1]}") == *-old* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL hook prefetch: rust/bin was overwritten'; }
out=$(run "$work/hookrepo" --head "$head" --os host --base "http://127.0.0.1:9/nowhere" \
      --network-wait 0 --log "$work/hookrepo.log" 2>/dev/null)
check 'hook-prefetched install offline' 0 "${out##*exit=}"
[[ $("$work/hookrepo/rust/bin/${names[1]}") == *-v3* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL hook-prefetched install: binary was not replaced'; }

echo "passed $pass, failed $fail"
[[ $fail == 0 ]]
