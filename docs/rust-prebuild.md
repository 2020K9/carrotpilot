# Comma runtime prebuild

An update that pulls a new commit normally ends in a Rust compile on the comma
(5–15 minutes for the first one, 1–2 minutes when only a crate changed). This
publishes the same binaries from GitHub Actions instead, so the comma downloads
one archive and is done in about half a minute.

- `.github/workflows/rust-prebuild-arm64.yml` — builds on `ubuntu-24.04-arm`
  when `rust/crates/**`, `rust/Cargo.*`, `rust/ci/**` or `device-inputs/**`
  change on `rust`, and on demand (`gh workflow run rust-prebuild-arm64.yml
  --ref rust`). It publishes the release `rust-prebuilt-<commit>`, keeps the
  newest six, and writes the size summary into the run page.
- `rust/tools/prebuild_arm64.sh` — the build itself. It unpacks the commit's own
  `device-inputs/sdk` and `assets`, sources the same
  `rust/tools/device_toolchain.sh` the device uses, runs the same eleven build
  groups from `rust/ci/runtime/build-args.json`, and writes
  `rust-prebuilt-<commit>.tar.zst`, `.tar.gz` and `.json` (a manifest).
- `rust/tools/device_prebuild.sh` — the device side, called by
  `rust/tools/device_build.sh` right before the local compile.
- `rust/tools/tests/test_device_prebuild.sh` — the device side against a fake
  checkout, manifest and bundle, with no network except a local release host
  (20 checks).

## What the device checks before it trusts a download

`rust/bin` is only written after all of this passes; anything else returns a
non-zero code and the normal cargo build runs exactly as before.

| check | why |
|---|---|
| manifest exists for this commit (`404` means "not built yet") | a set belongs to one commit |
| `commit`, `arch` (`aarch64`) and `os` (`/VERSION`) match | never mix a 20.8 set into 19.8 |
| the 88 names equal this commit's `build-args.json` | no extra ffmpeg/openssl or missing binary |
| archive size and sha256, then every file's size and sha256 | a half-finished or swapped upload never lands |
| `glibc`/`libstdc++` of the set ≤ the rootfs | a newer library requirement would fail at start |
| `ldd` finds no missing library on the device | the only place where every library exists |
| the `rust/` tree has no local changes, HEAD still matches | a dirty checkout is not this commit |
| if this commit has no set, the last five ancestors whose difference to it is only `docs/`, `*.md` or `rust/tools/` | a docs-only commit cannot change a binary |
| free space for the archive plus the unpacked set | never fill `/data` |

A download that stays below 1 MB/s for 20 s is abandoned: on such a link
compiling locally is faster. Offline, a missing release or a hash mismatch cost
a few seconds.

Right after boot wifi and DNS attach a moment behind the build script, and
`curl` fails at once with `Could not resolve host` (http code `000`). That is
not "no release published", so the manifest lookup is retried every 1 s for up
to 20 s (`--network-wait` / `--network-interval`) until GitHub answers. A
network that is already up answers the first request and nothing is waited;
after 20 s without an answer the script exits 5 and the local cargo build runs
as before.

## Measured (2026-12-18, `rust` 00b9bac5, release `rust-prebuilt-00b9bac5d4da`)

| item | value |
|---|---|
| runner | `ubuntu-24.04-arm`, 4 vCPU, gcc 13.3.0, glibc 2.39, SDK rustc 1.94.0 |
| build time | **23 minutes** (11 groups, `-j 3`, clean workspace) |
| binaries | **88**, 682.8 MB in `rust/bin` after unpacking |
| `rust/bin/lib` (already on the device from `assets`) | 54 files, 146.3 MB, not shipped |
| `rust-prebuilt-<commit>.tar.zst` | **216.4 MB** |
| `rust-prebuilt-<commit>.tar.gz` | **254.3 MB** |
| manifest | 27 KB |
| ABI the binaries need | glibc ≤ 2.39, GLIBCXX ≤ 3.4.30, CXXABI ≤ 1.3.9 |
| install on a device-like host (x86, no zstd, so the `.tar.gz` path) | 254 MB downloaded in 41 s, verified and installed in 54 s; the 88 files then matched the manifest byte for byte |

The largest binaries are `openpilot-carrot-server` (32.7 MB), `openpilot-ui`
(25.4 MB) and `openpilot-cluster` (22.5 MB); the median is 7.3 MB.

## Limits and next steps

- 216 MB is the whole runtime, every commit. On a fast link that is 10–20 s; on
  a slow one the speed guard hands the work back to `cargo`. Shipping only the
  binaries a commit changed (a delta against the last set) is the obvious way
  to make it 5–20 MB.
- The binaries are built for the AGNOS that `/VERSION` names. A rootfs older
  than glibc 2.39 refuses them by design and compiles locally.
- `rust/bin/lib` comes from `device-inputs/assets` and is already on every
  device, so it is not part of the archive; the manifest records its 54 files
  and digests for reference.
