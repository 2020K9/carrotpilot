#!/usr/bin/env bash
# Create isolated sources only. No writes to the source checkout or devices.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(git -C "$here" rev-parse --show-toplevel)
base=0457995d9a20c5bfaea047712223ef9457a6284c
os=65b6cbf5e23514a2fed1c1ee79687364fda1e150
kernel=639da26ef3578cfdb52aa11ccd7e21b40fe5f470
bt=f5b3f77e59f1917f95e0752630ca08050463eede
[[ $# == 1 && ! -e /AGNOS ]] || { echo 'Usage on build host: bash prepare.sh NEW_DIRECTORY' >&2; exit 2; }
git lfs version >/dev/null
git -C "$repo" cat-file -e "$base^{commit}"
mkdir -- "$1"
dest=$(cd -- "$1" && pwd -P)
[[ "$dest" != "$repo"/* && "$dest" != *[[:space:]]* ]] || { echo 'Use a path outside the checkout without spaces.' >&2; exit 2; }
cd "$dest"
git clone --no-local --no-checkout "$repo" runtime
git -C runtime checkout --detach "$base"
git -C runtime apply --index "$here/runtime.patch"
git -C runtime diff --cached --check

# Use a fixed donor revision. Never run the donor's release or flashing steps.
fetch_source() {
  git init -q "$1"
  git -C "$1" remote add origin "https://github.com/$2.git"
  git -C "$1" fetch --depth=1 origin "$3"
  git -C "$1" checkout --detach "$3"
}
GIT_LFS_SKIP_SMUDGE=1 fetch_source donor ajouatom/agnos-builder "$bt"
fetch_source builder commaai/agnos-builder "$os"
cd builder
git lfs pull
git submodule update --init agnos-kernel-sdm845
k=agnos-kernel-sdm845
[[ $(git -C "$k" rev-parse HEAD) == "$kernel" ]]
for patch in c4-usbpd-v2 c4-usbpd-v3 bluetooth-wcn3990; do
  git -C "$k" apply --index "$dest/donor/patches/$patch.patch"
done
mkdir carrot
cp ../donor/userspace/files/{bluetooth-main.conf,carrot-bluetooth.conf,carrot-bluetooth-radio.service} carrot/
cp ../donor/userspace/usr/comma/bluetooth-radio carrot/
git apply --index "$here/builder.patch"
git add carrot
git diff --cached --check
for script in carrot/bluetooth-radio userspace/{base_setup,trim,root/usr/comma/boot}.sh ../runtime/{launch_env,launch_chffrplus,rust/tools/device_build}.sh; do
  bash -n "$script"
done
echo "Prepared trial sources in $dest. No image built or installed."
