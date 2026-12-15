#!/usr/bin/env bash
# Run on an isolated Linux ARM64 builder with Docker buildx.
set -euo pipefail
[[ $# == 1 && ! -e /AGNOS && $(uname -m) == aarch64 && $(uname -s) == Linux ]] ||
  { echo 'Usage on Linux ARM64 build host: bash build.sh PREPARED_DIRECTORY' >&2; exit 2; }
cd -- "$1/builder"
[[ $(< VERSION) == 20.8-carrot-k9 && ! -e output/boot.img && ! -e output/system.img ]]
docker buildx version
docker info >/dev/null
bash ./build_kernel.sh
test -s output/boot.img
for opt in BT BT_HCIUART_QCA BT_HIDP BT_LE; do
  grep -qx "CONFIG_$opt=y" agnos-kernel-sdm845/out/.config
done
GIT_HASH="$(git rev-parse HEAD)-carrot-k9" bash ./build_system.sh
test -s output/system.img
(cd output && sha256sum boot.img system.img > SHA256SUMS && sha256sum -c SHA256SUMS)
echo 'Trial images only. Device installation and OTA publication are not part of this build.'
