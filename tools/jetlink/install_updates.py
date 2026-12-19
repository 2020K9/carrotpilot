"""Install the small stable updater into a live host or an unmounted image root."""
from pathlib import Path
import os
import argparse
import subprocess
import sys
import logging


def migrate_running_release(runtime=Path('/opt/carrot-jetlink')):
  """A signed runtime can migrate its own updater without per-car SSH setup.

  Published images already grant the jetlink service account passwordless sudo.
  Updater migration takes effect next boot. The power check runs at the server
  entry point before backend imports and inference, once per boot.
  """
  try:
    subprocess.run(['sudo', '-n', sys.executable, str(runtime / 'current/tools/jetlink/install_updates.py'),
                    '--performance-runtime'], check=True, timeout=45)
  except (OSError, subprocess.SubprocessError) as exc:
    logging.getLogger('jetlink').warning('Jetson startup power setup or performance observer unavailable: %s', type(exc).__name__)
  if Path('/etc/systemd/system/carrot-jetlink-boot-display.service').is_file():
    migrate_boot_display(runtime)
  if not (runtime / 'current/tools/jetlink/boot_update.py').is_file():
    return
  if (runtime / 'boot-update-required').is_file():
    if updater_needs_refresh(runtime):
      # Detached: waits for the boot gate's update lock, never delays inference.
      subprocess.Popen(['sudo', '-n', sys.executable, str(runtime / 'current/tools/jetlink/install_updates.py'),
                        '--refresh-updater'], start_new_session=True,
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return
  subprocess.run(['sudo', '-n', sys.executable, str(runtime / 'current/tools/jetlink/install_updates.py'),
                  '--bootstrap-only'], check=True, timeout=30)


BOOT_DISPLAY_DROPIN = Path('/run/systemd/system/carrot-jetlink-boot-display.service.d/runtime.conf')
BOOT_DISPLAY_OVERRIDE = """[Service]
ExecStart=
ExecStart=/opt/carrot-jetlink/venv/bin/python /opt/carrot-jetlink/current/tools/jetlink/boot_display.py
"""

# 2026-12-19: 6-core Orin Nano Super core split. Inference 0-1, CPU displays (HUD, boot screen) 2-5.
CPU_AFFINITY = {
  'carrot-jetlink.service': '0 1',
  'carrot-jetlink-hud.service': '2 3 4 5',
  'carrot-jetlink-boot-display.service': '2 3 4 5',
}

PERFORMANCE_UNIT = """[Unit]
Description=Read-only Jetson performance samples for route diagnostics
PartOf=carrot-jetlink.service
ConditionPathExists=/opt/carrot-jetlink/current/tools/jetlink/host_performance.py
[Service]
ExecStart=/usr/bin/python3 /opt/carrot-jetlink/current/tools/jetlink/host_performance.py
Restart=on-failure
RestartSec=5
RuntimeDirectory=carrot-jetlink-performance
RuntimeDirectoryMode=0755
Nice=19
IOSchedulingClass=idle
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
ProtectKernelTunables=yes
ProtectControlGroups=yes
ReadWritePaths=/run/carrot-jetlink-performance
"""


def configure_runtime_performance(unit=Path('/run/systemd/system/carrot-jetlink-performance-observer.service')):
  # /run survives signed-runtime activation but is recreated at boot, including
  # protected images. Root is needed only to read BPMP debugfs and nvpmodel.
  temporary = unit.with_suffix('.new')
  temporary.write_text(PERFORMANCE_UNIT)
  temporary.replace(unit)
  subprocess.run(['systemctl', 'daemon-reload'], check=True, timeout=5)
  subprocess.run(['systemctl', 'restart', unit.name], check=True, timeout=5)


def migrate_boot_display(runtime):
  # Keep the immutable recovery screen for early boot/storage failures. Once
  # the signed runtime is available, both screens must use its stable /run lock.
  try:
    if BOOT_DISPLAY_DROPIN.read_text() == BOOT_DISPLAY_OVERRIDE:
      return
  except OSError:
    pass
  subprocess.run(['sudo', '-n', sys.executable, str(runtime / 'current/tools/jetlink/install_updates.py'),
                  '--boot-display-runtime'], check=True, timeout=30)


def configure_runtime_boot_display():
  BOOT_DISPLAY_DROPIN.parent.mkdir(parents=True, exist_ok=True)
  temporary = BOOT_DISPLAY_DROPIN.with_suffix('.new')
  temporary.write_text(BOOT_DISPLAY_OVERRIDE)
  temporary.replace(BOOT_DISPLAY_DROPIN)
  subprocess.run(['systemctl', 'daemon-reload'], check=True, timeout=10)
  subprocess.run(['systemctl', 'try-restart', 'carrot-jetlink-boot-display'], check=True, timeout=15)


UPDATER_NAMES = ['finalize_sd_image.py', 'hud_protocol.py', 'release-signing-public.pem',
                 'wifi_protocol.py', 'local_release.py', 'usb_release.py', 'boot_update.py', 'update_host.py']
MODEL_SELECTION_MARK = b'\nMODEL_SELECTION = 1\n'
REJECTED_STARTS_PREVIOUS_MARK = b'\nREJECTED_STARTS_PREVIOUS = 1\n'
JCD210_CLEANUP_MARK = b'\nJCD210_CLEANUP = 1\n'  # 2026-12-03: refreshed updater prunes Jcd210 leftovers


def updater_needs_refresh(runtime):
  """Installed updater predates shared bundles (it ties a bundle to its pin)."""
  try:
    installed = (runtime / 'updater/update_host.py').read_bytes()
    running = (runtime / 'current/tools/jetlink/update_host.py').read_bytes()
  except OSError:
    return False
  if MODEL_SELECTION_MARK in running and MODEL_SELECTION_MARK not in installed:
    return True
  if JCD210_CLEANUP_MARK in running and JCD210_CLEANUP_MARK not in installed:
    return True
  try:
    installed = (runtime / 'updater/boot_update.py').read_bytes()
    running = (runtime / 'current/tools/jetlink/boot_update.py').read_bytes()
  except OSError:
    return False
  return REJECTED_STARTS_PREVIOUS_MARK in running and REJECTED_STARTS_PREVIOUS_MARK not in installed


def refresh_updater(runtime=Path('/opt/carrot-jetlink'), wait=1200.):
  """Copy this signed release's updater files over the installed slot, then prune.

  Same files and order as bootstrap(); the boot-update policy marker and the
  launcher/legacy folders are left untouched. Runs under the update lock.
  """
  import fcntl
  import time
  source = runtime / 'current/tools/jetlink'
  if not updater_needs_refresh(runtime):
    return False
  with Path('/run/carrot-jetlink-update.lock').open('w') as lock:
    deadline = time.monotonic() + wait
    while True:
      try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        break
      except BlockingIOError:
        if time.monotonic() > deadline:
          return False
        time.sleep(5)
    if not updater_needs_refresh(runtime):
      return False
    target = runtime / 'updater'
    for name in UPDATER_NAMES:
      if not (source / name).is_file():
        continue
      temporary = target / (name + '.new')
      with temporary.open('wb') as stream:
        stream.write((source / name).read_bytes())
        stream.flush()
        os.fsync(stream.fileno())
      temporary.chmod(0o644)
      temporary.replace(target / name)
    if hasattr(os, 'sync'):
      os.sync()
    sys.path.insert(0, str(target))
    import update_host
    update_host.prune()
  return True


def bootstrap(root, source, defer_this_boot=False):
  root, source = Path(root), Path(source)
  target = root / 'opt/carrot-jetlink/updater'
  target.mkdir(parents=True, exist_ok=True)
  # Dependencies first, entry point last; enable only after every file is durable.
  names = ['finalize_sd_image.py', 'hud_protocol.py', 'release-signing-public.pem',
           'wifi_protocol.py', 'local_release.py', 'boot_update.py', 'update_host.py']
  # Older offline patch payloads do not include the optional USB receiver.
  # Copying its code never enables the locally selected USB policy.
  if (source / 'usb_release.py').is_file():
    names.insert(-2, 'usb_release.py')
  for name in names:
    temporary = target / (name + '.new')
    with temporary.open('wb') as stream:
      stream.write((source / name).read_bytes())
      stream.flush()
      os.fsync(stream.fileno())
    temporary.chmod(0o644)
    temporary.replace(target / name)
  marker = target.parent / 'boot-update-required'
  temporary = marker.with_suffix('.new')
  temporary.write_text(Path('/proc/sys/kernel/random/boot_id').read_text() if defer_this_boot else 'next-boot\n')
  temporary.replace(marker)
  if hasattr(os, 'sync'):
    os.sync()


def configure_cpu_affinity(root, systemd):
  """Keep the 6-core Orin split on images whose base units predate it (2026-12-19).

  Driving model inference (carrot-jetlink) keeps cores 0-1 and the Orin GPU; the CPU-rendered HUD
  (Mesa llvmpipe) and the boot diagnostic screen use cores 2-5. The units of fresh installs carry the
  same values; these drop-ins override an older installed unit on boot and after updates.
  """
  for unit, cpus in CPU_AFFINITY.items():
    folder = systemd / (unit + '.d')
    folder.mkdir(parents=True, exist_ok=True)
    (folder / 'cpu-affinity.conf').write_text(f'[Service]\nCPUAffinity={cpus}\n')


def configure(root, source):
  root = Path(root)
  bootstrap(root, source)
  # Optional only for older offline payloads that predate automatic power setup.
  if (Path(source) / 'power_setup.py').is_file():
    from power_setup import configure as configure_power
    configure_power(root, source)
  systemd = root / 'etc/systemd/system'
  configure_cpu_affinity(root, systemd)
  command = '/opt/carrot-jetlink/venv/bin/python /opt/carrot-jetlink/updater/update_host.py'
  units = {
    'carrot-jetlink-update-apply.service': f'''[Unit]
Description=Validate and activate staged Jetson release before inference
After=local-fs.target carrot-image-setup.service
Before=carrot-jetlink.service carrot-jetlink-hud.service
[Service]
Type=oneshot
ExecStart={command} activate
TimeoutStartSec=1000
RemainAfterExit=yes
[Install]
WantedBy=multi-user.target
''',
    'carrot-jetlink-update-stage.service': f'''[Unit]
Description=Stage verified Jetson updates when C4 reports offroad
After=network-online.target
[Service]
Type=oneshot
ExecStart={command} automatic
Nice=19
IOSchedulingClass=idle
CPUAffinity=0 1
TimeoutStartSec=1800
''',
    'carrot-jetlink-update-stage.timer': '''[Unit]
Description=Check for Jetson runtime updates while offroad
[Timer]
OnBootSec=2min
OnUnitActiveSec=15min
RandomizedDelaySec=30
[Install]
WantedBy=timers.target
''',
  }
  for name, body in units.items():
    (systemd / name).write_text(body)
  for name, target_name in (('carrot-jetlink-update-apply.service', 'multi-user.target'),
                            ('carrot-jetlink-update-stage.timer', 'timers.target')):
    link = systemd / (target_name + '.wants') / name
    link.parent.mkdir(parents=True, exist_ok=True)
    link.unlink(missing_ok=True)
    link.symlink_to('../' + name)


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('--boot-display-runtime', action='store_true', help='Use the signed display runtime for this boot only')
  parser.add_argument('--bootstrap-only', action='store_true', help='Migrate an installed runtime; enable from its next boot without OS writes')
  parser.add_argument('--refresh-updater', action='store_true', help='Refresh an installed updater that predates shared bundles, then prune old releases')
  parser.add_argument('--performance-runtime', action='store_true', help='Apply startup Super mode and start performance sampling')
  args = parser.parse_args()
  if args.refresh_updater:
    refresh_updater()
  elif args.performance_runtime:
    from power_setup import run_once
    run_once()
    configure_runtime_performance()
  elif args.boot_display_runtime:
    configure_runtime_boot_display()
  elif args.bootstrap_only:
    source = Path('/opt/carrot-jetlink/current/tools/jetlink')
    if not (source / 'boot_update.py').is_file():
      raise RuntimeError('Install the boot-gated source release before enabling this policy')
    bootstrap(Path('/'), source, defer_this_boot=True)
  else:
    configure(Path('/'), Path(__file__).resolve().parent)
