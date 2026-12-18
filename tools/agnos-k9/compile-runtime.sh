#!/usr/bin/env bash
# Run only in the disposable builder container. Input is a Git archive.
set -euo pipefail
[[ -f /.dockerenv && $(< /VERSION) == 20.8-carrot-k9 && $(uname -m) == aarch64 ]]
root=$(mktemp -d /tmp/k9-runtime.XXXXXXXX)
store=$(mktemp -d /tmp/k9-build.XXXXXXXX)
sdk=$store/sdk
plan=$store/plan
mkdir -p "$sdk" "$plan"
cd "$root"
tar -xf -
cat device-inputs/sdk.tar.zst.* | zstd -dc | tar -xf - -C "$sdk"
cat device-inputs/assets.tar.zst.* | zstd -dc | tar -xf -
os_version=$(< /VERSION)
export LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
source rust/tools/device_toolchain.sh
output=$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release
python3 -I rust/tools/device_build_plan.py full '' '' "$plan" "$output"
mapfile -t common < "$plan/common"
mapfile -t stages < "$plan/stages"
mapfile -t bins < "$plan/all"
[[ ${#stages[@]} == 11 && ${#bins[@]} == 88 ]]
for stage in "${stages[@]}"; do
  echo "Building $stage"
  mapfile -t args < "$plan/$stage"
  cargo --config 'source.crates-io.replace-with="device-vendor"' \
    --config "source.device-vendor.directory=\"$sdk/vendor\"" \
    build "${common[@]}" --offline -j 2 "${args[@]}"
done
for bin in "${bins[@]}"; do
  [[ -x $output/$bin && -s $output/$bin ]] || { echo "Missing $bin" >&2; exit 1; }
  deps=$(ldd "$output/$bin" 2>&1) || [[ $deps == *'statically linked'* || $deps == *'not a dynamic executable'* ]]
  if [[ $deps == *'not found'* ]]; then
    printf '%s\n' "$bin" "$deps" >&2
    exit 1
  fi
done
echo 'All 11 groups compiled. Checked 88 binary dependencies.'
