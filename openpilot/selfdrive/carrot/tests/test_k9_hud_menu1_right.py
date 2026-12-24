"""2026-12-24 (준이님 "카메라 나브디도 안없애고"): the K9 D Navdy layout (K9HudNavdy) was removed.

KIA_K9 now draws the standard cluster HUD like every other car; cluster/main.py no longer feeds the K9 D
menu switches and the renderer's K9 TURZX route is off.
"""
from pathlib import Path

MAIN = Path(__file__).resolve().parents[1] / "cluster" / "main.py"
RENDERER = Path(__file__).resolve().parents[1] / "cluster" / "cluster_renderer.py"


def test_main_no_longer_switches_the_k9_navdy_layout():
  src = MAIN.read_text()
  assert "K9HudNavdy" not in src
  assert "set_k9_hud_" not in src
  assert "K9HudNavdyParamReader" not in src
  assert "set_k9_hud_3d" not in src and "K9_MENU_FPS_POLICY" not in src   # 3 (3D board) removed


def test_renderer_k9_turzx_route_is_off():
  renderer = RENDERER.read_text()
  assert "elif k9_road:" not in renderer and "k9_road = self._k9_turzx_active(state)" not in renderer
  ns = {"ClusterUiState": object}
  start = renderer.index("    def _k9_turzx_active(self, state: ClusterUiState) -> bool:")
  body = renderer[start:start + 200]
  assert "return False" in body
