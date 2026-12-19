"""Comma commit change on the Jetson (2026-12-19: keeps_current removed).

A new comma commit must install the new host bundle even when the model hash is the same.
Previously (대감님 11/27 05:43) a commit-only change kept the running release, so a new host
bundle (e.g. HUD fix) never reached the Jetson while the comma's pin said it had.
"""
import hashlib
import json

import pytest

import boot_update as boot
import host_soft_reset as soft
import update_host as update
from test_boot_update import env  # noqa: F401 -- shared filesystem fixture
from test_update_host import manifest

MODEL = b'model-bytes'


def installed_model(root, data=MODEL):
  """Current release d*40 activated with a model whose file lives under its hash."""
  sha = hashlib.sha256(data).hexdigest()
  identity = {'sha256': sha, 'size': len(data)}
  pin = root / 'current' / update.PIN
  pin.parent.mkdir(parents=True)
  pin.write_text(json.dumps({'sha256': sha, 'nbytes': len(data)}))
  (root / 'cache/models').mkdir(parents=True)
  update.model_path(identity).write_bytes(data)
  (root / 'updates').mkdir()
  (root / 'updates/active.json').write_text(json.dumps({'source_commit': 'd' * 40, 'model': identity}))
  return identity


def pin(identity):
  value = manifest()  # source_commit a*40, bundle c*64: a new comma commit and bundle
  value['model'] = dict(value['model'], **identity)
  return value


def test_commit_change_same_model_hash_installs_new_release(env, monkeypatch):
  value = pin(installed_model(env))
  # The same model hash no longer keeps the old commit: the new commit is the selection.
  assert update.selected_commit(value) == 'a' * 40
  assert not hasattr(update, 'keeps_current')
  # Before the new bundle is activated the soft-reset hash check rejects the old release.
  assert soft.verify_release(value, env) == 'bundle sha256 differs'
  calls = []

  def stage(selected, progress):
    calls.append(('download', selected['source_commit']))

  def activate():
    calls.append('activate')
    (env / 'current/SOURCE_COMMIT').write_text('a' * 40)
    (env / 'current/.bundle-sha256').write_text(value['bundle']['sha256'])

  monkeypatch.setattr(update, 'stage_manifest', stage)
  monkeypatch.setattr(update, 'activate', activate)
  monkeypatch.setattr(boot.subprocess, 'run', lambda command, **k: calls.append(command[:2]))
  gate = boot.Gate()
  gate.select(value)
  gate.tick()
  gate.worker.join(1)
  assert calls[0] == ('download', 'a' * 40) and 'activate' in calls
  assert not boot.runtime_ready()
  gate.tick()
  assert gate.done and gate.state == 'ready' and gate.error == ''
  assert boot.runtime_ready()
  assert json.loads(boot.READY.read_text())['source_commit'] == 'a' * 40
  assert (env / 'current/SOURCE_COMMIT').read_text() == 'a' * 40
  # With the new commit activated the Jetson soft reset step 4 accepts the release.
  assert soft.verify_release(value, env) == ''


def test_model_hash_change_downloads_new_model(env, monkeypatch):
  installed_model(env)
  value = pin({'sha256': hashlib.sha256(b'other-model').hexdigest(), 'size': len(b'other-model')})
  calls = []

  def stage(selected, progress):
    calls.append(('download', selected['model']['sha256']))

  def activate():
    calls.append('activate')
    (env / 'current/SOURCE_COMMIT').write_text('a' * 40)

  monkeypatch.setattr(update, 'stage_manifest', stage)
  monkeypatch.setattr(update, 'activate', activate)
  monkeypatch.setattr(boot.subprocess, 'run', lambda command, **k: calls.append(command[:2]))
  gate = boot.Gate()
  gate.select(value)
  gate.tick()
  gate.worker.join(1)
  assert calls[0] == ('download', value['model']['sha256']) and 'activate' in calls
  assert not boot.runtime_ready()
  gate.tick()
  assert gate.done and boot.runtime_ready()
