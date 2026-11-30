"""Jetson: start the hand-installed K9 Tailscale daemon after each boot (2026-12-01, 대감님 "b 진행해").

/etc and /home are a tmpfs overlay on protected images, so a systemd unit there is lost at
reboot. The only persistent place is /run/carrot-data. When 대감님 installed Tailscale there
(/run/carrot-data/k9_tailscale/cur/tailscaled), server.py starts this file as root (sudo -n,
detached) on every server start and it launches tailscaled exactly like the manual command:
  tailscaled --statedir=<base>/state --socket=/run/tailscale-k9.sock >> <base>/tailscaled.log
No folder or no tailscaled binary: nothing happens. Already running: nothing happens.
Never logs in, never changes Tailscale settings, never touches inference.
"""
import os
from pathlib import Path
import subprocess
import sys

BASE = Path('/run/carrot-data/k9_tailscale')
SOCKET = '/run/tailscale-k9.sock'


def daemon_path(base=BASE):
  path = Path(base) / 'cur/tailscaled'
  try:
    if path.is_file() and os.access(path, os.X_OK):
      return path
  except OSError:
    pass
  return None


def running(daemon, proc=Path('/proc')):
  """True when a tailscaled process from this install is alive."""
  names = {str(daemon), os.path.realpath(daemon)}
  try:
    entries = list(Path(proc).iterdir())
  except OSError:
    return False
  for entry in entries:
    if not entry.name.isdigit():
      continue
    try:
      argv = (entry / 'cmdline').read_bytes().split(b'\0')
    except OSError:
      continue
    if argv and argv[0] and (argv[0].decode(errors='replace') in names or
                             os.path.basename(argv[0]) == b'tailscaled' and any(a == ('--socket=' + SOCKET).encode() for a in argv)):
      return True
  return False


def start(base=BASE, proc=Path('/proc'), popen=subprocess.Popen):
  """Returns 'absent', 'running' or 'started'."""
  base = Path(base)
  daemon = daemon_path(base)
  if daemon is None:
    return 'absent'
  if running(daemon, proc):
    return 'running'
  (base / 'state').mkdir(exist_ok=True)
  with (base / 'tailscaled.log').open('ab') as log:
    popen([str(daemon), '--statedir=' + str(base / 'state'), '--socket=' + SOCKET],
          start_new_session=True, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
  return 'started'


def start_as_root(popen=subprocess.Popen, base=BASE):
  """server.py (user jetlink): only when the K9 install exists, run this file as root in the background."""
  if daemon_path(base) is None:
    return False
  try:
    popen(['sudo', '-n', sys.executable, str(Path(__file__).resolve())], start_new_session=True,
          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return True
  except (OSError, subprocess.SubprocessError):
    return False


if __name__ == '__main__':
  try:
    print('k9_tailscale', start(), flush=True)
  except OSError as error:
    print('k9_tailscale failed', type(error).__name__, flush=True)
  sys.exit(0)
