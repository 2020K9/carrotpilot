"""2026-12-02: candidate probe uses the server's per-model backend; rejected candidates
start the previous release; the installed boot gate is refreshed to get that behaviour."""
from pathlib import Path
import json
import sys

import pytest

sys.path[:0] = [str(Path(__file__).parent), str(Path(__file__).resolve().parents[2] / 'third_party/jetlink')]
import boot_update as boot
import k9_ort_models as k9
import update_host as update
from test_update_host import manifest

ORT = 'f' * 64
TRT = 'e' * 64


class Base:
  def __init__(self, root, backend):
    self.root, self.backend = Path(root), backend
    self.engines = self.root / 'engines'

  def key(self, sha):
    return sha[:16] + '.trt'

  def entry(self, sha):
    return (self.engines / (self.key(sha) + '.plan'), None)

  def _validate_sha256(self, sha):
    assert len(sha) == 64


class Trt:
  name = 'trt'
  suffix = '.plan'


class Ort:
  name = 'ort'


def test_engine_cache_routes_ort_models_like_server(tmp_path, monkeypatch):
  cache = k9.engine_cache(Base, tmp_path, Trt(), models={ORT})
  assert isinstance(cache.backend, k9.RoutedBackend)
  monkeypatch.setattr(cache, 'ort_tag', lambda: 'ort1.23.0.cuda-x')
  assert str(cache.entry(ORT).path).endswith(k9.ORT_SUFFIX)
  assert cache.entry(TRT)[0].name.endswith('.plan')
  assert type(k9.engine_cache(Base, tmp_path, Trt(), models=())) is Base
  assert type(k9.engine_cache(Base, tmp_path, Ort(), models={ORT})) is Base


def test_server_install_uses_same_engine_cache(tmp_path, monkeypatch):
  server = type('S', (), {'EngineCache': Base})
  monkeypatch.setattr(k9, 'ort_models', lambda *a: frozenset({ORT}))
  k9.install(server)
  assert isinstance(server.EngineCache(tmp_path, Trt()).backend, k9.RoutedBackend)
  assert type(server.EngineCache(tmp_path, None)) is Base


def test_probe_builds_its_cache_through_per_model_routing():
  source = (Path(__file__).parent / 'probe_release.py').read_text()
  assert 'engine_cache(EngineCache, Path(sys.argv[1]), TrtBackend())' in source
  assert 'EngineCache(Path(sys.argv[1]), TrtBackend())' not in source.replace(
      'engine_cache(EngineCache, Path(sys.argv[1]), TrtBackend())', '')


@pytest.fixture
def env(tmp_path, monkeypatch):
  monkeypatch.setattr(update, 'ROOT', tmp_path)
  monkeypatch.setattr(update, 'PROTECTED_MARKER', tmp_path / 'no-protection')
  monkeypatch.setattr(update, 'verify_signature', lambda _: None)
  monkeypatch.setattr(boot, 'READY', tmp_path / 'ready')
  monkeypatch.setattr(boot, 'STATUS', tmp_path / 'status')
  monkeypatch.setattr(boot, 'BOOT_ID', tmp_path / 'boot-id')
  boot.BOOT_ID.write_text('boot1')
  (tmp_path / 'current').mkdir()
  (tmp_path / 'current/SOURCE_COMMIT').write_text('d' * 40)
  (tmp_path / 'boot-update-required').write_text('prior-boot')
  return tmp_path


def test_probe_failure_after_stop_restarts_previous_release(env, monkeypatch):
  calls = []
  monkeypatch.setattr(update, 'stage_manifest', lambda *a, **k: None)
  def activate():  # probe rejected: current stays on the previous release
    calls.append('activate')
  monkeypatch.setattr(update, 'activate', activate)
  monkeypatch.setattr(boot.subprocess, 'run', lambda command, **k: calls.append(command))
  gate = boot.Gate()
  gate.select(manifest())
  gate.tick()
  gate.worker.join(1)
  assert calls[0][:2] == ['systemctl', 'stop'] and calls[1] == 'activate'
  assert 'Candidate validation failed' in gate.error
  gate.tick()
  assert gate.done and gate.state == 'failed'
  assert json.loads(boot.READY.read_text()) == {'boot_id': 'boot1', 'source_commit': 'd' * 40}
  assert boot.runtime_ready()
  assert len([c for c in calls if c != 'activate']) == 1  # no retry loop after rejection


def test_network_wait_still_does_not_start_previous_release(env, monkeypatch):
  import urllib.error
  def offline(*a, **k):
    raise urllib.error.URLError('offline')
  monkeypatch.setattr(update, 'stage_manifest', offline)
  monkeypatch.setattr(boot.subprocess, 'run', lambda *a, **k: pytest.fail('no service change'))
  gate = boot.Gate()
  gate.select(manifest())
  gate.tick()
  gate.worker.join(1)
  gate.tick()
  assert gate.state == 'waiting_internet' and not gate.done and not boot.runtime_ready()


def test_installed_gate_without_restart_marker_is_refreshed(tmp_path):
  import install_updates
  (tmp_path / 'updater').mkdir()
  (tmp_path / 'current/tools/jetlink').mkdir(parents=True)
  host = Path(update.__file__).read_bytes()
  gate = Path(boot.__file__).read_bytes()
  (tmp_path / 'current/tools/jetlink/update_host.py').write_bytes(host)
  (tmp_path / 'current/tools/jetlink/boot_update.py').write_bytes(gate)
  (tmp_path / 'updater/update_host.py').write_bytes(host)
  (tmp_path / 'updater/boot_update.py').write_bytes(gate.replace(b'\nREJECTED_STARTS_PREVIOUS = 1\n', b'\n'))
  assert install_updates.updater_needs_refresh(tmp_path)
  (tmp_path / 'updater/boot_update.py').write_bytes(gate)
  assert not install_updates.updater_needs_refresh(tmp_path)
