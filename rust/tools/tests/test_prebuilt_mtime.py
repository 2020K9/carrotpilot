#!/usr/bin/env python3
"""Tests for rust/tools/prebuilt_mtime.py (server build cache mtimes).

A fresh GitHub runner checkout gives every file the checkout time. The script
must set unchanged files and directories back to an old fixed mtime so cargo
reuses the cached rust/target, while a changed file - including a Jetson host
pin (host_release.json, springbok_host_release.json, noo-release.json) - and every directory
above it keep the checkout time so the affected crate is compiled again.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "prebuilt_mtime.py"
OLD = 1577836800  # 2020-01-01 UTC, same constant as the script


def mtime(path):
  return int(os.stat(path).st_mtime)


class MtimeCache(unittest.TestCase):
  def setUp(self):
    tmp = tempfile.mkdtemp(prefix="mtime-test.")
    self.addCleanup(shutil.rmtree, tmp, True)
    self.root = Path(tmp) / "repo"
    self.root.mkdir()
    # The index lives next to the checkout, like rust/target in the real repo.
    self.index = Path(tmp) / "prebuilt-source-index"
    self.git("init", "-q")
    self.git("config", "user.name", "t")
    self.git("config", "user.email", "t@t")
    for rel, body in [
      ("rust/crates/jetlink/data/host_release.json", "manifest-host\n"),
      ("rust/crates/jetlink/data/springbok_host_release.json", "manifest-springbok\n"),
      ("rust/crates/jetlink/data/noo-release.json", "manifest-noo\n"),
      ("rust/crates/jetlink/src/lib.rs", "pub fn lib() {}\n"),
      ("rust/crates/card/src/lib.rs", "pub fn card() {}\n"),
      ("rust/vendor/a.rs", "pub fn vendored() {}\n"),
      ("docs/readme.md", "docs\n"),
      ("docs/other.md", "more docs\n"),
      ("openpilot/foo.py", "x = 1\n"),
    ]:
      path = self.root / rel
      path.parent.mkdir(parents=True, exist_ok=True)
      path.write_text(body)
    self.git("add", "-A")
    self.git("commit", "-qm", "base")
    self.store_index()

  def git(self, *args):
    return subprocess.check_output(["git", "-C", str(self.root), *args], text=True).strip()

  def store_index(self):
    # git ls-files -s -z is exactly what prebuild_arm64.sh records.
    data = subprocess.check_output(["git", "-C", str(self.root), "ls-files", "-s", "-z"])
    self.index.write_bytes(data)

  def checkout_time(self, when):
    # A fresh checkout: every file and directory gets the checkout time.
    for path in [self.root / "rust", self.root / "rust/crates", self.root / "rust/crates/card",
                 self.root / "rust/crates/card/src", self.root / "rust/vendor"]:
      if path.is_dir():
        os.utime(path, (when - 5, when - 5))
    for path in self.root.rglob("*"):
      if path.is_file() or path.is_dir():
        os.utime(path, (when, when), follow_symlinks=False)

  def run_script(self):
    result = subprocess.run([sys.executable, "-I", str(SCRIPT), str(self.root), str(self.index)],
                            capture_output=True, text=True)
    self.assertEqual(result.returncode, 0, result.stderr)
    return result.stdout

  def test_unchanged_sources_and_directories_go_back_to_old(self):
    when = 1_750_000_000
    self.checkout_time(when)
    out = self.run_script()
    self.assertIn("0 changed entries", out)
    for rel in ["rust/crates/jetlink/data/host_release.json",
                "rust/crates/jetlink/data/springbok_host_release.json",
                "rust/crates/jetlink/data/noo-release.json",
                "rust/crates/jetlink/src/lib.rs", "rust/crates/card/src/lib.rs",
                "rust/vendor/a.rs", "docs/readme.md", "openpilot/foo.py"]:
      self.assertEqual(mtime(self.root / rel), OLD, rel)
    for rel in ["rust/crates/jetlink/data", "rust/crates/jetlink", "rust/crates/card",
                "rust/crates", "rust/vendor", "docs"]:
      self.assertEqual(mtime(self.root / rel), OLD, rel)

  def test_changed_jetson_pin_keeps_checkout_time(self):
    when = 1_750_000_000
    self.store_index()
    pin = self.root / "rust/crates/jetlink/data/host_release.json"
    pin.write_text("manifest-host-v2\n")
    self.git("add", "-A")
    self.git("commit", "-qm", "new host pin")
    # The pinned blob changed: git ls-files -s shows a different entry.
    before = subprocess.check_output(["git", "-C", str(self.root), "rev-parse", "HEAD^:rust/crates/jetlink/data/host_release.json"])
    after = subprocess.check_output(["git", "-C", str(self.root), "rev-parse", "HEAD:rust/crates/jetlink/data/host_release.json"])
    self.assertNotEqual(before, after)
    self.checkout_time(when)
    out = self.run_script()
    self.assertIn("1 changed entries", out)
    # The changed pin and its directories keep the checkout time, so cargo
    # sees the source newer than the cached jetlinkd-rs output and rebuilds it.
    self.assertEqual(mtime(pin), when)
    for rel in ["rust/crates/jetlink/data", "rust/crates/jetlink", "rust/crates"]:
      self.assertEqual(mtime(self.root / rel), when, rel)
    # Everything else is set back and stays a cache hit.
    self.assertEqual(mtime(self.root / "rust/crates/jetlink/data/springbok_host_release.json"), OLD)
    self.assertEqual(mtime(self.root / "rust/crates/jetlink/src/lib.rs"), OLD)
    self.assertEqual(mtime(self.root / "rust/crates/card/src/lib.rs"), OLD)
    self.assertEqual(mtime(self.root / "rust/crates/card"), OLD)
    self.assertEqual(mtime(self.root / "docs/readme.md"), OLD)

  def test_changed_springbok_pin_and_new_file(self):
    when = 1_750_000_000
    pin = self.root / "rust/crates/jetlink/data/springbok_host_release.json"
    pin.write_text("manifest-springbok-v2\n")
    new = self.root / "rust/crates/newcrate/src/lib.rs"
    new.parent.mkdir(parents=True, exist_ok=True)
    new.write_text("pub fn new() {}\n")
    self.git("add", "-A")
    self.git("commit", "-qm", "new springbok pin and crate")
    self.checkout_time(when)
    out = self.run_script()
    self.assertIn("2 changed entries", out)
    self.assertEqual(mtime(pin), when)
    self.assertEqual(mtime(new), when)
    self.assertEqual(mtime(self.root / "rust/crates/newcrate/src"), when)
    self.assertEqual(mtime(self.root / "rust/crates/newcrate"), when)
    # The unchanged host pin is reset even though they share a directory.
    self.assertEqual(mtime(self.root / "rust/crates/jetlink/data/host_release.json"), OLD)
    self.assertEqual(mtime(self.root / "rust/crates/card/src/lib.rs"), OLD)

  def test_changed_noo_release_pin_keeps_checkout_time(self):
    when = 1_750_000_000
    pin = self.root / "rust/crates/jetlink/data/noo-release.json"
    pin.write_text("manifest-noo-v2\n")
    self.git("add", "-A")
    self.git("commit", "-qm", "sync noo-release pin")
    self.checkout_time(when)
    out = self.run_script()
    self.assertIn("1 changed entries", out)
    self.assertEqual(mtime(pin), when)
    for rel in ["rust/crates/jetlink/data", "rust/crates/jetlink", "rust/crates"]:
      self.assertEqual(mtime(self.root / rel), when, rel)
    self.assertEqual(mtime(self.root / "rust/crates/jetlink/data/host_release.json"), OLD)
    self.assertEqual(mtime(self.root / "rust/crates/jetlink/data/springbok_host_release.json"), OLD)

  def test_removed_file_marks_its_directory(self):
    when = 1_750_000_000
    self.git("rm", "-q", "docs/readme.md")
    self.git("commit", "-qm", "remove a doc")
    self.checkout_time(when)
    out = self.run_script()
    self.assertIn("1 changed entries", out)
    self.assertEqual(mtime(self.root / "docs"), when)
    self.assertEqual(mtime(self.root / "docs/other.md"), OLD)
    self.assertEqual(mtime(self.root / "rust/crates/card/src/lib.rs"), OLD)

  def test_bad_arguments(self):
    result = subprocess.run([sys.executable, "-I", str(SCRIPT), str(self.root)],
                            capture_output=True, text=True)
    self.assertEqual(result.returncode, 2)


if __name__ == "__main__":
  unittest.main()
