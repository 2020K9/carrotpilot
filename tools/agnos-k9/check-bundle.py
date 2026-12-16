"""Read-only validation before handing a C4 bundle to the native AGNOS updater."""
import hashlib
import json
from pathlib import Path
import sys


def check(bundle, expected):
    manifest = bundle / "agnos.json"
    if hashlib.sha256(manifest.read_bytes()).hexdigest() != expected:
        raise ValueError("manifest digest does not match build output")
    if (bundle / "VERSION").read_text().strip() != "20.8-carrot-k9":
        raise ValueError("wrong bundle version")
    base = json.loads(Path(__file__).with_name("openpilot-v1.0.json").read_text())
    parts = json.loads(manifest.read_text())
    if len(parts) != 7:
        raise ValueError("wrong C4 base partitions")
    for reference, part in zip(base, parts, strict=True):
        name = reference["name"]
        if name not in ("boot", "system"):
            if any(part.get(k) != v for k, v in reference.items() if k != "url"):
                raise ValueError(f"unexpected firmware reference for {name}")
        digest = part["compressed_hash"]
        if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise ValueError("invalid compressed digest")
        file = bundle / "cache" / f"{name}-{digest}.img.xz"
        if (part["name"] != name or part["url"] != "cache:/" + file.name
                or part["has_ab"] is not True or part["full_check"] is not True
                or part["sparse"] is not (name == "system") or part["size"] <= 0
                or (name == "system" and part["size"] != 4500 * 1024 * 1024)
                or file.is_symlink() or not file.is_file()
                or file.stat().st_size != part["compressed_size"]):
            raise ValueError(f"unexpected {name} metadata")
        h = hashlib.sha256()
        with file.open("rb") as reader:
            for data in iter(lambda: reader.read(1024 * 1024), b""):
                h.update(data)
        if h.hexdigest() != digest:
            raise ValueError(f"{name} checksum mismatch")
    print("C4 bundle validated. No slot changed.")


if __name__ == "__main__":
    check(Path(sys.argv[1]), sys.argv[2])
