"""2026-12-19 (대감님 "gpu안쓰게할꺼야" · "처음부터 cpu로 쓰게해라"): the Jetson HUD always draws on the CPU
(Mesa llvmpipe, cores 2-5) and never on the NVIDIA GPU; the driving model inference keeps cores 0-1 and the GPU."""
import os
from pathlib import Path
import subprocess
import sys
import textwrap

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import hud
import server


def test_cpu_renderer_selects_mesa_software_gl_with_four_threads(monkeypatch):
  env = {}
  present = {hud.MESA_GLX[0], hud.MESA_SWRAST[0]}
  monkeypatch.setitem(hud.RENDERER, 'mode', None)
  assert hud.use_cpu_renderer(env, present.__contains__) == 'cpu'
  assert env == {'__GLX_VENDOR_LIBRARY_NAME': 'mesa', 'LIBGL_ALWAYS_SOFTWARE': '1', 'GALLIUM_DRIVER': 'llvmpipe',
                 'LP_NUM_THREADS': '4'}
  assert hud.RENDERER['mode'] == 'cpu'


def test_missing_mesa_keeps_the_hud_running_and_says_gpu(capsys, monkeypatch):
  env = {}
  monkeypatch.setitem(hud.RENDERER, 'mode', None)
  assert hud.use_cpu_renderer(env, lambda path: False) == 'gpu'
  assert env == {} and 'CPU renderer unavailable' in capsys.readouterr().err
  assert hud.RENDERER['mode'] == 'gpu'


def test_cpu_renderer_is_chosen_before_any_graphics_import():
  src = Path(hud.__file__).read_text()
  main = src[src.index('def main():'):]
  assert main.index('use_cpu_renderer()') < main.index('import main as cluster')
  assert main.index('use_cpu_renderer()') < main.index('from hud_health import HealthRenderer')
  assert "'renderer': RENDERER.get('mode')" in main
  assert "'hud_affinity': RENDERER.get('affinity')" in main


def test_hud_pins_itself_to_cores_2_to_5(monkeypatch):
  calls = []
  monkeypatch.setitem(hud.RENDERER, 'affinity', None)
  assert hud.pin_hud_cpus(get_affinity=lambda pid: {0, 1, 2, 3, 4, 5},
                          set_affinity=lambda pid, cpus: calls.append((pid, set(cpus)))) == [2, 3, 4, 5]
  assert calls == [(0, {2, 3, 4, 5})]
  assert hud.RENDERER['affinity'] == [2, 3, 4, 5]


def test_hud_pin_follows_an_already_narrower_unit_affinity(monkeypatch):
  calls = []
  monkeypatch.setitem(hud.RENDERER, 'affinity', None)
  assert hud.pin_hud_cpus(get_affinity=lambda pid: {2, 3, 4, 5},
                          set_affinity=lambda pid, cpus: calls.append(set(cpus))) == [2, 3, 4, 5]
  assert calls == [{2, 3, 4, 5}]


def test_hud_pin_without_hud_cores_warns_and_does_not_crash(capsys, monkeypatch):
  calls = []
  monkeypatch.setitem(hud.RENDERER, 'affinity', None)
  assert hud.pin_hud_cpus(get_affinity=lambda pid: {0, 1},
                          set_affinity=lambda pid, cpus: calls.append(cpus)) is None
  assert calls == [] and 'HUD CPU affinity not set' in capsys.readouterr().err


def test_inference_pins_to_cores_0_and_1(capsys):
  calls = []
  assert server.pin_inference_cpus(get_affinity=lambda pid: {0, 1, 2, 3, 4, 5},
                                   set_affinity=lambda pid, cpus: calls.append((pid, set(cpus)))) == [0, 1]
  assert calls == [(0, {0, 1})]
  assert 'Jetson inference CPU affinity' in capsys.readouterr().out


def test_units_keep_inference_on_0_1_and_display_on_2_5():
  here = Path(__file__).resolve().parent
  server_unit = (here / 'install_server.sh').read_text()
  assert 'CPUAffinity=0 1' in server_unit
  hud_unit = (here / 'install_hud.sh').read_text()
  assert 'CPUAffinity=2 3 4 5' in hud_unit
  boot_display = (here / 'install_boot_display.py').read_text()
  assert 'CPUAffinity=2 3 4 5' in boot_display and 'CPUAffinity=0 1' not in boot_display


def test_install_updates_writes_cpu_affinity_dropins(tmp_path):
  import install_updates
  install_updates.configure(tmp_path, Path(__file__).resolve().parent)
  systemd = tmp_path / 'etc/systemd/system'
  dropin = '[Service]\nCPUAffinity=%s\n'
  assert (systemd / 'carrot-jetlink.service.d/cpu-affinity.conf').read_text() == dropin % '0 1'
  assert (systemd / 'carrot-jetlink-hud.service.d/cpu-affinity.conf').read_text() == dropin % '2 3 4 5'
  assert (systemd / 'carrot-jetlink-boot-display.service.d/cpu-affinity.conf').read_text() == dropin % '2 3 4 5'
  assert 'CPUAffinity=0 1' in (systemd / 'carrot-jetlink-update-stage.service').read_text()


@pytest.mark.skipif(not os.environ.get('DISPLAY'), reason='needs an X display (xvfb-run)')
def test_window_really_opens_on_llvmpipe():
  code = textwrap.dedent('''
    import ctypes, sys
    sys.path.insert(0, %r)
    import hud
    assert hud.use_cpu_renderer() == 'cpu'
    import pyray as rl
    rl.set_trace_log_level(rl.LOG_NONE)
    rl.set_config_flags(rl.FLAG_WINDOW_HIDDEN)
    rl.init_window(64, 64, 'cpu')
    gl = ctypes.CDLL('libGL.so.1')
    gl.glGetString.restype = ctypes.c_char_p
    print(gl.glGetString(0x1F01).decode())
    rl.close_window()
  ''' % str(Path(hud.__file__).resolve().parent))
  out = subprocess.run([sys.executable, '-c', code], capture_output=True, text=True, timeout=120)
  assert out.returncode == 0, out.stderr[-2000:]
  assert 'llvmpipe' in out.stdout
