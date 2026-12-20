#!/usr/bin/env bash
# Git hooks that prefetch the prebuilt binaries into the build store cache
# right after git pull / checkout, without touching rust/bin. The boot build
# (device_build.sh) still shows its touch choice window and keeps the local
# build consent rule; choosing Install prebuild then installs from this cache
# at once without waiting on the network.
#
#   device_prebuild_hook.sh install [ROOT]   install post-merge, post-checkout
#   device_prebuild_hook.sh run HOOK [ARGS]  what the installed hooks call
#
# The fetch runs in the background (nohup) so git pull returns immediately;
# CARROT_PREBUILD_HOOK_FOREGROUND=1 runs it in the foreground (tests).
set -uo pipefail

marker='# carrot-prebuild-prefetch-hook'

install_hooks() {
  local root=$1 gitdir hooks name hook
  [[ -n $root && -d $root ]] || return 0
  gitdir=$(git -C "$root" rev-parse --absolute-git-dir 2>/dev/null) || return 0
  hooks=$gitdir/hooks
  mkdir -p "$hooks" || return 0
  for name in post-merge post-checkout; do
    hook=$hooks/$name
    # Preserve any unrelated local hook (for example git-lfs's).
    if [[ -e $hook ]] && ! grep -qF "$marker" "$hook" 2>/dev/null; then
      printf 'prebuild hook: %s exists and is not ours; left as is\n' "$hook" >&2
      continue
    fi
    cat > "$hook.tmp" <<EOF || { rm -f -- "$hook.tmp"; continue; }
#!/usr/bin/env bash
$marker
# Installed by rust/tools/device_prebuild_hook.sh: prefetches the prebuilt
# binaries into the build store cache after git pull/checkout; never touches
# rust/bin. Failures are ignored and git still succeeds.
root=\$(git rev-parse --show-toplevel 2>/dev/null) || exit 0
script="\$root/rust/tools/device_prebuild_hook.sh"
[[ -f \$script ]] || exit 0
exec bash "\$script" run $name "\$@"
EOF
    if chmod 755 "$hook.tmp" && mv -f -- "$hook.tmp" "$hook"; then
      continue
    fi
    rm -f -- "$hook.tmp"
  done
  return 0
}

run_hook() {
  local hook=$1
  shift || true
  local root head os_version store log script wait
  root=$(git rev-parse --show-toplevel 2>/dev/null) || return 0
  [[ -n $root ]] || return 0
  cd "$root" 2>/dev/null || return 0

  # post-checkout: $1 previous HEAD, $2 new HEAD, $3 1 for branch checkout.
  # A file checkout (flag 0) or the same commit changes no build inputs.
  if [[ $hook == post-checkout ]]; then
    [[ ${3:-0} == 1 ]] || return 0
    [[ ${1:-} != "${2:-}" ]] || return 0
  fi
  head=$(git rev-parse HEAD 2>/dev/null) || return 0

  # Nothing to prefetch before the runtime files exist or after this commit
  # was already built (the boot build skips itself then).
  [[ -d rust/bin && -f rust/bin/.assets ]] || return 0
  if [[ -f rust/.device-built && $(<rust/.device-built) == "$head" ]]; then
    return 0
  fi

  os_version=host
  if [[ -f /AGNOS ]]; then
    os_version=$(cat /VERSION 2>/dev/null) || os_version=unknown
  fi
  store=${OPENPILOT_BUILD_STORE:-/data/openpilot-build}
  if [[ $os_version == 20.8-carrot-k9 ]]; then
    store="$store/k9-20.8"
  fi
  mkdir -p "$store" 2>/dev/null || return 0
  log=$store/prebuild-hook.log
  script=$root/rust/tools/device_prebuild.sh
  [[ -f $script ]] || return 0
  wait=${CARROT_PREBUILD_HOOK_WAIT:-15}
  local command=(
    bash "$script" --prefetch --head "$head" --root "$root" --bin rust/bin
    --store "$store" --os "$os_version" --log "$store/build.log"
    --network-wait "$wait"
  )
  if [[ ${CARROT_PREBUILD_HOOK_FOREGROUND:-0} == 1 ]]; then
    "${command[@]}" >> "$log" 2>&1
    return $?
  fi
  # Background and detached: git pull must not wait for the download, and the
  # boot choice window decides whether to install anything.
  (
    nohup "${command[@]}" >> "$log" 2>&1 < /dev/null &
  ) > /dev/null 2>&1
  return 0
}

action=${1:-}
case $action in
  install)
    install_hooks "${2:-$(git rev-parse --show-toplevel 2>/dev/null || true)}"
    exit $?
    ;;
  run)
    hook=${2:-}
    [[ -n $hook ]] || exit 0
    shift 2
    run_hook "$hook" "$@"
    exit $?
    ;;
  *)
    echo 'usage: device_prebuild_hook.sh install [ROOT] | run post-merge|post-checkout [ARGS]' >&2
    exit 2
    ;;
esac
