# Comma runtime prebuild

An update that pulls a new commit normally ends in a Rust compile on the comma
(5–15 minutes for the first one, 1–2 minutes when only a crate changed). This
publishes the same binaries from GitHub Actions instead, so the comma downloads
only the binaries whose hash differs from its `rust/bin` and is done in seconds.

- `.github/workflows/rust-prebuild-arm64.yml` — builds on `ubuntu-24.04-arm`
  when `rust/crates/**`, `rust/Cargo.*`, `rust/ci/**` or `device-inputs/**`
  change on `rust`, and on demand (`gh workflow run rust-prebuild-arm64.yml
  --ref rust`). It restores the build cache `rust/target` with key
  `rust-20.8-target-<sha>` (`restore-keys: rust-20.8-target-`) and saves it
  after the build (also after a failed compile). It publishes the release
  `rust-prebuilt-<commit>` (draft until every asset is uploaded) holding one
  `<binary>.zst` per binary, the JSON manifest `rust-prebuilt-<commit>.json`
  and the plain SHA-256 manifest `manifest`. After publishing it deletes old
  releases whose tag starts with `rust-prebuilt-`, keeping the newest 20.
  Other releases (`k9-jetlink-host-*`, `k9-springbok-*`, models) are never
  touched.
- `rust/tools/prebuilt_mtime.py` — runs on the runner before compiling. The
  previous successful build stores `git ls-files -s -z` in
  `rust/target/.prebuilt-source-index`. Every file whose Git entry (mode, blob,
  path) is unchanged gets an old fixed mtime, and so does every directory with
  no changed entry below it, so cargo compiles only the changed crates. A
  changed signed Jetson pin (`rust/crates/jetlink/data/host_release.json`,
  `springbok_host_release.json`, `noo-release.json`) has a new blob, keeps the
  checkout time and is recompiled into `jetlinkd-rs`. The index is removed before the build and
  written only after a successful build; a cache saved from a failed build has
  none and rebuilds as before.
- `rust/tools/prebuild_arm64.sh` — the build itself. It unpacks the commit's own
  `device-inputs/sdk` and `assets`, sources the same
  `rust/tools/device_toolchain.sh` the device uses, runs the same eleven build
  groups from `rust/ci/runtime/build-args.json`, sweeps unused outputs with
  `device_sweep_target.py`, and writes `rust-prebuilt-<commit>.json`, `manifest`
  and `rust/bin/<binary>.zst` for all 88 binaries.
- `rust/tools/device_prebuild.sh` — the device side, called by
  `rust/tools/device_build.sh` right before the local compile. It downloads
  only the binaries whose SHA-256 differs from the current `rust/bin`,
  decompresses and verifies each, then replaces them. `--prefetch` downloads
  into `STORE/prebuilt/<commit>` only (`rust/bin` is not touched). Releases
  from before per-binary packaging hold one whole-set archive
  (`tar.zst`/`tar.gz`) in their manifest; those still install through the
  original whole-bundle path, so `--from COMMIT` selecting such a release
  works. `--list` prints the recent sets for the device's AGNOS.
- `rust/tools/device_prebuild_hook.sh` — installed as `.git/hooks/post-merge`
  and `.git/hooks/post-checkout` by `device_build.sh`. After `git pull` or a
  branch checkout it starts `device_prebuild.sh --prefetch` in the background:
  the cache is filled, `rust/bin` is untouched, and the boot choice window and
  local-build consent rule stay exactly as they are. Choosing Install prebuild
  then installs from the cached manifest and binaries at once (no network).
- `rust/tools/tests/test_device_prebuild.sh` — device side tests (68 checks):
  whole-bundle fallback, per-binary partial download (only changed binaries),
  prefetch cache without touching `rust/bin`, offline install from the cache,
  wrong digest, stale embedded Jetson pin, `[skip ci]` pin commits reusing the
  parent set (including offline from the prefetched cache) while a HEAD set
  still wins, hooks, `--from`, `--list`, network wait.
- `rust/tools/tests/test_prebuilt_mtime.py` — server cache mtime tests,
  including changed `host_release.json` / `springbok_host_release.json` /
  `noo-release.json`.

## Choosing on the comma before the build

After `git pull` the comma shows a touch screen before it builds anything
(`device_build.sh` starts `openpilot-text-window --choice SPEC --answer OUT`,
a mode of the existing `openpilot-text-window` binary, so the runtime stays at
88 binaries):

1. **Update install method** — `Install prebuild` or `Local build` on an OS with a
   compiler (`Install prebuild` or `Previous prebuild` on AGNOS 20.8, which has
   none). After 30 s without a touch, or on a runtime built before this mode
   existed, the automatic order runs: prebuilt first, local compile when it
   cannot be used.
2. **Prebuild install failed** (shown only after a touch chose prebuilt) —
   `Retry`, `Previous prebuild` (recent `rust-prebuilt-*` releases for this
   AGNOS from the GitHub releases API, installed with `--from`), `Choose again`
   (back to the first screen) or `Local build`. On an OS with a compiler, a
   60 s timeout stops because a local compile needs an explicit tap. On an OS
   without a compiler (AGNOS 20.8) a failed prebuild (offline, not published
   yet, digest error) goes straight to this screen instead of retrying in a
   silent loop, and a 60 s timeout returns to the first screen; neither Retry
   failing again nor choosing Local build exits the build script, so the comma
   stays on the choice screens instead of rebooting into the same failure.

The choice window and the build spinner show ASCII English text only: the spinner
loads Inter and Pretendard without the Korean display font, so Korean status
text (for example a title in `spinner.status`) would be drawn as `????`.
The choice window fills the whole comma screen: only the title/detail header
and one footer countdown line stay outside the buttons, the buttons take the
rest of the 2160x1080 display (2x2 buttons are about twice the old height), and
their labels and hints use much larger type that shrinks only when a long label
would not fit inside the button.

The chosen set is still validated as below; a previous set additionally has
to name exactly this checkout's 88 binaries and its OS, digests and libraries
must pass. The answer is written to a file the shell reads; the screen itself
never decides anything.

Signed Jetson host pins (`rust/crates/jetlink/data/host_release.json`,
`springbok_host_release.json` and `noo-release.json`, the S2b pin synced to
`host_release.json`) are written by auto-pin or pin-sync commits with `[skip ci]`
and touch nothing else. `device_prebuild.sh` therefore skips over such commits
when it looks for an ancestor's set (its `compatible` check ignores only
`docs/**` and those three pin files; a HEAD release is still tried first). Those
pins are compiled into `jetlinkd-rs` with `include_bytes!`, so the embedded pin
check uses the pins of the commit the set belongs to: a set from an older
commit runs with that commit's pin until a set built for the newer commit is
installed, and a prebuild with pins from any other commit is still refused.
The install records the pin commit as built, and the next boot skips the build
while `jetlinkd-rs` still carries that compatible ancestor's pins (so an
offline boot on a pin commit does not fall back to the failure screen).

## What the device checks before it trusts a download

`rust/bin` is only written after all of this passes; anything else returns a
non-zero code and the normal cargo build runs exactly as before.

| check | why |
|---|---|
| manifest exists for this commit (`404` means "not built yet") | a set belongs to one commit |
| `commit`, `arch` (`aarch64`) and `os` (`/VERSION`) match | never mix a 20.8 set into 19.8 |
| the 88 names equal this commit's `build-args.json` | no extra ffmpeg/openssl or missing binary |
| each `<binary>.zst` decompressed size and sha256 match the manifest | a half-finished or swapped upload never lands |
| whole-bundle release (old layout): archive size and sha256, then every file's size and sha256 | older releases keep working |
| `glibc`/`libstdc++` of the set ≤ the rootfs | a newer library requirement would fail at start |
| `ldd` finds no missing library on the device | the only place where every library exists |
| `jetlinkd-rs` embeds all three signed Jetson pins of the commit its set is for | a stale pin is refused (exit 4) |
| the `rust/` tree has no local changes, HEAD still matches | a dirty checkout is not this commit |
| if this commit has no set, the last 30 ancestors whose difference to it is only `docs/` or the three signed Jetson pin files | a docs-only or `[skip ci]` pin commit cannot change a binary |
| free space for the unpacked binaries | never fill `/data` |

Offline, a missing release or a hash mismatch cost a few seconds. When the
publish hook already prefetched this commit, the cached manifest is used and
the boot install does not need the network at all.

Right after boot wifi and DNS attach a moment behind the build script, and
`curl` fails at once with `Could not resolve host` (http code `000`). That is
not "no release published", so the manifest lookup is retried every 1 s for up
to 20 s (`--network-wait` / `--network-interval`) until GitHub answers. A
network that is already up answers the first request and nothing is waited;
after 20 s without an answer the script exits 5 and the local cargo build runs
as before.

## Measured (2026-12-18, `rust` 00b9bac5, release `rust-prebuilt-00b9bac5d4da`)

The whole-set archive measurements before per-binary packaging; the build and
total binary sizes are unchanged (compressed size is similar, split into 88
assets).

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

- Per-binary assets download only binaries whose hash changed: a docs/small
  change now transfers just the affected binaries (often 1–3 files) instead of
  216 MB. One commit still publishes all 88 `.zst` files for fresh devices
  and `--from`.
- The binaries are built for the AGNOS that `/VERSION` names. A rootfs older
  than glibc 2.39 refuses them by design and compiles locally.
- `rust/bin/lib` comes from `device-inputs/assets` and is already on every
  device, so it is not part of the release; the manifest records its 54 files
  and digests for reference.
