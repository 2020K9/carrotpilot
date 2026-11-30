"""Fake-filesystem tests: K9 Tailscale autostart is a no-op without the install (2026-12-01)."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import k9_tailscale as t


def _install(tmp_path):
  base = tmp_path / 'k9_tailscale'
  daemon = base / 'tailscale_1.104.7_arm64/tailscaled'
  daemon.parent.mkdir(parents=True)
  daemon.write_bytes(b'#!/bin/sh\n')
  daemon.chmod(0o755)
  (base / 'cur').symlink_to('tailscale_1.104.7_arm64')
  return base


def _proc(tmp_path, *argvs):
  proc = tmp_path / 'proc'
  proc.mkdir()
  (proc / 'self').mkdir()
  for pid, argv in enumerate(argvs, 100):
    (proc / str(pid)).mkdir()
    (proc / str(pid) / 'cmdline').write_bytes(b'\0'.join(a.encode() for a in argv) + b'\0')
  return proc


def test_absent_does_nothing(tmp_path):
  calls = []
  assert t.start(tmp_path / 'k9_tailscale', _proc(tmp_path), popen=lambda *a, **k: calls.append(a)) == 'absent'
  assert t.start_as_root(popen=lambda *a, **k: calls.append(a), base=tmp_path / 'k9_tailscale') is False
  assert calls == [] and not (tmp_path / 'k9_tailscale').exists()


def test_folder_without_daemon_does_nothing(tmp_path):
  (tmp_path / 'k9_tailscale/cur').mkdir(parents=True)
  calls = []
  assert t.start(tmp_path / 'k9_tailscale', _proc(tmp_path), popen=lambda *a, **k: calls.append(a)) == 'absent'
  assert calls == []


def test_starts_like_manual_command(tmp_path):
  base = _install(tmp_path)
  calls = []
  assert t.start(base, _proc(tmp_path, ['/usr/bin/python3', 'server.py']),
                 popen=lambda argv, **kw: calls.append((argv, kw))) == 'started'
  argv, kw = calls[0]
  assert argv == [str(base / 'cur/tailscaled'), '--statedir=' + str(base / 'state'), '--socket=/run/tailscale-k9.sock']
  assert kw['start_new_session'] is True
  assert (base / 'tailscaled.log').is_file()
  assert t.start_as_root(popen=lambda argv, **kw: calls.append((argv, kw)), base=base) is True
  assert calls[1][0][:2] == ['sudo', '-n']


def test_already_running_not_started_twice(tmp_path):
  base = _install(tmp_path)
  calls = []
  proc = _proc(tmp_path, [str(base / 'cur/tailscaled'), '--statedir=x', '--socket=/run/tailscale-k9.sock'])
  assert t.start(base, proc, popen=lambda *a, **k: calls.append(a)) == 'running'
  assert calls == []
