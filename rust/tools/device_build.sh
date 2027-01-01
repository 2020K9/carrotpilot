#!/usr/bin/env bash
# Follows carrot's system/manager/build.py: show the spinner, compile in place,
# retry with fewer jobs when memory runs out, show an error window on failure.
# Everything needed is received with the Git branch, so no network is used here.
set -uo pipefail

root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
cd "$root" || exit 1
head=$(git rev-parse HEAD) || exit 1
stamp=rust/.device-built
# The commit stamp says which source the binaries came from; the OS stamp says
# which rootfs they were linked against, so a set built for another AGNOS is
# never reused. Devices that predate the OS stamp keep using their commit one.
os_version=host
if [[ -f /AGNOS ]]; then
  os_version=$(cat /VERSION 2>/dev/null) || os_version=unknown
fi
os_stamp=rust/bin/.build-os
planner=rust/tools/device_build_plan.py
previous=
if [[ -f $stamp && -x rust/bin/openpilot-runtime-install && -s rust/bin/openpilot-runtime-install ]] &&
   { [[ ! -f $os_stamp ]] || [[ $(<"$os_stamp") == "$os_version" ]]; }; then
  previous=$(<"$stamp")
fi
save_head() {
  [[ $(git rev-parse HEAD) == "$head" ]] &&
    printf '%s\n' "$os_version" > "$os_stamp.tmp" && mv -f "$os_stamp.tmp" "$os_stamp" &&
    printf '%s\n' "$head" > "$stamp.tmp" && mv -f "$stamp.tmp" "$stamp"
}
if [[ -n $previous && ! -L rust/bin ]] &&
   python3 -I "$planner" skip "$previous" "$head"; then
  if [[ $previous != "$head" ]]; then
    save_head || exit 1
  fi
  exit 0
fi

# Earlier builds hid the unpacked models with skip-worktree. Git then refused
# to switch to any branch where those files differ, such as the original
# carrot branch ("not uptodate. Cannot merge"), so the device stayed here.
hidden=$(git ls-files -v | sed -n 's/^S //p')
if [[ -n $hidden ]]; then
  printf '%s\n' "$hidden" | xargs -d '\n' git update-index --no-skip-worktree --
  git update-index -q --refresh || true
fi

store=${OPENPILOT_BUILD_STORE:-/data/openpilot-build}
if [[ $os_version == 20.8-carrot-k9 ]]; then
  store="$store/k9-20.8"
fi
mkdir -p "$store" || exit 1
log=$store/build.log
: > "$log"
# Seconds since boot, not the wall clock: the clock jumps months forward
# while a build runs on a comma that booted on its RTC's date, which made
# "Build complete in 10261201s".
uptime_s() { cut -d. -f1 /proc/uptime; }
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
started=$(uptime_s)
export LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

ui=
feeder=
recovery=
# The spinner reads its text only between frames, after it has the display.
# Writing to it directly stopped the whole build where the display never came
# up or stalled (C3X lite: comma logo, idle CPUs, 6999 answering): the pipe
# filled and cargo's output with it. Lines go to a file and tail feeds them,
# so only tail waits on the spinner.
status_file=$store/spinner.status
stop_ui() {
  [[ -n $feeder ]] && kill "$feeder" 2>/dev/null
  [[ -n $ui ]] && kill "$ui" 2>/dev/null
  [[ -n $recovery ]] && kill "$recovery" 2>/dev/null
  ui=
  feeder=
  recovery=
}
start_ui() {
  [[ -z $ui && -x rust/bin/openpilot-spinner ]] || return 0
  local fifo=$store/spinner.fifo
  rm -f "$fifo" && mkfifo "$fifo" || return 0
  : > "$status_file"
  rust/bin/openpilot-spinner --source-root "$root" < "$fifo" >> "$log" 2>&1 &
  ui=$!
  tail -n +1 -F "$status_file" 2>/dev/null > "$fifo" &
  feeder=$!
  if [[ -x rust/bin/openpilot-carrot-recovery ]]; then
    rust/bin/openpilot-carrot-recovery --port 6999 >> "$log" 2>&1 &
    recovery=$!
  fi
}
status() {
  echo "[$(($(uptime_s) - started))s] $1" >> "$log"
  [[ -n $ui ]] && echo "$1" >> "$status_file"
}
fail() {
  status "$1"
  [[ -n $feeder ]] && kill "$feeder" 2>/dev/null
  [[ -n $ui ]] && kill "$ui" 2>/dev/null
  ui=
  feeder=
  if [[ -x rust/bin/openpilot-text-window ]]; then
    rust/bin/openpilot-text-window --source-root "$root" \
      --text "openpilot failed to build

$1

Log: $log
Recovery: port 6999

$(tail -n 40 "$log")"
  fi
  stop_ui
  exit 1
}
trap stop_ui EXIT

set_cpu_limit() {
  # Compile at the full clock. Normal driving keeps its 1689 MHz cap.
  [[ -f /AGNOS ]] || return 0
  local policy limit
  for policy in 0 4; do
    policy=/sys/devices/system/cpu/cpufreq/policy$policy
    limit=$1
    [[ $limit == max ]] && limit=$(<"$policy/cpuinfo_max_freq")
    echo "$limit" | sudo -n tee "$policy/scaling_max_freq" > /dev/null
  done
}

# 6999's branch change and repair call rust/bin/openpilot-runtime-install. The
# runtime files ship the old packaged-runtime installer, which only stages a
# verified Rust package: until a first build finished, choosing carrot-wip
# there failed and the device stayed on this branch. Updates are plain Git.
install_update_helper() {
  [[ -d rust/bin && ! -L rust/bin ]] || return 0
  install -m 755 rust/tools/device_stage_update.sh rust/bin/openpilot-runtime-install
}
# post-merge/post-checkout hooks prefetch the next commit's prebuilt binaries
# into the build store cache (never into rust/bin), so the choice window below
# still decides and Install prebuild then installs from the cache at once.
install_prebuild_hooks() {
  [[ -f rust/tools/device_prebuild_hook.sh ]] || return 0
  bash rust/tools/device_prebuild_hook.sh install "$root" >> "$log" 2>&1 || true
}
# Invalidate before any in-place writes. A reboot during installation must
# never accept a mixed runtime, even if the checkout is rolled back.
if [[ $os_version != host && $os_version != 19.8-carrot-bt1 && $os_version != 20.8-carrot-k9 ]]; then
  start_ui
  fail "Unsupported AGNOS $os_version. No OS update attempted."
fi
rm -f "$stamp" || fail 'Could not invalidate build stamp'
install_update_helper
install_prebuild_hooks
start_ui
for core in 4 5 6 7; do
  [[ -f /AGNOS ]] && echo 1 | sudo -n tee "/sys/devices/system/cpu/cpu$core/online" > /dev/null
done
set_cpu_limit max
trap 'set_cpu_limit 1689600; stop_ui' EXIT

# Cargo compiles a unit again when one of its sources is newer than its last
# build. After an update the comma reboots on its RTC's date (late July on the
# cars logged) and this runs before the launcher moves the clock to the commit
# floor, so the checkout's files were months "in the future": units built
# before the clock caught up stayed older than their sources, and the next
# update compiled them again (Niro, 11/24: 145 crates for a change to one
# file, a retry at 4 jobs, about 25 minutes; the PHEV, its clock right, 5).
# Move the clock up to the newest of HEAD's commit time and the update's own
# writes before compiling; never back.
clock_floor() {
  [[ -f /AGNOS ]] || return 0
  local floor stamp file now
  floor=$(git show -s --format=%ct HEAD 2>/dev/null) || return 0
  for file in "$(git rev-parse --git-path index)" rust/Cargo.lock; do
    [[ -e $file ]] || continue
    stamp=$(stat -c %Y "$file") || continue
    (( stamp > floor )) && floor=$stamp
  done
  now=$(date +%s)
  (( now < floor )) || return 0
  status "Clock $(date -u -d "@$now" +%FT%TZ) is behind the checkout; advancing to $(date -u -d "@$((floor + 1))" +%FT%TZ)"
  sudo -n date -u -s "@$((floor + 1))" > /dev/null || status 'Could not advance the clock'
}
clock_floor

unpack() {  # bundle destination
  local name=$1 destination=$2
  mkdir -p "$destination" || return 1
  cat device-inputs/"$name".tar.zst.* | unzstd_stream | tar -x -C "$destination"
}
bundle_id() { grep " $1\.tar\.zst\." device-inputs/MANIFEST | sha256sum | cut -d' ' -f1; }
# The path stays the same across SDK updates so cargo reuses what did not change.
sdk=$store/sdk
sdk_id=$(bundle_id sdk)
if [[ ! -f $sdk/.id || $(<"$sdk/.id") != "$sdk_id" ]]; then
  previous=
  status 'Preparing build tools'
  rm -rf "$sdk"
  unpack sdk "$sdk" || fail 'Could not unpack build tools'
  echo "$sdk_id" > "$sdk/.id"
fi
assets_id=$(bundle_id assets)
assets_stamp=rust/bin/.assets
if [[ -L rust/bin || ! -f $assets_stamp || $(<"$assets_stamp") != "$assets_id" ]]; then
  previous=
  status 'Preparing runtime files'
  if [[ -L rust/bin ]]; then
    rm rust/bin || fail 'Could not replace the packaged runtime link'
  fi
  unpack assets . || fail 'Could not unpack runtime files'
  echo "$assets_id" > "$assets_stamp"
  # The unpacked models equal their LFS pointers through the clean filter;
  # refreshing the index is enough for Git to see the checkout as unchanged.
  git update-index -q --refresh || true
  install_update_helper
  install_prebuild_hooks
  start_ui
fi
# The runtime bundle (unchanged since 11-09) still carries the 10-22 panda
# firmware (DEV-d48f6455ef1d-DEBUG) and overwrites the newer one tracked in Git,
# which blocks blinker-Kick (0x7B1, 0x165, 0x16A) and BVM (0x400) frames.
# Restore outside the assets-stamp check so devices already unpacked by earlier
# builds recover on update too; untracked bootstub files stay intact.
if ! git diff --quiet -- panda/board/obj; then
  git checkout -q -- panda/board/obj || true
fi
# Downloaded eGPU weights share the installed camera kernels and firmware.
cp -R device-inputs/usbgpu-models/. rust/bin/usbgpu-assets/models/ \
  || fail 'Could not install eGPU model descriptors'
# Selectable internal models ship as their own bundles so adding one does not
# change the large runtime bundle. Optional: CD210 runs if one is missing.
for internal in cheddar popv2 scarab k-model; do
  grep -q " $internal\.tar\.zst\." device-inputs/MANIFEST || continue
  internal_id=$(bundle_id "$internal")
  internal_stamp=rust/bin/.$internal
  [[ -f $internal_stamp && $(<"$internal_stamp") == "$internal_id" ]] && continue
  status "Preparing internal model $internal"
  rm -rf "rust/bin/driving-models-$internal"
  if unpack "$internal" .; then
    echo "$internal_id" > "$internal_stamp"
  else
    rm -rf "rust/bin/driving-models-$internal"
    status "Internal model $internal unavailable; CD210 stays the internal model"
  fi
done
# The CD210 and driver monitoring bundles in `assets` were made before their work
# group sizes were measured. Same kernels, same answers, less GPU time. Outside the
# assets-stamp check so a change to the tables reaches devices already unpacked.
python3 -I rust/tools/model_export/work_groups.py rust/bin/driving-models rust/bin/driver-models >> "$log" 2>&1 ||
  status 'Could not tune the GPU models; they run with their shipped work group sizes'
# The carrot recognizer (lane colour/type, stop line, obstacles) for the
# Jetlink App: xiaoge sends it there with OnnxComputeMode 3. Optional.
if grep -q " recog\.tar\.zst\." device-inputs/MANIFEST; then
  recog_id=$(bundle_id recog)
  recog_stamp=rust/bin/.recog
  if [[ ! -f $recog_stamp || $(<"$recog_stamp") != "$recog_id" ]]; then
    status 'Preparing recognizer model'
    rm -rf openpilot/selfdrive/carrot/xiaoge/assets/recog
    if unpack recog .; then
      echo "$recog_id" > "$recog_stamp"
    else
      rm -rf openpilot/selfdrive/carrot/xiaoge/assets/recog
      status 'Recognizer model unavailable; lane detection stays on the comma'
    fi
  fi
fi
# The NOO traffic light recognizer (NooLightVision) for the Jetlink App: xiaoge
# sends the road and wide camera tops there. Optional: without it drivingd keeps
# the NOO model's light.
if grep -q " tlight\.tar\.zst\." device-inputs/MANIFEST; then
  tlight_id=$(bundle_id tlight)
  tlight_stamp=rust/bin/.tlight
  if [[ ! -f $tlight_stamp || $(<"$tlight_stamp") != "$tlight_id" ]]; then
    status 'Preparing traffic light model'
    rm -rf openpilot/selfdrive/carrot/xiaoge/assets/tlight
    if unpack tlight .; then
      echo "$tlight_id" > "$tlight_stamp"
    else
      rm -rf openpilot/selfdrive/carrot/xiaoge/assets/tlight
      status 'Traffic light model unavailable; NOO keeps the model light'
    fi
  fi
fi

# A runtime built from the commit is a download, not a compile:
# rust/tools/device_prebuild.sh checks the manifest, every digest, the AGNOS
# version and the libraries, and refuses anything it cannot vouch for. Before
# it runs, the touch screen asks whether to take the prebuilt set or compile
# here; a set that cannot be used offers retry, the previous published builds
# and a local compile instead of silently compiling. Without a touch only a
# compatible prebuilt set can be installed.
finish_prebuild() {
  save_head || fail 'Could not commit build stamp'
  status "Build complete in $(($(uptime_s) - started))s: prebuilt runtime installed"
  bash rust/tools/device_cleanup.sh now "$root" "$store" || status 'Update cleanup failed'
  exit 0
}

prebuild_once() {
  bash rust/tools/device_prebuild.sh --head "$head" --root "$root" --bin rust/bin \
    --store "$store" --os "$os_version" --log "$log" "$@" 2>> "$log"
}

# The choice window is the --choice mode of openpilot-text-window. A runtime
# built before that mode existed rejects --choice at once, so only a
# compatible prebuild can be installed unattended.
choice_reply=
ask_choice() {  # title detail options-json timeout default
  local title=$1 detail=$2 options=$3 timeout=$4 default=$5
  local spec=$store/choice.json answer=$store/choice-answer.json
  choice_reply=
  [[ -x rust/bin/openpilot-text-window ]] || return 1
  python3 -I - "$spec" "$title" "$detail" "$options" "$timeout" "$default" <<'PY' >> "$log" 2>&1 || return 1
import json, sys
path, title, detail, options, timeout, default = sys.argv[1:7]
with open(path, 'w', encoding='utf-8') as out:
    json.dump({'title': title, 'detail': detail, 'options': json.loads(options),
               'timeout_sec': int(timeout), 'default': default}, out, ensure_ascii=False)
PY
  rm -f "$answer"
  stop_ui
  # Let the previous raylib window release the display before the next one.
  sleep 0.2
  rust/bin/openpilot-text-window --source-root "$root" --choice "$spec" \
    --answer "$answer" >> "$log" 2>&1
  local rc=$?
  start_ui
  status "Choice: $title"
  (( rc == 0 )) || return 1
  [[ -s $answer ]] || return 1
  choice_reply=$(python3 -I - "$answer" <<'PY' 2>> "$log"
import json, sys
try:
    reply = json.load(open(sys.argv[1], encoding='utf-8'))
    value = reply.get('key') if reply.get('timeout') is False else None
except (OSError, ValueError, AttributeError):
    value = None
if isinstance(value, str) and value:
    print(value)
PY
) || return 1
  [[ -n $choice_reply ]]
}

failure_detail=
failure_text() {
  case $1 in
    3) failure_detail='Cannot install a prebuild in this state.' ;;
    4) failure_detail='This prebuild does not match this device or OS version.' ;;
    5) failure_detail='No prebuild for this commit yet, or GitHub is unreachable.' ;;
    6) failure_detail='Download or file verification failed.' ;;
    7) failure_detail='This build cannot run on this AGNOS system.' ;;
    *) failure_detail='Prebuild install failed.' ;;
  esac
}

pick_previous() {  # 0 installed, 1 back to the failure screen, 2 local build
  local listing options rc
  status 'Loading previous prebuilds'
  listing=$(bash rust/tools/device_prebuild.sh --list --os "$os_version" --limit 4 2>> "$log") || listing=
  if [[ -z $listing ]]; then
    status 'Previous prebuild list unavailable'
    failure_detail='Could not load the previous prebuild list.\n(Check the GitHub connection)'
    return 1
  fi
  options=$(printf '%s\n' "$listing" | python3 -I -c '
import json, sys
head = sys.argv[1]
items = []
for line in sys.stdin:
    parts = line.rstrip("\n").split("\t")
    if len(parts) >= 3 and parts[0] and parts[0] != head:
        items.append({"key": "from:" + parts[0], "label": parts[0],
                      "hint": parts[1] + " build"})
items = items[:5]
items.append({"key": "local", "label": "Local build", "hint": "Compile here - 5-15 min"})
print(json.dumps(items, ensure_ascii=False))
' "${head:0:12}" 2>> "$log") || options=
  if (( ! can_compile )); then
    options=$(python3 -I -c 'import json,sys; print(json.dumps([x for x in json.loads(sys.argv[1]) if x.get("key") != "local"], ensure_ascii=False))' "$options" 2>> "$log") || options=
  fi
  if [[ -z $options ]]; then
    status 'Previous prebuild list unavailable'
    failure_detail='Could not load the previous prebuild list.\n(Check the GitHub connection)'
    return 1
  fi
  ask_choice 'Select previous prebuild' 'Recently published builds.\nPick one to run that build now.' \
    "$options" 60 cancel || return 1
  case $choice_reply in
    from:*)
      prebuild_once --from "${choice_reply#from:}"; rc=$?
      (( rc == 0 )) && return 0
      status "Previous prebuild not usable (exit $rc)"
      failure_text "$rc"
      failure_detail="$failure_detail"$'\n'"Could not install the selected build."
      return 1 ;;
    local) return 2 ;;
    *) return 1 ;;
  esac
}

# AGNOS 20.8 ships neither GCC nor CMake, so there the prebuilt runtime is the
# only one that can be installed. Tests (and unusual toolchains) can override
# the detection with CARROT_DEVICE_BUILD_CAN_COMPILE=0 or 1.
can_compile=0
if [[ -x /usr/bin/gcc ]] || command -v gcc > /dev/null 2>&1; then
  can_compile=1
fi
case ${CARROT_DEVICE_BUILD_CAN_COMPILE:-} in
  0) can_compile=0 ;;
  1) can_compile=1 ;;
esac

# A Python carrot branch builds with SCons, which writes these tracked files
# again. They counted as local source changes: the prebuilt was refused and a
# device without a compiler stopped at "Compilation failed". No binary is built
# from them, but the car's DBC is read from here, so this commit's own files
# have to be back. What they replace is kept in STORE/restored-files.diff.
restore_build_output() {
  local files=(':(glob)opendbc_repo/opendbc/dbc/*_generated.dbc'
    ':(glob)openpilot/selfdrive/assets/fonts/*.fnt'
    ':(glob)openpilot/selfdrive/assets/fonts/*.png')
  git diff --quiet HEAD -- "${files[@]}" 2>> "$log" && return 0
  status 'Restoring generated DBC and font files'
  git diff --binary HEAD -- "${files[@]}" > "$store/restored-files.diff" 2>> "$log"
  git checkout -q HEAD -- "${files[@]}" 2>> "$log" || status 'Could not restore the generated files'
}
restore_build_output
if (( ! can_compile )); then
  changes=$(git diff --name-only HEAD -- . ':(exclude)*.onnx' \
    ':(exclude)openpilot/selfdrive/carrot/web/assets/alert_camera.svg' \
    ':(exclude)openpilot/selfdrive/carrot/web/assets/alert_police.svg' 2>> "$log") ||
    changes='unknown (git diff failed)'
  if [[ -n $changes ]]; then
    echo "[$(($(uptime_s) - started))s] Changed files: $(head -n 10 <<< "$changes" | paste -sd ' ')" >> "$log"
    status 'This OS cannot compile local source changes: using the prebuilt runtime'
    export CARROT_PREBUILT_IGNORE_LOCAL=1
  fi
fi

main_detail="New version ${head:0:9} is available.
Choose how to install it.
(No touch: try prebuild only)"
if (( can_compile )); then
  main_options='[{"key":"prebuild","label":"Install prebuild","hint":"Download prebuilt files - about 30s"},{"key":"local","label":"Local build","hint":"Compile here - 5-15 min"}]'
else
  main_options='[{"key":"prebuild","label":"Install prebuild","hint":"Download prebuilt files - about 30s"},{"key":"previous","label":"Previous prebuild","hint":"Pick a recently published build"}]'
fi
fail_options='[{"key":"retry","label":"Retry","hint":"Retry the prebuild for this commit"},{"key":"previous","label":"Previous prebuild","hint":"Pick a recently published build"},{"key":"reselect","label":"Choose again","hint":"Back to the install choice"},{"key":"local","label":"Local build","hint":"Compile here - 5-15 min"}]'

# The first screen. A timeout, or a choice window that cannot run, falls back
# to trying the prebuilt install first.
choose_method() {
  if ask_choice 'Update install method' "$main_detail" "$main_options" 30 auto; then
    mode=$choice_reply
  else
    mode=prebuild
  fi
  case $mode in
    prebuild | local | previous) ;;
    *) mode=prebuild ;;
  esac
}

choose_method
while :; do
  case $mode in
    local)
      # Only a compiler can do a local build. On AGNOS 20.8 there is none, and
      # leaving the loop would exit the script (the boot loop reboots into the
      # same failure), so explain and stay on the choice screens instead.
      if (( can_compile )); then
        break
      fi
      status 'Local build is not available on this OS'
      failure_detail='This OS has no compiler.\nChoose Retry or Previous prebuild.'
      mode=failed ;;
    prebuild)
      prebuild_once; rc=$?
      (( rc == 0 )) && finish_prebuild
      status "Prebuild not usable (exit $rc)"
      failure_text "$rc"
      mode=failed ;;
    previous)
      pick_previous; prc=$?
      (( prc == 0 )) && finish_prebuild
      [[ -n $failure_detail ]] || failure_detail='No previous prebuild was installed.'
      mode=failed
      (( prc == 2 )) && mode=local ;;
    *) mode=failed ;;
  esac
  # A previous build that offered a local build starts the compile on the next
  # pass; every other path above is a failure and shows the failure screen.
  [[ $mode == local ]] && continue

  # Show why the install did not finish and let the user pick again. A timeout
  # or unusable choice window returns 1.
  if ask_choice 'Prebuild install failed' "$failure_detail" "$fail_options" 60 cancel; then
    case $choice_reply in
      retry) mode=prebuild ;;
      previous) mode=previous ;;
      reselect) choose_method ;;
      local) mode=local ;;
      *) if (( can_compile )); then fail 'No install method selected.'; else sleep 5; choose_method; fi ;;
    esac
  else
    if (( can_compile )); then
      fail 'Local build requires explicit approval.'
    fi
    # No compiler: a failed prebuild (offline, lagging release, Retry failing
    # again) or a 60 s timeout must not exit into a reboot loop. Wait briefly
    # and go back to the first screen so the user can tap Install prebuild or
    # Previous prebuild again.
    sleep 5
    choose_method
  fi
done

if (( ! can_compile )); then
  fail 'No prebuilt runtime for this version, and this OS cannot compile it.
Restart later with internet, or choose another version on port 6999.'
fi
# Same compiler, linker, feature flags, SDK paths and cargo profile as
# rust/tools/prebuild_arm64.sh uses on the ARM64 runner, so a prebuilt set and
# a local build are the same binaries.
source "$root/rust/tools/device_toolchain.sh" || fail 'Could not load the device toolchain'
# Isolated CPUs (isolcpus) take no compile unless one is pinned there.
pinned=
if [[ -f /AGNOS ]]; then
  pinned=$(python3 -I -c '
cores = []
try:
  text = open("/sys/devices/system/cpu/isolated").read().strip()
  isolated = {c for part in text.split(",") if part
              for c in range(int(part.split("-")[0]), int(part.split("-")[-1]) + 1)}
  for core in (6, 7):
    if core in isolated and open(f"/sys/devices/system/cpu/cpu{core}/online").read().strip() == "1":
      cores.append(str(core))
except (OSError, ValueError):
  pass
print(" ".join(cores))
')
fi
if [[ -n $pinned ]]; then
  export DEVICE_BUILD_PINNED_CORES=$pinned RUSTC_WRAPPER=$root/rust/tools/device_rustc.sh
  status "Using isolated CPUs $pinned for compiles"
fi


# A power cut while a compile writes its library leaves a zero-length file that
# cargo still trusts, and every later build fails on it ("memory map must have
# a non-zero length", libopenpilot_cluster, 2026-11-29); a zero-length binary
# (journald-rs) was installed as is and the manager exited on it. Drop every
# such library or binary with its fingerprint so only those units rebuild.
deps=$store/target/aarch64-unknown-linux-gnu/release/deps
if [[ -d $deps ]]; then
  while IFS= read -r -d '' broken; do
    previous=
    unit=$(basename "$broken"); unit=${unit#lib}; unit=${unit%.*}
    hash=${unit##*-}
    [[ -n $hash && $hash != "$unit" ]] || continue
    rm -f "$deps"/*-"$hash".* "$deps"/*-"$hash"
    rm -rf "$store"/target/aarch64-unknown-linux-gnu/release/.fingerprint/*-"$hash"
    status "Removed a broken build output: ${unit%-*}"
  done < <(find "$deps" -maxdepth 1 -type f -size 0 ! -name '*.d' -print0)
fi

output=$store/target/aarch64-unknown-linux-gnu/release
plan=$(mktemp -d "$store/plan.XXXXXXXX") || fail 'Could not create build plan'
trap 'rm -rf -- "$plan"; set_cpu_limit 1689600; stop_ui' EXIT
prepare() {
  mode=$(python3 -I "$planner" "$1" "$previous" "$head" "$plan" "$output" 2>> "$log") ||
    fail 'Could not plan device build'
  mapfile -t common < "$plan/common" || fail 'Missing build options'
  mapfile -t stages < "$plan/stages" || fail 'Missing build stages'
  mapfile -t binaries < "$plan/install" || fail 'Missing install list'
  mapfile -t required < "$plan/all" || fail 'Missing runtime list'
  local count
  read -r count < "$plan/count" || fail 'Missing stage count'
  [[ $count =~ ^[0-9]+$ ]] && (( count >= 2 && ${#required[@]} == 88 )) ||
    fail 'Invalid runtime inventory'
  [[ $mode == partial || ( $mode == full && ${#stages[@]} == "$count" &&
       ${#binaries[@]} == ${#required[@]} ) ]] ||
    fail 'Invalid device build plan'
  status "Build plan: $mode, ${#binaries[@]}/${#required[@]} binaries"
}

compile() {
  local jobs=$1 done=0 line
  status "$progress: compiling with $jobs jobs"
  # The compiler, not the display or recovery server, is what the kernel should
  # stop when memory runs out; a smaller job count then continues its results.
  # Progress and diagnostics stay on stderr; the JSON list of every unit this
  # build used goes to a file, so device_cleanup.sh can drop all other outputs.
  while IFS= read -r line; do
    echo "$line" >> "$log"
    case $line in
      *Compiling*)
        done=$((done + 1))
        [[ -n $ui ]] && echo "$progress: ${line##*Compiling } - $done" >> "$status_file"
        ;;
    esac
  done < <(
    echo 1000 > /proc/self/oom_score_adj
    exec taskset -c 0-7 cargo --config 'source.crates-io.replace-with="device-vendor"' \
      --config "source.device-vendor.directory=\"$sdk/vendor\"" \
      build "${common[@]}" --offline \
      --message-format=json-render-diagnostics \
      -j "$jobs" "${arguments[@]}" 2>&1 > "$plan/current.jsonl"
    )
  wait $!
  local result=$?
  compiled=$((compiled + done))
  return $result
}

run_stages() {
  local stage jobs built index=0 progress
  : > "$plan/artifacts.jsonl" || fail 'Could not open artifact list'
  for stage in "${stages[@]}"; do
    index=$((index + 1))
    progress="[$index/${#stages[@]}] $stage"
    mapfile -t arguments < "$plan/$stage" || fail "Missing arguments for $stage"
    (( ${#arguments[@]} )) || fail "Empty stage: $stage"
    built=
    for jobs in 6 4 3 2; do
      if compile "$jobs"; then
        built=1
        break
      fi
      status "$progress stopped with $jobs jobs"
    done
    [[ -n $built ]] || fail "Compilation failed: $stage"
    cat "$plan/current.jsonl" >> "$plan/artifacts.jsonl" || fail 'Could not record artifacts'
    status "$progress complete"
  done
}

complete_set() {
  local folder=$1 name
  shift
  for name in "$@"; do
    if [[ ! -f $folder/$name || ! -s $folder/$name || ! -x $folder/$name ]]; then
      status "Missing or invalid: $folder/$name"
      return 1
    fi
  done
}

compiled=0
prepare auto
run_stages
if [[ $mode == partial ]] && { ! complete_set "$output" "${required[@]}" ||
    ! complete_set rust/bin "${required[@]}" openpilot-runtime-install; }; then
  status 'Incomplete runtime, rebuilding all stages'
  prepare full
  run_stages
fi
complete_set "$output" "${required[@]}" || fail 'Incomplete build output'
[[ $(git rev-parse HEAD) == "$head" ]] || fail 'Checkout changed during build'
# Cleanup must never sweep other stages using a partial artifact list.
if [[ $mode == full ]]; then
  mv -f "$plan/artifacts.jsonl" "$store/artifacts.jsonl" || fail 'Could not publish artifact list'
else
  rm -f "$store/artifacts.jsonl" || fail 'Could not disable partial artifact sweep'
fi

status 'Installing'
for binary in "${binaries[@]}"; do
  cp "$output/$binary" "rust/bin/.$binary.tmp" && mv "rust/bin/.$binary.tmp" "rust/bin/$binary" ||
    fail "Could not install $binary"
done
install -m 755 rust/tools/device_stage_update.sh rust/bin/openpilot-runtime-install ||
  fail 'Could not install the update helper'
# card and radarcan read DBCs from the installed companion, which no update
# refreshed: a DBC change in the checkout never reached them (Tucson 12-08,
# card looped on NEW_MSG_4B7). Copy the checkout's DBC files over it.
if [[ -d rust/bin/radarcan-dbc ]]; then
  for dbc in opendbc_repo/opendbc/dbc/*.dbc; do
    name=${dbc##*/}
    cp "$dbc" "rust/bin/radarcan-dbc/.$name.tmp" &&
      mv "rust/bin/radarcan-dbc/.$name.tmp" "rust/bin/radarcan-dbc/$name" ||
      fail "Could not install $name"
  done
fi

complete_set rust/bin "${required[@]}" openpilot-runtime-install ||
  fail 'Installed runtime is incomplete'
# A previous packaged runtime is no longer referenced by anything after this point.
rm -rf rust/.runtime-packages rust/.runtime-active rust/.runtime-bootstrap \
  rust/.runtime-install-rollback rust/.runtime-install-journal.json rust/runtime-manifest.json
save_head || fail 'Could not commit build stamp'
# One line the startup report carries (carrot_man appends this log's status
# lines): an update that kept its build cache compiles only what changed.
status "Build complete in $(($(uptime_s) - started))s: $compiled crates compiled for ${head:0:9}"
# Only this version stays: older build outputs, checkouts and history go.
bash rust/tools/device_cleanup.sh now "$root" "$store" || status 'Update cleanup failed'
