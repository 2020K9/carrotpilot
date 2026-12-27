"""2026-12-28 (준이님 "또 3d안겹치게해라"): the K9 external HUD car box differs by road background, so the 3D road
and the camera picture never share the same drawing:
- 3D road (not on_cam): the 6a8ad2c15 body shape - floor shadow ellipse, dark rounded body (22, 28, 44) lead /
  (18, 26, 44) other + champagne / steel rim, windshield (40, 56, 84), red tail light bar (255, 70, 90) and its
  wet-road red glow gradient.
- camera picture (on_cam): the 2026-12-27 clean hollow box - nearly transparent tint (lead alpha 18 / other 14) +
  crisp outline (1.6 px), no shadow / windshield / red tail lamps.
- camera picture road lines (on_cam): extend_top=False - the kerbs / adjacent lanes / ego lanes stop at the model
  end instead of crossing into an X at the scene top over the video (3D road keeps extend_top=True).

Only the K9 external HUD paths are exercised here (_k9l_vehicle, _k9_turzx_draw_vehicle, _k9_turzx_line,
_k9l_draw_road_inner); the shared 3D-mode vehicle drawing is untouched.
"""
import sys
from dataclasses import replace
from pathlib import Path

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
TESTS = Path(__file__).resolve().parent
sys.path.insert(0, str(CLUSTER))
sys.path.insert(0, str(TESTS))

import cluster_renderer as cr  # noqa: E402


class _RLRecorder:
  """Any raylib draw is recorded (both the 3D body shapes and the hollow box's missing calls are checked)."""

  def __init__(self):
    self.calls = []

  def __getattr__(self, name):
    def call(*args, **kwargs):
      self.calls.append((name, args, kwargs))
    return call

  @staticmethod
  def Color(*args):
    return args

  @staticmethod
  def Rectangle(*args):
    return args

  @staticmethod
  def Vector2(*args):
    return args


class _CamProj:
  """Minimal camera projection so k9_cam_project() works: on_cam = _k9_cam_proj is not None."""
  view_from_road = ((1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0))
  camera_height_m = 1.25
  zoom = 1.0
  focal_length = 300.0
  camera_width = 1280.0
  camera_height = 720.0
  video_tx = 0.0
  video_ty = 0.0


def _vehicle(method, *args, on_cam=False):
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r._k9_cam_proj = _CamProj() if on_cam else None
  rounded = []
  r._rounded_rect = lambda x, y, w, h, radius, fill, outline=None, outline_width=1.0: rounded.append(
      (x, y, w, h, radius, fill, outline, outline_width))
  rl_rec = _RLRecorder()
  saved = cr.rl
  cr.rl = rl_rec
  try:
    out = getattr(r, method)(*args)
  finally:
    cr.rl = saved
  return out, rounded, rl_rec.calls


def test_k9l_vehicle_camera_mode_is_a_hollow_outline_box():
  for lead in (True, False):
    for forward_m in (3.0, 22.0, 60.0):
      out, rounded, rl_calls = _vehicle("_k9l_vehicle", forward_m, 0.0, lead, on_cam=True)
      assert rl_calls == [], rl_calls               # no floor shadow ellipse, no red light bar, no red road glow
      assert len(rounded) == 1, rounded             # one box: translucent fill + outline (no windshield box)
      x, y, w, h, radius, fill, outline, width = rounded[0]
      # geometry as before: w = max(18, 1.9 * scale), h = 0.58 w, anchor = (centre x, top y, w)
      assert w >= 18.0 and abs(out[2] - w) < 1e-9 and abs(out[1] - y) < 1e-9 and abs(out[0] - (x + w * 0.5)) < 1e-9
      assert abs(h - w * 0.58) < 1e-9
      assert abs(radius - w * 0.16) < 1e-9
      # very light fill (camera picture shows through), never an opaque blue body
      assert len(fill) == 4 and fill[3] <= 24, fill
      assert fill[:3] in ((22, 28, 44), (18, 26, 44))
      # crisp outline in the car's rim colour: champagne for the lead, steel blue-grey for the other cars
      rim = cr.K9L_CHAMPAGNE if lead else (130, 150, 186)
      assert outline == (*rim, 235), outline
      assert width == 1.6
      # no red anywhere in the box colours (the old tail lamp was (255, 60, 80))
      for c in (fill, outline):
        assert not (c[0] > 200 and c[1] < 120 and c[2] < 140), c


def test_k9l_vehicle_3d_road_is_the_body_shape_with_tail_light():
  for lead in (True, False):
    for forward_m in (3.0, 22.0, 60.0):
      out, rounded, rl_calls = _vehicle("_k9l_vehicle", forward_m, 0.0, lead, on_cam=False)
      assert [c[0] for c in rl_calls] == ["draw_ellipse", "draw_rectangle_rec", "draw_rectangle_rec",
                                         "draw_rectangle_gradient_v"], rl_calls
      assert len(rounded) == 2, rounded             # body + windshield
      bx, by, w, h, radius, fill, outline, width = rounded[0]
      wx, wy, ww, wh, wradius, wfill, woutline, _ = rounded[1]
      assert w >= 18.0 and abs(out[2] - w) < 1e-9 and abs(out[1] - by) < 1e-9 and abs(out[0] - (bx + w * 0.5)) < 1e-9
      assert abs(h - w * 0.58) < 1e-9 and abs(radius - w * 0.2) < 1e-9
      # dark rounded body: (22, 28, 44) lead / (18, 26, 44) other, champagne / steel rim 230, 1.4 px
      assert fill == ((22, 28, 44) if lead else (18, 26, 44)), fill
      rim = cr.K9L_CHAMPAGNE if lead else (130, 150, 186)
      assert outline == (*rim, 230), outline
      assert width == 1.4
      # windshield box (40, 56, 84) without outline
      assert abs(wx - (bx + w * 0.16)) < 1e-9 and abs(wy - (by + h * 0.08)) < 1e-9
      assert abs(ww - w * 0.68) < 1e-9 and abs(wh - h * 0.34) < 1e-9 and abs(wradius - w * 0.1) < 1e-9
      assert wfill == (40, 56, 84) and woutline is None
      # floor shadow ellipse (0, 0, 0, 90)
      ellipse = rl_calls[0][1]
      assert abs(ellipse[2] - w * 0.74) < 1e-9 and abs(ellipse[3] - max(4.0, h * 0.2)) < 1e-9
      assert ellipse[4] == (0, 0, 0, 90)
      # red tail light bar (255, 70, 90) with its softer glow (255, 40, 60, 60)
      bar_y = by + h - h * 0.46
      assert rl_calls[1][1][1] == (255, 40, 60, 60)
      assert rl_calls[2][1][1] == (255, 70, 90, 255)
      assert abs(rl_calls[2][1][0][1] - (bar_y - 1.0)) < 1e-9 and abs(rl_calls[2][1][0][3] - max(2.0, h * 0.07)) < 1e-9
      # wet-road red glow gradient under the car
      assert rl_calls[3][1][4] == (255, 60, 80, 40) and rl_calls[3][1][5] == (255, 60, 80, 0)


def test_k9_turzx_draw_vehicle_camera_mode_is_the_same_hollow_box():
  out, rounded, rl_calls = _vehicle("_k9_turzx_draw_vehicle", 22.0, 0.0, (46, 66, 110), (96, 130, 186), on_cam=True)
  assert rl_calls == [], rl_calls                   # no dark windshield box, no side red tail lamps, no shadow
  assert len(rounded) == 1, rounded
  x, y, w, h, radius, fill, outline, width = rounded[0]
  assert abs(h - w * 0.62) < 1e-9 and abs(out[2] - w) < 1e-9 and abs(out[1] - y) < 1e-9
  assert len(fill) == 4 and fill[3] <= 24 and fill[:3] == (22, 28, 44)   # the opaque blue body fill is ignored
  assert outline == (96, 130, 186, 235) and width == 1.6


def test_k9_turzx_draw_vehicle_3d_road_keeps_the_body_shape():
  fill, edge = (46, 66, 110), (96, 130, 186)
  out, rounded, rl_calls = _vehicle("_k9_turzx_draw_vehicle", 22.0, 0.0, fill, edge, on_cam=False)
  assert [c[0] for c in rl_calls] == ["draw_ellipse", "draw_ellipse", "draw_rectangle_rec",
                                     "draw_rectangle_rec"], rl_calls
  assert len(rounded) == 2, rounded                 # body + windshield box
  x, y, w, h, radius, bfill, boutline, width = rounded[0]
  _, _, _, _, _, wfill, woutline, _ = rounded[1]
  assert abs(h - w * 0.62) < 1e-9 and abs(out[2] - w) < 1e-9 and abs(out[1] - y) < 1e-9
  assert bfill == fill and boutline == edge and width == 1.5   # caller's body fill / rim, 6a8ad2c15 shape
  assert wfill == (18, 26, 46) and woutline is None
  assert rl_calls[0][1][4] == (0, 0, 0, 60) and rl_calls[1][1][4] == (0, 0, 0, 110)
  assert rl_calls[2][1][1] == (255, 60, 80, 255) and rl_calls[3][1][1] == (255, 60, 80, 255)


def test_car_boxes_are_still_recorded_for_the_text_keep_out():
  for on_cam in (False, True):
    r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
    r._k9_cam_proj = _CamProj() if on_cam else None
    r._k9l_cars, r._k9l_car_rec = [], ()
    r._rounded_rect = lambda *a, **k: None
    saved = cr.rl
    cr.rl = _RLRecorder()
    try:
      r._k9l_vehicle(22.0, 0.0, True)
      r._k9l_vehicle(38.0, -3.6, False)
    finally:
      cr.rl = saved
    assert len(r._k9l_cars) == 2


class _V:
  def __init__(self, x, y=None):
    self.x, self.y = float(x), float(y if y is not None else x)


class _LineRL:
  def __init__(self):
    self.lines = []

  def Vector2(self, x, y):
    return _V(x, y)

  def Color(self, *a):
    return a

  def draw_line_ex(self, a, b, w, c):
    self.lines.append((a.x, a.y, b.x, b.y, w, c))

  def draw_rectangle_gradient_v(self, *a):
    pass


def _road_renderer(monkeypatch, *, on_cam):
  rl = _LineRL()
  monkeypatch.setattr(cr, "rl", rl)
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.k9_hud_smooth = False
  r.k9_hud_res = False
  r._k9_alpha = {}
  r._k9_cx = cr.K9L_CX
  r._k9_geo = cr.K9L_ROAD_GEO
  r._k9_exp1_cam = None
  r._k9_cam_proj = _CamProj() if on_cam else None
  r._ego_car_texture = None
  r._k9_turzx_ego_load_tried = True
  r._k9l_text = lambda *a, **k: 0.0
  r._k9l_width = lambda *a, **k: 40.0
  r._k9_turzx_draw_ego = lambda: None
  r._k9_old_path_band = lambda *a, **k: None
  r._k9l_navi_rects = lambda st: []
  r._k9l_top_rects = lambda st: []
  return r, rl


def _k9_road_state():
  import render_gear_screens as rg
  from k9_hud_road_state import road_state
  return road_state(replace(rg.synthetic_state("D"), car_fingerprint="KIA_K9"))


def test_camera_mode_road_lines_do_not_extend_to_the_scene_top(monkeypatch):
  # 2026-12-28: with the camera picture as the road (on_cam) every kerb / adjacent lane / ego lane line is called
  # with extend_top=False, so nothing is drawn up to the scene top as an X over the video.
  state = _k9_road_state()
  for on_cam in (True, False):
    r, _ = _road_renderer(monkeypatch, on_cam=on_cam)
    line_flags, band_flags, vehicles = [], [], []
    r._k9_turzx_line = lambda pts, color, width_m, glow, dashed, alpha=1.0, extend_top=False: line_flags.append(extend_top)
    r._k9_turzx_band = lambda *a, **k: band_flags.append(k.get("extend_top", False))
    r._k9l_vehicle = lambda *a, **k: vehicles.append(a) or (0.0, 0.0, 18.0)
    r._k9l_draw_road_inner(state)
    assert len(line_flags) == 6, line_flags            # 2 kerbs + 1 adjacent left + 1 adjacent right + ego L + ego R
    assert all(f is not on_cam for f in line_flags), (on_cam, line_flags)
    assert vehicles, "cars are drawn in both modes"
    if on_cam:
      assert band_flags == []                          # no painted asphalt over the camera picture
    else:
      assert band_flags == [True]                      # 3D road keeps filling the top


def test_k9_turzx_line_never_extends_top_while_on_camera(monkeypatch):
  # defense in _k9_turzx_line: even if a caller passes extend_top=True, the camera picture (on_cam) stops at the data end
  lane = [(float(f), -1.8 - 0.0005 * f * f) for f in range(0, 121, 3)]
  r, rl = _road_renderer(monkeypatch, on_cam=True)
  r._k9_turzx_line(lane, (255, 255, 255), 0.09, False, False, 1.0, extend_top=True)
  top = r._k9_scene_top_y()
  assert rl.lines and not any(abs(b[3] - top) < 1e-6 for b in rl.lines)
  # 3D road (not on_cam) still reaches the scene top
  r3d, rl3d = _road_renderer(monkeypatch, on_cam=False)
  r3d._k9_turzx_line(lane, (255, 255, 255), 0.09, False, False, 1.0, extend_top=True)
  assert rl3d.lines and abs(rl3d.lines[-1][3] - r3d._k9_scene_top_y()) < 1e-6
