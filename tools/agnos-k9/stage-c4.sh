#!/usr/bin/env bash
# Explicit on-device staging only. No automatic activation, reboot or startup hook.
set -euo pipefail
[[ $# == 3 && $1 == --stage-inactive && $3 =~ ^[0-9a-f]{64}$ ]] || exit 2
[[ -f /AGNOS && $(< /VERSION) == 19.8-carrot-bt1 ]] || exit 3
model=$(tr -d '\0\r\n' </sys/firmware/devicetree/base/model)
[[ ${model,,} == 'comma mici' || ${model,,} == mici ]] || exit 4
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
root=$(cd "$here/../.." && pwd -P)
bundle=$(realpath -e "$2")
[[ -x $root/rust/bin/openpilot-agnos && -x $root/rust/bin/openpilot-process-child ]]
[[ $(< "$root/rust/.device-built") == "$(git -C "$root" rev-parse HEAD)" ]]
python3 -I "$here/check-bundle.py" "$bundle" "$3"
case "$(abctl --boot_slot)" in
  _a) slot=_b ;;
  _b) slot=_a ;;
  *) exit 5 ;;
esac
python3 -I - "$bundle/agnos.json" "$slot" <<'PY'
import json, pathlib, subprocess, sys
for part in json.loads(pathlib.Path(sys.argv[1]).read_text()):
    device = pathlib.Path("/dev/disk/by-partlabel") / (part["name"] + sys.argv[2])
    if not device.is_block_device() or int(subprocess.check_output(["blockdev", "--getsize64", device])) < part["size"]:
        raise SystemExit(f"Missing or undersized partition {device}")
PY
export PATH="$root/rust/bin:$PATH"
export LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export AGNOS_DOWNLOAD_CACHE_DIR="$bundle/cache"
exec "$root/rust/bin/openpilot-agnos" "$bundle/agnos.json"
