"""Build a native Rust updater bundle from verified K9 C4 build output."""
import hashlib
import json
import lzma
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

VERSION = "20.8-carrot-k9"
BASE = Path(__file__).with_name("openpilot-v1.0.json")
# commaai/openpilot v1.0, 8773a6b3f7a92479638e2e97829a10d067f61e27
BASE_SHA = "71cdcf57409d967fa585c29ad9448483255b821e9cf85170dfc1c25fa49bc806"


def package(work):
    builder = work / "builder"
    output = builder / "output"
    if (builder / "VERSION").read_text().strip() != VERSION:
        raise ValueError("wrong AGNOS build")
    if hashlib.sha256(BASE.read_bytes()).hexdigest() != BASE_SHA:
        raise ValueError("unexpected v1.0 reference manifest")
    if not __debug__:
        raise RuntimeError("the pinned Carrot image parser requires assertions")
    donor = work / "donor"
    # Use the pinned source even if the donor working tree has been edited.
    src = subprocess.check_output(["git", "-C", donor, "show",
        "f5b3f77e59f1917f95e0752630ca08050463eede:scripts/package_carrot_agnos.py"])
    subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=output, check=True)
    dest = output / VERSION
    if dest.exists():
        raise FileExistsError(dest)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        script = Path(tmp) / "carrot.py"
        script.write_bytes(src)
        api = runpy.run_path(str(script))
        bundle = Path(tmp) / VERSION
        cache = bundle / "cache"
        cache.mkdir(parents=True)
        boot = api["package_boot"](output / "boot.img", cache, "c3x-c4", "cache:")
        system = api["package_system"](output / "system.img", cache, "cache:")
        if boot["size"] <= 0 or system["size"] != 4500 * 1024 * 1024:
            raise ValueError("unexpected boot or expanded system size")
        # Require actual slot contents during verification, not only a hash marker.
        system["full_check"] = True
        for item in (boot, system):
            old = cache / Path(item["url"]).name
            subprocess.run(["xz", "-t", old], check=True)
            name = f'{item["name"]}-{item["compressed_hash"]}.img.xz'
            old.rename(cache / name)
            item["url"] = "cache:/" + name
        manifest = api["compose_manifest"](BASE, boot, system)
        # Resolve the five official firmware images on the build host.
        # No network fetch is allowed once a device begins staging.
        for item in manifest[:5]:
            image = Path(tmp) / (item["name"] + ".xz")
            subprocess.run(["curl", "-fsSL", "--proto", "=https", "--retry", "3",
                            "--max-time", "180", "-o", image, item["url"]], check=True)
            with lzma.open(image) as f:
                raw = f.read(item["size"] + 1)
            if len(raw) != item["size"] or hashlib.sha256(raw).hexdigest() != item["hash_raw"]:
                raise ValueError("official partition hash mismatch")
            digest = api["checksum"](image)
            name = f'{item["name"]}-{digest}.img.xz'
            item.update(compressed_hash=digest, compressed_size=image.stat().st_size, url="cache:/" + name)
            image.rename(cache / name)
        (bundle / "agnos.json").write_text(json.dumps(manifest, indent=2) + "\n")
        (bundle / "VERSION").write_text(VERSION + "\n")
        with (bundle / "SHA256SUMS").open("w") as out:
            for p in sorted(bundle.rglob("*")):
                if p.is_file() and p.name != "SHA256SUMS":
                    print(api["checksum"](p), " " + str(p.relative_to(bundle)), file=out)
        subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=bundle, check=True)
        os.rename(bundle, dest)
    print(dest)


if __name__ == "__main__":
    package(Path(sys.argv[1]).resolve())
