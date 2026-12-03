"""Jcd210 onnxruntime-gpu leftovers go away on the next prune; nothing else does (대감님 12/03 16:49)."""
import json
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import install_updates
import update_host as update

JCD = '4b400f5e2f52c5288a9f13ea6f54e4c02578034b'
INTERRUPTED = '984b0dd7f2272cf63f5854e69feb625d75dda52a'
CUR = '2fcaaae9' + '0' * 32
A = '01effc' + 'a' * 58  # current model; its engine must stay
ENGINE_01 = A[:16] + '.trt10.3.0.orin.plan'


@pytest.fixture
def host(tmp_path, monkeypatch):
  root = tmp_path / 'opt'
  monkeypatch.setattr(update, 'ROOT', root)
  monkeypatch.setattr(update, 'PROTECTED_MARKER', tmp_path / 'protected.json')
  release = root / 'releases' / CUR
  (release / 'tools/jetlink').mkdir(parents=True)
  (root / 'current').symlink_to(release)
  (root / 'updates').mkdir()
  (root / 'updates/active.json').write_text(json.dumps(
    {'source_commit': CUR, 'model': {'sha256': A, 'size': 1}, 'previous_release': JCD}))
  (root / 'updates/interrupted.json').write_text(json.dumps({'source_commit': INTERRUPTED}))
  for name in ('k9_ortgpu', 'k9_ortgpu_1129'):
    (root / 'cache' / name / 'lib').mkdir(parents=True)
    (root / 'cache' / name / 'lib/libonnxruntime.so').write_bytes(b'x')
  (root / 'cache/engines').mkdir()
  (root / 'cache/engines' / ENGINE_01).write_bytes(b'p')
  (root / 'cache/models').mkdir()
  (root / 'cache/models' / (A[:16] + '.onnx')).write_bytes(b'm')
  (root / 'updater').mkdir()
  (root / 'updater/release-signing-public.pem').write_text('key')
  return root


def test_prune_removes_jcd210_leftovers_only(host):
  update.prune()
  assert not (host / 'cache/k9_ortgpu').exists()
  assert not (host / 'cache/k9_ortgpu_1129').exists()
  assert not (host / 'updates/interrupted.json').exists()
  active = json.loads((host / 'updates/active.json').read_text())
  assert active == {'source_commit': CUR, 'model': {'sha256': A, 'size': 1}, 'previous_release': None}
  assert (host / 'cache/engines' / ENGINE_01).is_file()
  assert (host / 'releases' / CUR).is_dir() and (host / 'current').resolve().name == CUR
  assert (host / 'updater/release-signing-public.pem').read_text() == 'key'
  assert (host / 'cache/models' / (A[:16] + '.onnx')).is_file()


def test_other_interrupted_and_previous_release_are_kept(host):
  other = '5' * 40
  (host / 'updates/interrupted.json').write_text(json.dumps({'source_commit': other}))
  (host / 'updates/active.json').write_text(json.dumps(
    {'source_commit': CUR, 'model': {'sha256': A, 'size': 1}, 'previous_release': other}))
  update.clean_jcd210((set(), False))
  assert json.loads((host / 'updates/interrupted.json').read_text()) == {'source_commit': other}
  assert json.loads((host / 'updates/active.json').read_text())['previous_release'] == other


def test_nothing_while_building_open_or_running_jcd210(host):
  used = {str((host / 'cache/k9_ortgpu/lib/libonnxruntime.so').resolve())}
  update.clean_jcd210((used, False))
  assert (host / 'cache/k9_ortgpu').is_dir() and not (host / 'cache/k9_ortgpu_1129').exists()
  update.clean_jcd210((set(), True))
  assert (host / 'cache/k9_ortgpu').is_dir()
  # Running release is the Jcd210 one: touch nothing at all.
  jcd = host / 'releases' / JCD
  jcd.mkdir()
  (host / 'current').unlink()
  (host / 'current').symlink_to(jcd)
  (host / 'updates/interrupted.json').write_text(json.dumps({'source_commit': INTERRUPTED}))
  assert update.clean_jcd210((set(), False)) == []
  assert (host / 'cache/k9_ortgpu').is_dir() and (host / 'updates/interrupted.json').is_file()


def test_symlinked_leftover_is_refused(host, tmp_path):
  outside = tmp_path / 'outside'
  outside.mkdir()
  (outside / 'keep').write_bytes(b'k')
  import shutil
  shutil.rmtree(host / 'cache/k9_ortgpu')
  (host / 'cache/k9_ortgpu').symlink_to(outside)
  update.clean_jcd210((set(), False))
  assert (host / 'cache/k9_ortgpu').is_symlink() and (outside / 'keep').is_file()


def test_installed_updater_without_cleanup_is_refreshed(tmp_path):
  runtime = tmp_path / 'rt'
  (runtime / 'updater').mkdir(parents=True)
  (runtime / 'current/tools/jetlink').mkdir(parents=True)
  src = (Path(__file__).parent / 'update_host.py').read_bytes()
  boot = (Path(__file__).parent / 'boot_update.py').read_bytes()
  (runtime / 'current/tools/jetlink/update_host.py').write_bytes(src)
  (runtime / 'current/tools/jetlink/boot_update.py').write_bytes(boot)
  (runtime / 'updater/boot_update.py').write_bytes(boot)
  (runtime / 'updater/update_host.py').write_bytes(src.replace(b'\nJCD210_CLEANUP = 1\n', b'\n'))
  assert install_updates.updater_needs_refresh(runtime)
  (runtime / 'updater/update_host.py').write_bytes(src)
  assert not install_updates.updater_needs_refresh(runtime)
