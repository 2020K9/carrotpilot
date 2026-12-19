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
  bash "$target" --root "$repo" --bin "$repo/rust/bin" --store "$repo/.store" "$@"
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

work=$(mktemp -d) || exit 1
trap 'kill_servers; rm -rf "$work"' EXIT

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

# 11. A [skip ci] signed host pin commit (data file only) reuses the last
# commit that published a set; a real Rust source change still does not.
make_repo "$work/pin"
publish "$work/pin" "$work/srv-pin"
port=$(free_port)
serve "$work/srv-pin" "$port" 0
sleep 0.5
mkdir -p "$work/pin/rust/crates/jetlink/data"
printf '{"format":1}\n' > "$work/pin/rust/crates/jetlink/data/host_release.json"
git -C "$work/pin" add -A >/dev/null && git -C "$work/pin" commit -qm 'chore(jetlink): pin [skip ci]'
head=$(git -C "$work/pin" rev-parse HEAD)
out=$(run "$work/pin" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 5 --network-interval 0.2 --log "$work/pin.log" 2>/dev/null)
check 'pin ancestor installs' 0 "${out##*exit=}"
[[ $("$work/pin/rust/bin/${names[0]}" 2>/dev/null) == *-v2* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL pin ancestor: bundle was not installed'; }
# A change to a crate source next to the pin data is not reused.
mkdir -p "$work/pin/rust/crates/jetlink/src"
printf '// code\n' > "$work/pin/rust/crates/jetlink/src/change.rs"
git -C "$work/pin" add -A >/dev/null && git -C "$work/pin" commit -qm 'feat: code'
head=$(git -C "$work/pin" rev-parse HEAD)
out=$(run "$work/pin" --head "$head" --os 19.8-carrot-bt1 --base "http://127.0.0.1:$port" \
      --network-wait 1 --network-interval 0.2 --log "$work/pin2.log" 2>/dev/null)
check 'code change is not reused' 5 "${out##*exit=}"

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
check 'previous set installs' 0 "${out##*exit=}"
[[ $("$work/from/rust/bin/${names[0]}" 2>/dev/null) == *-v2* ]] && pass=$((pass+1)) || {
  fail=$((fail+1)); echo 'FAIL previous set: bundle was not installed'; }
out=$(run "$work/from" --head "$head" --from ffffffffffff --os 19.8-carrot-bt1 \
      --base "http://127.0.0.1:$from_port" --network-wait 1 --network-interval 0.2 --log "$work/from2.log" 2>/dev/null)
check 'unknown previous set' 5 "${out##*exit=}"

echo "passed $pass, failed $fail"
[[ $fail == 0 ]]
