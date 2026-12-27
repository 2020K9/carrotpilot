"""2026-12-19 (준이님 "hud맨위 줄까지 화면채워야할꺼아냐"): the K9 3D road reaches the screen top.
2026-12-20 (준이님 "위에까지 화면채우는건 안됨" / "왜 카메라모드에 ㅡㅡ"): it was gated on the debug camera
(_k9_exp1_cam) / camera mode; the K9 3D road now extends unconditionally whenever extend_top is asked for.

The far model road data (140 m) stops below the top with the zoomed res camera, so the road band and the road / lane
lines continue their last straight segment to the scene top. No GL display needed (raylib calls are stubbed)."""
import sys
from pathlib import Path

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER))
import cluster_renderer as cr

RENDERER_SRC = (CLUSTER / "cluster_renderer.py").read_text(encoding="utf-8")


class _V:
  def __init__(self, x, y=None):
    if y is None:
      x, y = x
    self.x, self.y = float(x), float(y)


class _Color:
  def __init__(self, *a):
    self.a = a


class _RL:
  def __init__(self):
    self.lines = []

  def Vector2(self, x, y):
    return _V(x, y)

  def Color(self, *a):
    return _Color(*a)

  def draw_line_ex(self, a, b, w, c):
    self.lines.append((a.x, a.y, b.x, b.y, w, c.a))


def _renderer(monkeypatch, *, res=True, cam=True):
  rl = _RL()
  monkeypatch.setattr(cr, "rl", rl)
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.set_k9_hud_res(res)
  if cam:
    r._k9_exp1_setup(type("S", (), {"camera_view_mode": None})())
  else:
    r._k9_exp1_cam = None
  r._k9_cx, r._k9_geo, r._k9_cam_proj, r._k9_alpha = cr.K9L_CX, cr.K9L_ROAD_GEO, None, {}
  return r, rl


def _lane(fmax=120.0):
  return [(float(f), -1.8 - 0.0005 * f * f) for f in range(0, int(fmax) + 1, 3)]


def test_scene_top_is_screen_top_for_res():
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.set_k9_hud_res(True)
  top = r._k9_scene_top_y()
  assert cr.K9R_SCENE_DY + cr.K9R_SCENE_S * top <= 0.0
  assert cr.K9R_SCENE_DY + cr.K9R_SCENE_S * top >= -2.0
  r.set_k9_hud_res(False)
  assert r._k9_scene_top_y() == pytest.approx(-0.3)


def test_lane_line_extends_to_scene_top(monkeypatch):
  r, rl = _renderer(monkeypatch)
  r._k9_turzx_line(_lane(), (255, 255, 255), 0.09, False, False, 1.0, extend_top=True)
  top = r._k9_scene_top_y()
  # the data end (120 m) projects below the top, so the last drawn segment goes up to the scene top
  data_end_y = r.k9_turzx_road_project(120.0, cr.ClusterUiRenderer._k9_turzx_lat_at(_lane(), 120.0))[1]
  assert data_end_y > top
  assert rl.lines and rl.lines[-1][3] == pytest.approx(top)
  assert rl.lines[-1][1] > top


def test_road_band_extends_to_scene_top(monkeypatch):
  r, rl = _renderer(monkeypatch)
  quads = []
  r._k9_turzx_quad = lambda p0, p1, p2, p3, c: quads.append((p0.y, p1.y, p2.y, p3.y, c.a))
  right = [(f, 1.8 + 0.0005 * f * f) for f in range(0, 121, 3)]
  r._k9_turzx_band(_lane(), right, (16, 30, 58, 178), extend_top=True)
  top = r._k9_scene_top_y()
  assert any(q[2] == pytest.approx(top) and q[3] == pytest.approx(top) for q in quads), quads[-2:]
  assert all(q[0] > top and q[1] > top for q in quads[-1:])


def test_extension_without_debug_camera(monkeypatch):
  # 2026-12-20: no _k9_exp1_cam / camera-mode gate - the line and the road band still reach the scene top
  r, rl = _renderer(monkeypatch, cam=False)
  r._k9_turzx_line(_lane(), (255, 255, 255), 0.09, False, False, 1.0, extend_top=True)
  top = r._k9_scene_top_y()
  assert rl.lines and rl.lines[-1][3] == pytest.approx(top)
  quads = []
  r._k9_turzx_quad = lambda p0, p1, p2, p3, c: quads.append((p0.y, p1.y, p2.y, p3.y, c.a))
  right = [(f, 1.8 + 0.0005 * f * f) for f in range(0, 121, 3)]
  r._k9_turzx_band(_lane(), right, (16, 30, 58, 178), extend_top=True)
  assert any(q[2] == pytest.approx(top) and q[3] == pytest.approx(top) for q in quads)


def test_extension_not_asked_stays_at_data_end(monkeypatch):
  r, rl = _renderer(monkeypatch)
  r._k9_turzx_line(_lane(), (255, 255, 255), 0.09, False, False, 1.0)
  top = r._k9_scene_top_y()
  assert not any(abs(b - top) < 1e-6 for _, _, b, _, _, _ in rl.lines)


def test_k9_road_draw_extends_to_top_only_on_the_3d_road():
  # 2026-12-28 (준이님 "또 3d안겼치게해라"): the 3D road (not on_cam) still fills the scene top - the asphalt band
  # asks extend_top=True (already under `if not on_cam:`), and the kerbs / adjacent lanes / ego lane lines ask
  # extend_top=extend_top where extend_top = not on_cam, so the camera picture stops at the model / vanishing point
  # (no X over the video).
  assert "extend_top=cam is not None" not in RENDERER_SRC
  assert RENDERER_SRC.count("extend_top and getattr(self, \"_k9_exp1_cam\", None) is not None") == 0
  assert "extend_top = not on_cam" in RENDERER_SRC
  assert RENDERER_SRC.count("extend_top=True") == 1        # the asphalt band (camera picture skips it)
  assert RENDERER_SRC.count("extend_top=extend_top") == 4  # 2 kerbs + adjacent lanes + ego lane lines
  # _k9_turzx_line itself refuses to extend to the scene top while on the camera picture (on_cam)
  assert "extend_top and getattr(self, \"_k9_cam_proj\", None) is None" in RENDERER_SRC
  # res scene scissor is not gated on _k9_exp1_cam either (top rows must not be clipped at the scaled box top)
  assert RENDERER_SRC.count("if getattr(self, \"_k9_exp1_cam\", None) is not None:\n                    rl.begin_scissor_mode") == 0
