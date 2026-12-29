"""2026-12-28 (준이님 "일반카메라 내가보낸것처럼 해놓고 오른쪽 상단 엇셀.스티어 제거후 토크.횡가속 넣어놔",
approved preview downloads/cam_upstream_torque_preview.jpg): KIA_K9 camera view modes 2 / 3 / 4
(cluster_camera_view_is_road_camera) go back to the upstream original external HUD camera UI:

- K9 3-panel scene (_k9_turzx_active) is False there; render() takes the standard path:
  _render_world -> _draw_camera_background + _draw_camera_projected_overlay (camera picture filling the whole
  driving area 0 .. 1124, no K9 center clip), then _draw_hud -> _draw_driving_hud_content (standard top clock /
  JetSON temperature badge, left speed limit / speed / gear block, bottom-right TPMS, learned value lines).
- 3D modes 0 / 1 (not on_cam) keep the K9 3-panel scene and the 4a3e2b6 body / windshield / red tail light
  restoration untouched; the shared 3D-mode drawing (_draw_vehicle etc.) is not touched at all.
- The upstream camera HUD's upper-right accel / steer gauges (_draw_accel_block / _draw_steering_output_block) are
  not drawn in K9 camera mode; the same K9 torque + real-time torque-gain lateral acceleration (latAccelFactor)
  2-row bar (TorqueBarWatch, x1000 integer, inverted bar 1500 -> 100 % .. 3500 -> 0 %, 4.0 s red blink + frozen
  values on EPS fault / high-torque release) is drawn in their upper-right place.
"""
import sys
import time as real_time
from pathlib import Path
from types import SimpleNamespace as NS

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER))

import cluster_renderer as cr  # noqa: E402


def _state(**kw):
  base = dict(car_fingerprint="KIA_K9", onroad=True, gear_text="D", camera_view_mode=2,
              left_signal=False, right_signal=False, alert=None, navi_dashboard=None,
              left_lane_line_confidence=None, right_lane_line_confidence=None, debug_ui_visible=False)
  base.update(kw)
  return NS(**base)


def _renderer():
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  r.panel_layout = cr.CLUSTER_PANEL_LAYOUT_DRIVING_LEFT
  r.width, r.height = cr.DESIGN_WIDTH, cr.DESIGN_HEIGHT
  r._korean_font = r._font = None
  r.theme_mode = "dark"
  r._k9_cx = cr.K9L_CX
  return r


# ---- routing: K9 camera modes = upstream camera UI, 3D modes = K9 3-panel --------------------------------------

@pytest.mark.parametrize("cam", (2, 3, 4))
def test_render_k9_camera_mode_uses_standard_camera_ui_path(monkeypatch, cam):
  r = _renderer()
  called = []
  monkeypatch.setattr(r, "_lane_confidence_hold_indices", lambda state: frozenset())
  monkeypatch.setattr(r, "_road_edge_hold_sides", lambda state: frozenset())
  monkeypatch.setattr(r, "_ev6_park_screen_active", lambda state: False)
  monkeypatch.setattr(r, "_ev6_reverse_screen_active", lambda state: False)
  monkeypatch.setattr(r, "_profile_start", lambda: 0.0)
  monkeypatch.setattr(r, "_profile_add", lambda *a: None)
  monkeypatch.setattr(r, "k9_indicator_y", lambda: cr.K9L_IND_Y, raising=False)
  monkeypatch.setattr(r, "_k9_turzx_draw_hud", lambda state, lights: called.append("k9"))
  monkeypatch.setattr(r, "_k9_turzx_draw_alert", lambda alert: called.append("k9_alert"))
  monkeypatch.setattr(r, "_draw_hud", lambda *a, **k: called.append("standard_hud"))
  monkeypatch.setattr(r, "_render_world", lambda *a, **k: called.append("world"))
  monkeypatch.setattr(r, "_draw_alert_overlay", lambda *a, **k: called.append("alert"))
  from openpilot.common import indicator_display
  monkeypatch.setattr(indicator_display, "draw", lambda *a, **k: called.append("indicator"))
  cr.ClusterUiRenderer.render(r, _state(camera_view_mode=cam))
  assert called == ["world", "standard_hud", "indicator", "alert"], called
  # 3D modes 0 / 1 keep the K9 3-panel scene (not touched)
  for cam3d in (0, 1):
    called.clear()
    cr.ClusterUiRenderer.render(r, _state(camera_view_mode=cam3d))
    assert called == ["k9", "indicator", "k9_alert"], (cam3d, called)


def test_render_world_k9_camera_mode_draws_camera_background_and_overlay(monkeypatch):
  r = _renderer()
  called = []
  monkeypatch.setattr(r, "_profile_start", lambda: 0.0)
  monkeypatch.setattr(r, "_profile_add", lambda *a: None)
  monkeypatch.setattr(r, "_scene_for_state", lambda *a, **k: object())
  monkeypatch.setattr(r, "_highlight_lane_lit", lambda *a, **k: False)
  monkeypatch.setattr(r, "_select_camera_overlay_stream", lambda state: False)
  monkeypatch.setattr(r, "_camera_overlay_projection", lambda state: object())
  monkeypatch.setattr(r, "_draw_camera_background", lambda state, proj: called.append("camera_bg"))
  monkeypatch.setattr(r, "_draw_camera_projected_overlay", lambda scene, state, proj: called.append("camera_overlay"))
  monkeypatch.setattr(r, "_draw_scene", lambda *a, **k: called.append("scene3d"))
  monkeypatch.setattr(r, "_close_live_road_camera", lambda: None)
  monkeypatch.setattr(cr, "rl", NS(clear_background=lambda *a: None))
  monkeypatch.setattr(cr, "rl_color", lambda *a, **k: a)
  state = _state(camera_view_mode=2)
  cr.ClusterUiRenderer._render_world(r, state, (False, False))
  assert called == ["camera_bg", "camera_overlay"], called
  called.clear()
  cr.ClusterUiRenderer._render_world(r, _state(camera_view_mode=0), (False, False))
  assert called == ["scene3d"], called


# ---- accel / steer removed, K9 torque + lateral acceleration 2-row bar in their upper-right place ---------------

def _content_probe(monkeypatch, state, screen_mode=cr.CLUSTER_SCREEN_MODE_DEFAULT):
  r = _renderer()
  called = []
  monkeypatch.setattr(cr, "rl", NS(rl_push_matrix=lambda: None, rl_pop_matrix=lambda: None,
                                   rl_translatef=lambda *a: None, rl_scalef=lambda *a: None))
  monkeypatch.setattr(r, "_profile_start", lambda: 0.0)
  monkeypatch.setattr(r, "_profile_add", lambda *a: None)
  monkeypatch.setattr(r, "_draw_speed_block", lambda st, **k: called.append(("speed_block", k)))
  monkeypatch.setattr(r, "_draw_accel_block", lambda st: called.append("accel_block"))
  monkeypatch.setattr(r, "_draw_steering_output_block", lambda st: called.append("steer_block"))
  monkeypatch.setattr(r, "_k9l_draw_torque_bars", lambda st, **k: called.append(("k9_torque_bars", k)))
  monkeypatch.setattr(r, "_turn_signal_center_x_offset", lambda st, side: 0.0)
  monkeypatch.setattr(r, "_draw_turn_signal", lambda *a, **k: called.append("turn_signal"))
  monkeypatch.setattr(r, "_draw_drive_status", lambda st: called.append("drive_status"))
  monkeypatch.setattr(r, "_draw_lane_confidence", lambda *a, **k: called.append("lane_conf"))
  monkeypatch.setattr(r, "_draw_navi_media", lambda *a, **k: called.append("navi_media"))
  monkeypatch.setattr(r, "_draw_center_clock", lambda st, **k: called.append("center_clock"))
  cr.ClusterUiRenderer._draw_driving_hud_content(r, state, screen_mode, False, False)
  return called


def test_k9_camera_hud_has_no_accel_steer_and_draws_torque_panel(monkeypatch):
  for cam in (2, 3, 4):
    called = _content_probe(monkeypatch, _state(camera_view_mode=cam))
    names = [c[0] if isinstance(c, tuple) else c for c in called]
    assert "accel_block" not in names and "steer_block" not in names, names
    torque = [c for c in called if isinstance(c, tuple) and c[0] == "k9_torque_bars"]
    assert len(torque) == 1 and torque[0][1].get("camera") is True, called
    # standard upstream HUD parts still drawn
    assert {"speed_block", "turn_signal", "drive_status", "center_clock"} <= set(names), names
  # K9 3D modes 0 / 1 and other cars in camera mode: accel / steer stay, no K9 camera torque panel
  for st in (_state(camera_view_mode=0), _state(camera_view_mode=1), _state(car_fingerprint="HYUNDAI_IONIQ_5")):
    called = _content_probe(monkeypatch, st)
    names = [c[0] if isinstance(c, tuple) else c for c in called]
    assert "accel_block" in names and "steer_block" in names and "k9_torque_bars" not in names, (st, names)


def test_camera_torque_panel_box_is_upper_right_in_the_camera_area_above_tpms():
  r = _renderer()
  x0, y0, x1, y1 = r._k9l_camera_torque_panel_rect()
  assert (x0, y0, x1, y1) == (cr.K9_CAM_TORQUE_PANEL_X0, cr.K9_CAM_TORQUE_PANEL_Y0,
                              cr.K9_CAM_TORQUE_PANEL_X1, cr.K9_CAM_TORQUE_PANEL_Y1)
  # inside the 1124 px camera area (left of the navigation panel), right upper corner
  assert 0.0 < x0 < x1 <= cr.NAVI_LIVE_PANEL_X
  assert cr.NAVI_LIVE_PANEL_X - x1 <= 16.0 and x0 >= 800.0
  assert 0.0 < y0 < y1 < 200.0
  # where accel / steer gauges sat: x centers 968 / 1046 (columns 937..1077), y 44..161
  assert x0 <= cr.SIDE_GAUGE_LEFT_CENTER_X - cr.SIDE_GAUGE_WIDTH * 0.5
  assert x1 >= cr.SIDE_GAUGE_LEFT_CENTER_X + cr.SIDE_GAUGE_COLUMN_GAP + cr.SIDE_GAUGE_WIDTH * 0.5
  assert y0 <= cr.SIDE_GAUGE_VALUE_Y and y1 >= cr.SIDE_GAUGE_BOTTOM + cr.SIDE_GAUGE_LABEL_OFFSET
  # above the bottom-right TPMS car icon (top at TPMS_STATUS_CAR_CENTER_Y - TPMS_STATUS_ICON_H / 2 = 390.5)
  tpms_top = cr.TPMS_STATUS_CAR_CENTER_Y - cr.TPMS_STATUS_ICON_H * 0.5
  assert y1 + 100.0 <= tpms_top
  # clear of the top clock (centre 315) and JetSON temperature badge (centre 474)
  assert x0 > cr.EGPU_STATUS_CENTER_X + 150.0
  assert y0 > 0.0 and y1 <= cr.DESIGN_HEIGHT - 8.0
  # same box must not overlap the K9 3-panel bottom-left torque panel
  bx0, by0, bx1, by1 = r._k9l_torque_panel_rect()
  assert x1 < bx0 or x0 > bx1 or y1 < by0 or y0 > by1


def test_camera_torque_panel_draws_the_same_rows_in_its_box(monkeypatch):
  from PIL import ImageFont
  clock = {"t": 500.0}
  monkeypatch.setattr(cr, "time", NS(monotonic=lambda: clock["t"], perf_counter=real_time.perf_counter,
                                     localtime=real_time.localtime, strftime=real_time.strftime,
                                     time=real_time.time, sleep=real_time.sleep, thread_time=real_time.thread_time))
  r = _renderer()
  rects, texts, bars = [], [], []
  r._rounded_rect = lambda *a: rects.append(a)
  r._k9l_width = lambda text, size, **k: 0.0
  r._k9l_text = lambda text, x, y, size, color, **k: texts.append((text, x, k.get("base"), size, color))
  r._k9l_torque_bar = lambda *a: bars.append(a)
  state = lambda torque, laf, fault_t=False: NS(
      steering_output=torque, steering_output_kind="torque", steer_torque_max=None,
      torque_gain_lat_accel_factor=laf, steer_fault_temporary=fault_t, steer_fault_permanent=False)
  x0, y0, x1, y1 = r._k9l_camera_torque_panel_rect()
  r._k9l_draw_torque_bars(state(-312.0, 2.10), camera=True)       # 76 % orange, 횡가속 2100 green (bar 70 %)
  assert rects[0] == (x0, y0, x1 - x0, y1 - y0, cr.K9_CAM_TORQUE_PANEL_RADIUS, cr.K9_CAM_TORQUE_PANEL_FILL,
                      cr.K9_CAM_TORQUE_PANEL_EDGE, cr.K9_CAM_TORQUE_PANEL_EDGE_W)
  assert texts == [("토크 312/409 · 76%", x0 + cr.K9_CAM_TORQUE_PANEL_PAD, cr.K9_CAM_TORQUE_ROW_BASE0,
                    cr.K9_CAM_TORQUE_TEXT_SIZE, cr.K9_TORQUE_COLOR_ORANGE),
                   ("횡가속 2100", x0 + cr.K9_CAM_TORQUE_PANEL_PAD, cr.K9_CAM_TORQUE_ROW_BASE0 + cr.K9_CAM_TORQUE_ROW_STEP,
                    cr.K9_CAM_TORQUE_TEXT_SIZE, cr.K9_TORQUE_COLOR_GREEN)]
  assert len(bars) == 2
  for i, (bx, by, bw, bh, fraction, color) in enumerate(bars):
    assert bx == x0 + cr.K9_CAM_TORQUE_PANEL_PAD and bw == (x1 - x0) - 2.0 * cr.K9_CAM_TORQUE_PANEL_PAD
    assert by == cr.K9_CAM_TORQUE_ROW_BASE0 + i * cr.K9_CAM_TORQUE_ROW_STEP + cr.K9_CAM_TORQUE_BAR_DY
    assert bh == cr.K9_CAM_TORQUE_BAR_H and by + bh < y1 and 0.0 <= fraction <= 1.0
  assert bars[0][4] == pytest.approx(312.0 / 409.0) and bars[0][5] == cr.K9_TORQUE_COLOR_ORANGE
  assert bars[1][4] == pytest.approx(0.70) and bars[1][5] == cr.K9_TORQUE_COLOR_GREEN

  # steerFaultTemporary: BOTH rows blink red for 4.0 s and hold 100 (24 %) / 2100 (12-29 '에러풀림.순간풀림시 깜빡임' ·
  # '4초간 수치고정 깜빡이')
  clock["t"] = 510.0
  r._k9l_draw_torque_bars(state(100.0, 2.10, fault_t=True), camera=True)
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-2][0] == "토크 100/409 · 24%"
  assert texts[-1][0] == "횡가속 2100" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  assert bars[-1][5] == cr.K9_TORQUE_COLOR_RED
  clock["t"] = 511.1
  r._k9l_draw_torque_bars(state(100.0, 2.10), camera=True)          # off-phase of the blink -> held colours (green)
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN and texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN
  clock["t"] = 513.5
  r._k9l_draw_torque_bars(state(0.0, 2.50), camera=True)            # torque fell to 0 / LAF changed: values stay frozen
  assert texts[-2][0] == "토크 100/409 · 24%" and texts[-1][0] == "횡가속 2100"
  clock["t"] = 514.05
  r._k9l_draw_torque_bars(state(0.0, 2.50), camera=True)            # 4.05 s after the fault: blink over, live values
  assert texts[-2][0] == "토크 0/409 · 0%" and texts[-1][0] == "횡가속 2500"

  # missing lateral acceleration: the LAF row blinks red with '횡가속 --', torque row keeps its colour
  clock["t"] = 520.0
  r._k9l_draw_torque_bars(state(20.0, None), camera=True)
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  assert texts[-1][0] == "횡가속 --" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED

  # high-torque release edge in camera mode: both rows red, frozen at 409 / 100 % and 2100 for 4 s, then live again
  clock["t"] = 525.0
  r._k9l_draw_torque_bars(state(409.0, 2.10), camera=True)
  clock["t"] = 525.1
  r._k9l_draw_torque_bars(state(0.0, 2.10), camera=True)
  assert texts[-2][0] == "토크 409/409 · 100%" and texts[-2][4] == cr.K9_TORQUE_COLOR_RED
  assert bars[-2][4] == pytest.approx(1.0) and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-1][0] == "횡가속 2100" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  assert bars[-1][4] == pytest.approx(0.70) and bars[-1][5] == cr.K9_TORQUE_COLOR_RED
  clock["t"] = 529.09
  r._k9l_draw_torque_bars(state(0.0, 2.10), camera=True)            # 3.99 s after: still frozen + blinking
  assert texts[-2][0] == "토크 409/409 · 100%" and texts[-1][0] == "횡가속 2100"
  clock["t"] = 529.11
  r._k9l_draw_torque_bars(state(0.0, 2.10), camera=True)            # 4.01 s after: blink over, live 0 % / 2100
  assert texts[-2][0] == "토크 0/409 · 0%" and texts[-1][0] == "횡가속 2100"
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN and texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN

  # the row strings fit inside the camera panel width (same font / metrics as the K9 3-panel panel); the widest
  # '토크 409/409 · 100%' line is shrunk to the bar width by the existing panel rule (size *= bar_w / tw)
  inner_w = (x1 - x0) - 2.0 * cr.K9_CAM_TORQUE_PANEL_PAD
  kr = ImageFont.truetype(str(cr.K9L_KR_FONT_PATH), round(cr.K9_CAM_TORQUE_TEXT_SIZE * cr.K9L_KR_INK))
  for text in ("토크 0/409 · 0%", "토크 26/409 · 6%", "토크 312/409 · 76%", "횡가속 1500", "횡가속 2100",
               "횡가속 2835", "횡가속 3500", "횡가속 --", "토크 --"):
    assert kr.getlength(text) <= inner_w, (text, kr.getlength(text), inner_w)
  widest = "토크 409/409 · 100%"
  shrunk = round(cr.K9_CAM_TORQUE_TEXT_SIZE * inner_w / kr.getlength(widest) * cr.K9L_KR_INK)
  assert ImageFont.truetype(str(cr.K9L_KR_FONT_PATH), shrunk).getlength(widest) <= inner_w + 2.0   # 1 px font rounding
  # text and bars stack without touching: row 1 bar ends above row 2 ink top
  cap = 0.71 * cr.K9_CAM_TORQUE_TEXT_SIZE * cr.K9L_KR_INK
  bar1_bottom = cr.K9_CAM_TORQUE_ROW_BASE0 + cr.K9_CAM_TORQUE_BAR_DY + cr.K9_CAM_TORQUE_BAR_H
  row2_ink_top = cr.K9_CAM_TORQUE_ROW_BASE0 + cr.K9_CAM_TORQUE_ROW_STEP - cap
  assert bar1_bottom < row2_ink_top
  assert cr.K9_CAM_TORQUE_ROW_BASE0 - cap > y0 + 2.0
  assert cr.K9_CAM_TORQUE_ROW_BASE0 + cr.K9_CAM_TORQUE_ROW_STEP + cr.K9_CAM_TORQUE_BAR_DY + cr.K9_CAM_TORQUE_BAR_H < y1


# ---- speed limit circle on the left only in K9 camera UI ------------------------------------------------------

def test_k9_camera_speed_limit_circle_only_for_k9_camera_ui(monkeypatch):
  circles, texts = [], []
  rl_stub = NS(Vector2=lambda x, y: (x, y),
               draw_circle_v=lambda center, radius, color: circles.append((center, radius, color)),
               Color=lambda *a: a)
  monkeypatch.setattr(cr, "rl", rl_stub)
  monkeypatch.setattr(cr, "rl_color", lambda color, alpha=None: tuple(color))
  r = _renderer()
  r.is_metric = True
  r._draw_text = lambda text, x, y, size, color, anchor="left": texts.append((text, x, y, size, color, anchor)) or 0.0
  r._draw_k9_camera_speed_limit(_state(camera_view_mode=2, speed_limit_kph=30))
  assert len(circles) == 2
  (cx, cy), radius, color = circles[0]
  assert (cx, cy) == (float(cr.SPEED_LIMIT_SIGN_CENTER_X), float(cr.SPEED_LIMIT_SIGN_CENTER_Y))
  assert radius == cr.SPEED_LIMIT_SIGN_RADIUS and color == cr.RED
  assert circles[1][1] == cr.SPEED_LIMIT_SIGN_RADIUS - cr.SPEED_LIMIT_SIGN_RING_WIDTH and circles[1][2] == cr.WHITE
  assert texts == [("30", cr.SPEED_LIMIT_SIGN_CENTER_X, cr.SPEED_LIMIT_SIGN_CENTER_Y, 42, cr.TEXT, "center")]
  # three-digit limit shrinks the font
  circles.clear()
  texts.clear()
  r._draw_k9_camera_speed_limit(_state(camera_view_mode=3, speed_limit_kph=100))
  assert texts[0][0] == "100" and texts[0][3] == 36
  # 3D modes 0 / 1, other cars and no limit: nothing
  for st in (_state(camera_view_mode=0, speed_limit_kph=30), _state(camera_view_mode=1, speed_limit_kph=30),
             _state(car_fingerprint="HYUNDAI_IONIQ_5", speed_limit_kph=30), _state(camera_view_mode=2, speed_limit_kph=None)):
    circles.clear()
    texts.clear()
    r._draw_k9_camera_speed_limit(st)
    assert circles == [] and texts == [], st


def test_upstream_camera_hud_wiring_in_source():
  src = Path(cr.__file__).read_text(encoding="utf-8")
  body = src[src.index("    def _draw_driving_hud_content("):src.index("    def _effective_screen_mode(")]
  assert "self._k9l_draw_torque_bars(state, camera=True)" in body
  assert "self._draw_accel_block(state)" in body and "self._draw_steering_output_block(state)" in body
  # accel / steer blocks only in the else branch (not for K9 camera UI)
  assert body.index("if k9_camera:") < body.index("self._draw_accel_block(state)")
  active = src[src.index("    def _k9_turzx_active("):src.index("    @staticmethod\n    def k9_turzx_range_km")]
  assert "cluster_camera_view_is_road_camera" in active and "return False" in active
  # the shared 3D-mode vehicle drawing is untouched (no K9 branch added there)
  for name in ("def _draw_vehicle(self", "def _draw_vehicle_model(self", "def _draw_vehicle_box(self"):
    seg = src[src.index(name):]
    seg = seg[:seg.index("\n    def ", 10)]
    assert "k9_camera" not in seg and "_k9_cam_proj" not in seg and "K9_CAM_TORQUE" not in seg, name
