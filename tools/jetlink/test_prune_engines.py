"""Model switches/soft resets must not pile up engines, build folders, ORT caches or half downloads (대감님 12/01 07:43)."""
import json
import os
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import update_host as update

A, B, C, P = 'a' * 64, 'b' * 64, 'c' * 64, 'd' * 64
WHEEL = '4ebe6a89' + '0' * 56
TRT = '.trt10.3.0.orin.plan'


@pytest.fixture
def host(tmp_path, monkeypatch):
  root = tmp_path / 'opt'
  monkeypatch.setattr(update, 'ROOT', root)
  monkeypatch.setattr(update, 'PROTECTED_MARKER', tmp_path / 'protected.json')
  (update.PROTECTED_MARKER).write_text(json.dumps({'preloaded_model': {'sha256': P, 'size': 1}}))
  release = root / 'releases' / ('1' * 40)
  (release / 'tools/jetlink').mkdir(parents=True)
  (release / 'SOURCE_COMMIT').write_text('1' * 40)
  (release / 'tools/jetlink/ort_runtime_release.json').write_text(json.dumps(
    {'version': '1.23.0', 'wheel': {'sha256': WHEEL}}))
  (root / 'current').symlink_to(release)
  (root / 'updates').mkdir()
  (root / 'updates/active.json').write_text(json.dumps(
    {'source_commit': '1' * 40, 'model': {'sha256': A, 'size': 1}, 'previous_release': None}))
  (root / 'updates/previous-active.json').write_text(json.dumps({'source_commit': '1' * 40, 'model': {'sha256': B, 'size': 1}}))
  (root / 'cache/models').mkdir(parents=True)
  (root / 'cache/engines').mkdir()
  (root / 'cache/k9_ortgpu').mkdir()
  for sha in (A, B, C, P):
    (root / 'cache/models' / (sha[:16] + '.onnx')).write_bytes(b'x')
  return root


def engine(root, sha, tag=TRT):
  plan = root / 'cache/engines' / (sha[:16] + tag)
  if tag.endswith('.ortcache'):
    plan.mkdir()
    (plan / 'model.onnx').write_bytes(b'o')
  else:
    plan.write_bytes(b'p')
  meta = plan.with_suffix('.json')
  meta.write_text('{}')
  return plan, meta


def names(path):
  return sorted(p.name for p in path.iterdir())


def test_switch_keeps_current_previous_preloaded_engines_drops_others(host):
  kept = [engine(host, s) for s in (A, B, P)]
  old = engine(host, C)
  update.prune()
  for plan, meta in kept:
    assert plan.is_file() and meta.is_file()
  assert not old[0].exists() and not old[1].exists()
  assert names(host / 'cache/models') == sorted(s[:16] + '.onnx' for s in (A, B, P))


def test_ort_cache_only_current_version_and_runtime(host):
  current = engine(host, A, '.ort1.23.0.cuda-Orin.ortcache')
  stale = engine(host, A, '.ort1.22.0.cuda-Orin.ortcache')
  (host / 'cache/k9_ortgpu' / WHEEL[:16]).mkdir()
  (host / 'cache/k9_ortgpu' / ('e' * 16)).mkdir()
  (host / 'cache/k9_ortgpu' / ('e' * 16 + '.whl')).write_bytes(b'w')
  (host / 'cache/k9_ortgpu' / '.unpack-xyz').mkdir()
  update.prune()
  assert current[0].is_dir() and current[1].is_file()
  assert not stale[0].exists() and not stale[1].exists()
  assert names(host / 'cache/k9_ortgpu') == [WHEEL[:16]]


def test_stale_build_folders_removed_but_not_while_building(host):
  (host / 'cache/engines/tmpcyfodibd').mkdir()
  (host / 'cache/engines/tmpmc9hbhun').mkdir()
  (host / 'cache/k9_ortgpu/.unpack-1').mkdir()
  update.prune_engines({A[:16]}, (set(), True))
  update.clean_partial((set(), True))
  assert names(host / 'cache/engines') == ['tmpcyfodibd', 'tmpmc9hbhun']
  assert names(host / 'cache/k9_ortgpu') == ['.unpack-1']
  update.prune_engines({A[:16]}, (set(), False))
  update.clean_partial((set(), False))
  assert names(host / 'cache/engines') == []
  assert names(host / 'cache/k9_ortgpu') == []


def test_open_or_loaded_artifacts_are_never_removed(host):
  plan, meta = engine(host, C)
  build = host / 'cache/engines/tmpbuild'
  build.mkdir()
  (build / 'x.plan').write_bytes(b'')
  part = host / 'updates' / ('2' * 40 + '.tar.part')
  part.write_bytes(b'half')
  used = {str(plan.resolve()), str((build / 'x.plan').resolve()), str(part.resolve())}
  update.prune_engines({A[:16]}, (used, False))
  update.clean_partial((used, False))
  assert plan.is_file() and build.is_dir() and part.is_file()
  assert not meta.exists()  # the sidecar of an unkept model is not open: it goes


def test_symlinks_and_outside_paths_are_refused(host, tmp_path):
  outside = tmp_path / 'outside'
  outside.mkdir()
  victim = outside / (C[:16] + TRT)
  victim.write_bytes(b'keep')
  (host / 'cache/engines' / (C[:16] + '.trt10.3.0.orin.json')).symlink_to(victim)
  (host / 'cache/engines/tmpout').symlink_to(outside)
  (host / 'cache/k9_ortgpu' / ('e' * 16)).symlink_to(outside)
  (outside / 'x.part').write_bytes(b'')
  (host / 'updates/y.part').symlink_to(outside / 'x.part')
  update.prune()
  assert victim.read_bytes() == b'keep' and (outside / 'x.part').exists()
  assert (host / 'cache/engines/tmpout').is_symlink()
  assert (host / 'cache/k9_ortgpu' / ('e' * 16)).is_symlink()


def test_symlinked_engine_directory_is_left_alone(host, tmp_path):
  elsewhere = tmp_path / 'elsewhere'
  elsewhere.mkdir()
  (elsewhere / (C[:16] + TRT)).write_bytes(b'p')
  (host / 'cache/engines').rmdir()
  (host / 'cache/engines').symlink_to(elsewhere)
  update.prune()
  assert names(elsewhere) == [C[:16] + TRT]


def test_half_downloads_and_unpack_leftovers_cleaned(host):
  (host / 'updates' / ('2' * 40 + '.tar.part')).write_bytes(b'half')
  (host / 'cache/models' / ('f' * 16 + '.part')).write_bytes(b'half')
  (host / 'cache/k9_ortgpu' / (WHEEL[:16] + '.part')).write_bytes(b'half')
  (host / 'releases' / 'update-abc').mkdir()
  removed = update.clean_partial((set(), False))
  assert len(removed) == 3
  assert not list((host / 'updates').glob('*.part'))
  assert (host / 'releases/update-abc').is_dir()  # a staging folder stays (existing contract)
  assert (host / 'releases' / ('1' * 40)).is_dir()


def test_no_ort_in_current_release_drops_ort_caches(host):
  (host / 'current/tools/jetlink/ort_runtime_release.json').unlink()
  ortc = engine(host, A, '.ort1.23.0.cuda-Orin.ortcache')
  trt = engine(host, A)
  (host / 'cache/k9_ortgpu' / WHEEL[:16]).mkdir()
  update.prune()
  assert not ortc[0].exists() and trt[0].is_file()
  assert names(host / 'cache/k9_ortgpu') == []


def test_unreadable_ort_release_keeps_runtimes(host):
  (host / 'current/tools/jetlink/ort_runtime_release.json').write_text('{bad')
  (host / 'cache/k9_ortgpu' / ('e' * 16)).mkdir()
  update.prune()
  assert names(host / 'cache/k9_ortgpu') == ['e' * 16]


def test_unknown_process_table_deletes_nothing_new(host, monkeypatch):
  monkeypatch.setattr(update, 'open_paths', lambda proc=None: None)
  old = engine(host, C)
  (host / 'updates/z.part').write_bytes(b'')
  update.prune()
  assert old[0].is_file() and (host / 'updates/z.part').exists()


def test_open_paths_sees_own_children_fd(tmp_path):
  target = tmp_path / 'held.plan'
  target.write_bytes(b'')
  import subprocess
  child = subprocess.Popen([sys.executable, '-c', f'f=open({str(target)!r});import time;time.sleep(30)'])
  try:
    import time
    for _ in range(100):
      state = update.open_paths()
      if state is not None and str(target) in state[0]:
        break
      time.sleep(.05)
    assert state is not None and str(target) in state[0]
  finally:
    child.kill()
    child.wait()
