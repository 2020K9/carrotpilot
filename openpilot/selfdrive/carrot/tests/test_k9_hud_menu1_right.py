"""2026-12-25 (준이님 old K9 외부 HUD photo / "맨오른쪽저건 왜넣은거임"): the KIA_K9 driving screen is the 3-panel K9
scene again, always on:
  left   x   32 ..  376  차선 위치 + 조향 학습 (12 learned values on 6 rows) + NOO / ATC badges
  middle x  392 .. 1392  3D road, or the ClusterHudCameraViewMode 2/3/4 camera (scissored to this middle scene only)
  right  x 1408 .. 1888  콤마 / 젯슨 diagnostics  (screen-right block, the K9HudNavdy 2 block)
No separate blue 내비 column at 1124 .. 1916.

K9HudNavdy (나브디) is gone completely (2026-12-25 "나브디 지우라고"): no setting, no Navdy grey road / sprite look,
no navdy assets. The look is fixed in cluster/main.py (style 1, res True, smoothing off) with the plain K9 road look."""
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER))

import cluster_renderer as cr  # noqa: E402
import k9_drive_badges as badges  # noqa: E402

MAIN = CLUSTER / "main.py"
RENDERER = CLUSTER / "cluster_renderer.py"


def test_main_sets_the_photo_look_without_the_k9hudnavdy_setting():
  src = MAIN.read_text()
  assert "K9HudNavdy" not in src and "K9HudNavdyParamReader" not in src   # setting stays removed (12/24)
  assert src.count("renderer.set_k9_hud_style(1)") == 1
  assert src.count("renderer.set_k9_hud_res(True)") == 1
  assert src.count("renderer.set_k9_hud_smooth(False)") == 1
  # 나브디(12/25): no navdy call in main.py and no navdy code / constants / assets left in the renderer
  assert "set_k9_hud_navdy" not in src and "set_k9_hud_menu" not in src
  assert "set_k9_hud_3d" not in src and "K9_MENU_FPS_POLICY" not in src   # 3 (3D board) removed
  renderer = RENDERER.read_text()
  for gone in ("K9_NAVDY_", "K9_LOOK_NAVDY", "_k9_navdy", "k9_navdy_on", "def k9_look", "k9_hud_navdy"):
    assert gone not in renderer, gone
  cluster = CLUSTER / "assets" / "images" / "navdy"
  assert not cluster.exists() and not (CLUSTER / "make_k9_navdy_ego.py").exists()
  assert not (CLUSTER / "assets" / "images" / "k9_navdy_ego.png").exists()


def test_renderer_k9_turzx_route_is_on():
  renderer = RENDERER.read_text()
  assert "k9_road = self._k9_turzx_active(state)" in renderer
  assert "elif k9_road:" in renderer
  # the K9 scene returns before the standard driving HUD / navi live panel (the blue 내비 column)
  branch = renderer[renderer.index("        elif k9_road:"):]
  branch = branch[:branch.index("        else:")]
  assert "_k9_turzx_draw_hud(state, signal_lights)" in branch and "return" in branch
  assert "_draw_navi_live_panel" not in branch and "_draw_driving_hud_content" not in branch


def _state(**kw):
  base = dict(car_fingerprint="KIA_K9", onroad=True, gear_text="D", left_signal=False, right_signal=False, alert=None)
  base.update(kw)
  return SimpleNamespace(**base)


def test_k9_turzx_active_only_for_kia_k9_driving_default_screen():
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  assert r._k9_turzx_active(_state()) is True
  assert r._k9_turzx_active(_state(car_fingerprint="KIA_K9_PHEV")) is True   # prefix match as before
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  assert r._k9_turzx_active(_state(gear_text="R")) is False
  assert r._k9_turzx_active(_state(onroad=False)) is False
  assert r._k9_turzx_active(_state(car_fingerprint="HYUNDAI_IONIQ_5")) is False
  # 2026-12-28: camera view modes 2/3/4 use the upstream camera UI, not the K9 3-panel scene
  for cam in (2, 3, 4):
    assert r._k9_turzx_active(_state(camera_view_mode=cam)) is False
  for cam in (0, 1):
    assert r._k9_turzx_active(_state(camera_view_mode=cam)) is True
  for mode in (cr.CLUSTER_SCREEN_MODE_NAVI, cr.CLUSTER_SCREEN_MODE_DEBUG, cr.CLUSTER_SCREEN_MODE_TRIP_REPORT):
    r.screen_mode = mode
    assert r._k9_turzx_active(_state()) is False
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  assert r._k9_turzx_active(_state(car_fingerprint="")) is False


def test_three_panels_and_no_navi_column():
  """left list 32..376 | middle scene 392..1392 | right diagnostics 1408..1888 on the 1920 screen."""
  left = (cr.K9L_EDGE, cr.K9L_EDGE + cr.K9L_LIST_W)                              # 32 .. 376
  scene_x0 = cr.K9L_SCENE_X0                                                     # 392
  scene_x1 = cr.K9L_SCENE_X0 + (cr.K9L_SCENE_X1 - cr.K9L_SCENE_X0) * cr.K9R_SCENE_S   # 392 + 1160 * 0.862 = 1392
  right = (cr.K9R_X0, cr.K9R_X0 + cr.K9R_W)                                      # 1408 .. 1888
  assert left == (32.0, 376.0) and right == (1408.0, 1888.0)
  assert scene_x0 - left[1] >= 8.0 and right[0] - scene_x1 >= 8.0                # air between the panels
  assert scene_x1 > cr.NAVI_LIVE_PANEL_X                                         # the K9 scene owns the full width...
  assert right[1] <= cr.DESIGN_WIDTH and cr.DESIGN_WIDTH - right[1] <= cr.K9L_EDGE  # ...up to the right edge margin
  # the diagnostics block is the one the K9HudNavdy 2 screen-right block drew (moved right by K9R_SWAP_DX)
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  assert cr.K9L_EDGE + cr.K9R_SWAP_DX == cr.K9R_X0
  texts, _bars = r.k9_res_layout(_res_state(), width=lambda text, size: len(text) * size * 0.9, page=0)
  assert texts and all(cr.K9L_EDGE <= x <= cr.K9L_EDGE + cr.K9R_W for _t, x, _b, _s, _c in texts)
  assert all(cr.K9R_TOP <= base <= cr.K9R_BOTTOM for _t, _x, base, _s, _c in texts)


def _res_state(**kw):
  base = dict(comma_diag={"cpu": 31.0, "gpu": 9.0, "mem_pct": 44.0, "cores": [21, 15, 8, 30],
                          "temps": [("CPU", 52.0, [50.0, 54.0])], "thermal": "OK", "fan_pct": 35.0, "power_w": 4.2,
                          "model_ms": 21.3, "roundtrip_ms": 44.1, "car_rx_age_s": 0.08},
              actual_fps=20.0)
  base.update(kw)
  return SimpleNamespace(**base)


def test_camera_modes_are_scissored_to_the_middle_scene_only(monkeypatch):
  """ClusterHudCameraViewMode 2/3/4 on the K9 D screen: the camera picture is drawn inside the scene scissor of
  _k9l_draw_hud (x K9L_SCENE_X0 .. + (K9L_SCENE_X1 - K9L_SCENE_X0) * K9R_SCENE_S), so both side panels stay clear."""
  x0 = cr.K9L_SCENE_X0
  w = (cr.K9L_SCENE_X1 - cr.K9L_SCENE_X0) * cr.K9R_SCENE_S
  assert (x0, round(x0 + w, 3)) == (392.0, 1392.0)                 # left list ends 376, right block starts 1408
  assert x0 >= cr.K9L_EDGE + cr.K9L_LIST_W + 8.0
  assert x0 + w <= cr.K9R_X0 - 8.0
  # the camera projection fills k9_cam_scene_rect(): that rect (scene drawing coordinates of the res scene) maps to
  # exactly the scissor on screen: screen_x = K9L_SCENE_X0 + K9R_SCENE_S * (x - K9L_SCENE_X0)
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.k9_hud_res = True
  rect = r.k9_cam_scene_rect()
  left = cr.K9L_SCENE_X0 + cr.K9R_SCENE_S * (rect.x - cr.K9L_SCENE_X0)
  right = cr.K9L_SCENE_X0 + cr.K9R_SCENE_S * (rect.x + rect.width - cr.K9L_SCENE_X0)
  top = cr.K9R_SCENE_DY + cr.K9R_SCENE_S * rect.y
  bottom = cr.K9R_SCENE_DY + cr.K9R_SCENE_S * (rect.y + rect.height)
  assert (round(left, 3), round(right, 3)) == (x0, round(x0 + w, 3))
  assert (round(top, 3), round(bottom, 3)) == (0.0, cr.DESIGN_HEIGHT)   # full screen height (12/19 top fill kept)
  # renderer source: the scissor in _k9l_draw_hud and the camera drawn inside _k9l_draw_road (same scissor)
  src = RENDERER.read_text()
  body = src[src.index("    def _k9l_draw_hud("):src.index("    def _k9l_draw_drive_badges(")]
  assert "rl.begin_scissor_mode(int(K9L_SCENE_X0 * sx), 0, int((K9L_SCENE_X1 - K9L_SCENE_X0) * k * sx)" in body
  assert "self._k9l_draw_road(state)" in body
  assert "self._k9l_draw_left(state)" in body and "self._k9l_draw_right(state)" in body
  # left / right blocks are drawn after the scene scissor is closed (scissor covers only the middle scene)
  assert body.index("rl.end_scissor_mode()") < body.index("self._k9l_draw_left(state)")
  # camera background draws into k9_cam_scene_rect() (the scene) and is clipped by that same scissor
  cam = src[src.index("    def _k9_cam_background("):src.index("    def _k9l_draw_road(")]
  assert "self._camera_overlay_projection(state, self.k9_cam_scene_rect())" in cam


def test_render_dispatches_kia_k9_to_the_k9_three_panel_scene(monkeypatch):
  """render() of a KIA_K9 in D draws the K9 scene only: no standard driving HUD, no navi live panel (내비 column)."""
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  monkeypatch.setattr(r, "_lane_confidence_hold_indices", lambda state: frozenset())
  monkeypatch.setattr(r, "_road_edge_hold_sides", lambda state: frozenset())
  monkeypatch.setattr(r, "_ev6_park_screen_active", lambda state: False)
  monkeypatch.setattr(r, "_ev6_reverse_screen_active", lambda state: False)
  monkeypatch.setattr(r, "_profile_start", lambda: 0.0)
  monkeypatch.setattr(r, "_profile_add", lambda *a: None)
  r._korean_font = None
  r._font = None
  r._k9_cx = cr.K9L_CX
  monkeypatch.setattr(r, "k9_indicator_y", lambda: cr.K9L_IND_Y, raising=False)
  called = []
  monkeypatch.setattr(r, "_k9_turzx_draw_hud", lambda state, lights: called.append("k9"))
  monkeypatch.setattr(r, "_k9_turzx_draw_alert", lambda alert: called.append("alert"))
  monkeypatch.setattr(r, "_draw_hud", lambda *a, **k: called.append("standard"))
  monkeypatch.setattr(r, "_render_world", lambda *a, **k: called.append("world"))
  from openpilot.common import indicator_display
  monkeypatch.setattr(indicator_display, "draw", lambda *a, **k: called.append("indicator"))
  cr.ClusterUiRenderer.render(r, _state(alert=None))
  assert called == ["k9", "indicator", "alert"]
  called.clear()
  cr.ClusterUiRenderer.render(r, _state(car_fingerprint="HYUNDAI_IONIQ_5", alert=None))
  assert "standard" in called and "world" in called and "k9" not in called


def test_left_list_six_learned_rows_fit_above_the_badges(monkeypatch):
  """12 learned values on 6 rows (2 items per row) with the compact list tiers; lines end above NOO / ATC (y 418)."""
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.k9_res_page = 0
  caps = {"title": 23.3, "label": 21.0, "value": 22.2, "unit": 21.0}
  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9t_cap", lambda self, lux, kind: caps[kind])
  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9t_w",
                      lambda self, lux, kind, text: len(text) * (20.0 if kind == "value" else 18.0))
  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9t_slot", lambda self, lux, units: 34.0)
  labels, values, titles = [], [], []

  def k9t(self, lux, kind, text, x, base, color, anchor="left"):
    if kind == "label":
      labels.append((text, x, base, self._k9t_size("label")))
    elif kind == "title":
      titles.append((text, self._k9t_size("title")))
    return 10.0

  def k9t_value(self, lux, x1, base, value, color, slot):
    values.append((value, x1, base, slot, getattr(self, "_k9t_size_scale", 1.0)))
    return x1 - 50.0

  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9t", k9t)
  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9t_value", k9t_value)
  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9l_hair", lambda self, *a, **k: None)
  monkeypatch.setattr(cr.ClusterUiRenderer, "_k9t_list_tiers", None, raising=False)

  state = _lat_state()
  r._k9t_list(state, True, cr.K9L_RIGHT_X, cr.K9L_RIGHT_X1, 8.0, 462.0)
  assert getattr(r, "_k9t_list_tiers", None) is None               # override restored after the list

  # compact list tiers, not the photo 24 / 38 tiers
  assert (cr.K9T_LIST_TIERS["title"], cr.K9T_LIST_TIERS["label"], cr.K9T_LIST_TIERS["value"]) == (20.0, 18.0, 24.0)
  assert labels[0][3] == 18.0                                     # label tier
  assert titles[:2] == [("차선 위치", 20.0), ("조향", 20.0)]       # list titles use the compact title tier
  assert [t for t, *_ in labels].count("조향") == 0
  learned_labels = [t for t, *_ in labels if t.startswith("학습")]
  assert len(learned_labels) == 11 and len(values) == 12           # 12 values: 11 labels start with 학습 (마찰 sits beside 학습 횡가속)
  # 6 learned rows: 2 values on each of 6 value baselines, all in the left list box
  ys = sorted({round(v[2], 3) for v in values})
  assert len(ys) == 6
  for y in ys:
    assert y <= cr.K9T_LIST6_BOTTOM < badges.BADGE_SPOTS[0][1]     # last value baseline 414 < badge top 418
  assert ys[-1] == pytest.approx(cr.K9T_LIST6_BOTTOM)
  assert ys[0] > 120.0
  # neighbouring rows keep their value cap (22.2 px) plus at least 2 px air: no row touches the next label
  label_ys = sorted({round(b, 3) for _t, _x, b, _s in labels})
  assert all(b - a >= caps["label"] for a, b in zip(label_ys, label_ys[1:]))
  # every learned value is right-aligned at its half's right edge (x1), inside the list (32..376)
  for _v, x1, _base, slot, _scale in values:
    assert cr.K9L_RIGHT_X <= x1 <= cr.K9L_RIGHT_X1
    assert slot <= 40.0 and (_v.endswith(("초", "°", "%", "cm")) or slot == 0.0)

  # learning 코바 '+12/+8/+5cm' (wider than the 172 px half) shrinks just itself to fit; the other 11 keep size 1.0
  shrunk = [(v, sc) for v, _x, _b, _s, sc in values if sc < 1.0]
  assert len(shrunk) == 1 and shrunk[0][0] == "+12/+8/+5cm" and 0.5 < shrunk[0][1] < 1.0, shrunk
  assert all(sc == 1.0 for v, _x, _b, _s, sc in values if v != "+12/+8/+5cm")


def _lat_state():
  return SimpleNamespace(
      k9_lane_offset_m=None, k9_lane_gap_left_m=None, k9_lane_gap_right_m=None,
      applied_steer_ratio=12.9, applied_steer_delay_s=0.2, delay_learn_perc=63, delay_learn_s=0.24,
      torque_learn_perc=61, torque_learn_lat_accel_factor=2.5, torque_learn_friction=0.13,
      torque_filtered_lat_accel_factor=2.745, torque_filtered_friction=0.1046, learned_steer_ratio=13.4167,
      learned_kp=1.035, learned_ki=0.1, learned_kf=0.995, learned_kd=0.05,
      learned_angle_offset_deg=0.12, learned_stiffness_factor=1.03, learned_laneless_centering=80,
      learned_kova_shifts=(0.12, 0.08, 0.05))
