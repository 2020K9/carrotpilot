#!/usr/bin/env bash
# Run on an isolated Linux ARM64 builder with Docker buildx.
set -euo pipefail
[[ $# == 1 && ! -e /AGNOS && $(uname -m) == aarch64 && $(uname -s) == Linux ]] ||
  { echo 'Usage on Linux ARM64 build host: bash build.sh PREPARED_DIRECTORY' >&2; exit 2; }
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(git -C "$here" rev-parse --show-toplevel)
revision=$(git -C "$repo" rev-parse HEAD)
git -C "$repo" cat-file -e "$revision:tools/agnos-k9/compile-runtime.sh"
cd -- "$1/builder"
git apply --reverse --check "$here/builder.patch"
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
# Test in the actual final userspace, without launching any device services.
tag="carrot-k9-build:${revision:0:12}-$$"
docker buildx build --platform linux/arm64 --target agnos --load \
  -f Dockerfile.agnos --build-arg UBUNTU_BASE_IMAGE=ubuntu-base-24.04.3-base-arm64.tar.gz \
  -t "$tag" .
trap 'docker image rm "$tag" >/dev/null || true' EXIT
git -C "$repo" archive "$revision" | docker run --rm -i --network none \
  --mount "type=bind,src=$here/compile-runtime.sh,dst=/compile.sh,readonly" \
  --entrypoint /bin/bash "$tag" /compile.sh
python3 "$here/package-c4.py" "$(dirname "$PWD")"
bundle=$PWD/output/20.8-carrot-k9
digest=$(sha256sum "$bundle/agnos.json" | cut -d' ' -f1)
python3 "$here/check-bundle.py" "$bundle" "$digest"
echo "C4_MANIFEST_SHA256=$digest"
