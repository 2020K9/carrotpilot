"""K9 3-panel external HUD: steering torque bar + real-time lateral acceleration bar, 2 rows (준이님 2026-12-26).

Pure unit checks (no GL): the row colours / numbers / independent blink timers of cluster_lat_values.TorqueBarWatch,
the live value selection (lateral_accel_value: actualLateralAccel while torque control is active, else the
curvature * vEgo^2 fallback), the panel box against the K9 scene layout (left list, ego lane line, my K9 sprite,
right block), the renderer wiring (_k9l_draw_hud -> _k9l_draw_torque_bars) and the one snapshot Param the Jetson HUD
needs for row 1 (CustomSteerMax).

Spec:
  row 1 steering torque 0..409 (Params CustomSteerMax when set, 0 = 409): 0..74 % green, 75..97 % orange,
        98..100 % fixed red (no blink); a release from >= 75 % to < 5 % (even 1-2 frames, even when it re-engages at
        once) blinks THIS row red for 2.5..3 s (2.8 s) - the lateral acceleration row keeps its colour.
        carState.steerFaultTemporary / steerFaultPermanent (EPS fault) also blinks THIS row red for 2.8 s, even when
        the torque value itself stays normal or is invalid (route 00000331 seg 21: 415 -> 0 -> 40 -> 415 in ~0.05 s).
  row 2 real-time lateral acceleration shown as a rounded integer x1000 (0 .. 3000, e.g. "횡가속 1420"):
        0..1999 green, 2000..2799 orange, >= 2800 fixed red (bar 0 .. 3.00 m/s², 0 % .. 100 %);
        missing / invalid data blinks THIS row only.
The number colour is always the bar colour of that row.
"""
import math
import sys
from pathlib import Path
from types import SimpleNamespace as NS

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
JETLINK = Path(__file__).resolve().parents[4] / "tools" / "jetlink"
sys.path.insert(0, str(CLUSTER))
sys.path.insert(0, str(JETLINK))

import cluster_lat_values as lv  # noqa: E402
from cluster_lat_values import K9BarRow, TorqueBarWatch, k9_torque_limit, lateral_accel_value  # noqa: E402


def _rows(t, torque=0.0, kind="torque", limit=None, lat=1.20, watch=None, steer_fault=False):
  w = watch or TorqueBarWatch()
  return w.update(t, torque, kind, limit, lat, steer_fault)


def _torque(torque, kind="torque", limit=None, t=0.0):
  return _rows(t, torque=torque, kind=kind, limit=limit)[0]


def _lat(lat, t=0.0):
  return _rows(t, torque=0.0, kind="torque", lat=lat)[1]


# ---- row 1: steering torque -------------------------------------------------------------------------------------

@pytest.mark.parametrize("value, pct_int, level, text", (
    (0.0, 0, "green", "토크 0/409 · 0%"),
    (303.0, 74, "green", "토크 303/409 · 74%"),     # 74.08 %
    (306.0, 75, "orange", "토크 306/409 · 75%"),    # 74.82 % -> shown 75 % -> orange
    (312.0, 76, "orange", "토크 312/409 · 76%"),    # 76.28 %
    (397.0, 97, "orange", "토크 397/409 · 97%"),    # 97.07 %
    (400.0, 98, "red", "토크 400/409 · 98%"),       # 97.8 % -> 98 % -> red
    (409.0, 100, "red", "토크 409/409 · 100%"),
    (500.0, 100, "red", "토크 500/409 · 100%"),     # clamped 100 %
    (-312.0, 76, "orange", "토크 312/409 · 76%"),   # direction sign dropped: magnitude
))
def test_torque_thresholds_text_and_bar(value, pct_int, level, text):
  row = _torque(value)
  assert row.valid and row.level == level and row.text == text
  assert row.blink is False and row.blink_on is False
  assert row.fraction == pytest.approx(min(1.0, pct_int / 100.0), abs=0.01)
  if level == "red":
    assert row.blink is False                     # 98..100 % is fixed red, never blinks on its own


def test_torque_limit_uses_custom_steer_max_when_set():
  assert k9_torque_limit(None) == 409.0 and k9_torque_limit(0) == 409.0 and k9_torque_limit(0.0) == 409.0
  assert k9_torque_limit(350) == 350.0
  assert k9_torque_limit(float("nan")) == 409.0 and k9_torque_limit(-5) == 409.0 and k9_torque_limit("x") == 409.0
  row = _torque(312.0, limit=300.0)
  assert row.text == "토크 312/300 · 100%" and row.level == "red" and row.fraction == 1.0
  row = _torque(150.0, limit=300.0)
  assert row.text == "토크 150/300 · 50%" and row.level == "green" and row.fraction == pytest.approx(0.5)


@pytest.mark.parametrize("torque, kind", (
    (None, "torque"), (312.0, None), (312.0, "angle"), (float("nan"), "torque"), (float("inf"), "torque"),
    (1000.0, "torque"), (-1000.0, "torque"),
))
def test_torque_missing_or_not_torque_control_shows_dashes_without_blink(torque, kind):
  row = _torque(torque, kind=kind)
  assert (row.valid, row.text, row.fraction, row.level, row.blink, row.blink_on) == \
         (False, "토크 --", 0.0, "dim", False, False)


# ---- row 2: real-time lateral acceleration [m/s²] --------------------------------------------------------------

@pytest.mark.parametrize("accel, level, text, fraction", (
    (0.00, "green", "횡가속 0", 0.0),                          # standstill -> 0
    (0.42, "green", "횡가속 420", 0.42 / 3.0),
    (1.42, "green", "횡가속 1420", 1.42 / 3.0),              # 준이님 example '횡가속 1420'
    (1.999, "green", "횡가속 1999", 1.999 / 3.0),            # 1999 -> green
    (1.9994, "green", "횡가속 1999", 1.9994 / 3.0),          # rounds to 1999 -> green
    (1.9995, "orange", "횡가속 2000", 1.9995 / 3.0),         # rounds to 2000 -> orange
    (2.00, "orange", "횡가속 2000", 2.00 / 3.0),
    (2.35, "orange", "횡가속 2350", 2.35 / 3.0),
    (2.50, "orange", "횡가속 2500", 2.50 / 3.0),             # 준이님 example '2500'
    (2.799, "orange", "횡가속 2799", 2.799 / 3.0),           # 2799 -> orange
    (2.7995, "red", "횡가속 2800", 2.7995 / 3.0),            # rounds to 2800 -> red
    (2.80, "red", "횡가속 2800", 2.80 / 3.0),
    (3.00, "red", "횡가속 3000", 1.0),
    (4.20, "red", "횡가속 4200", 1.0),                       # above 3.00: full bar, red
    (-1.42, "green", "횡가속 1420", 1.42 / 3.0),             # direction sign dropped: magnitude
))
def test_lat_accel_thresholds_text_and_bar(accel, level, text, fraction):
  row = _lat(accel)
  assert row.valid and row.level == level and row.text == text
  assert row.fraction == pytest.approx(fraction, abs=1e-3)
  assert row.blink is False and row.blink_on is False
  assert (lv.K9_LATACCEL_BAR_MIN, lv.K9_LATACCEL_BAR_MAX) == (0.0, 3.0)
  assert (lv.K9_LATACCEL_SCALE, lv.K9_LATACCEL_ORANGE_INT, lv.K9_LATACCEL_RED_INT) == (1000.0, 2000, 2800)
  # no decimal point / unit any more: the x1000 integer is the whole text
  assert row.text.split()[-1].isdigit()


@pytest.mark.parametrize("accel", (None, float("nan"), float("inf"), -float("inf")))
def test_lat_accel_invalid_data_blinks_the_lat_row_only(accel):
  watch = TorqueBarWatch()
  torque_row, lat_row = watch.update(100.0, torque=100.0, torque_kind="torque", lat_accel=accel)   # torque 24 % green
  assert lat_row.valid is False and lat_row.text == "횡가속 --" and lat_row.fraction == 0.0 and lat_row.level == "dim"
  assert lat_row.blink is True and lat_row.blink_on is True
  assert torque_row.valid and torque_row.level == "green" and torque_row.blink is False   # independent


# ---- live value: actualLateralAccel primary, curvature * vEgo^2 fallback ----------------------------------------

def test_live_value_uses_actual_lateral_accel_while_torque_control_is_active():
  # active torqueState: primary wins, curvature / vEgo are ignored (even at standstill steering angle gives accel)
  assert lateral_accel_value(1.42, True, 0.003, 0.0) == pytest.approx(1.42)
  assert lateral_accel_value(-1.42, True, 0.0, 0.0) == pytest.approx(1.42)        # magnitude
  assert lateral_accel_value(0.0, True, 0.003, 20.0) == pytest.approx(0.0)
  # active torqueState without a usable actualLateralAccel is abnormal -> None (blinks), no silent fallback
  assert lateral_accel_value(None, True, 0.003, 20.0) is None
  assert lateral_accel_value(float("nan"), True, 0.003, 20.0) is None


def test_live_value_falls_back_to_curvature_times_v_ego_squared_when_torque_state_absent_or_inactive():
  # curvature [1/m] * vEgo^2 [m²/s²] = m/s²; 0.002 * 20^2 = 0.8
  assert lateral_accel_value(0.0, False, 0.002, 20.0) == pytest.approx(0.8)
  assert lateral_accel_value(None, False, -0.002, 40.0) == pytest.approx(3.2)     # magnitude
  assert lateral_accel_value(None, None, 0.002, 20.0) == pytest.approx(0.8)       # torque_active unknown
  # standstill: 0.00
  assert lateral_accel_value(None, False, 0.005, 0.0) == pytest.approx(0.0)
  assert lateral_accel_value(None, False, 0.005, -1.0) == pytest.approx(0.0)
  # no finite source data -> None (blinks)
  assert lateral_accel_value(None, False, None, 20.0) is None
  assert lateral_accel_value(None, False, 0.002, None) is None
  assert lateral_accel_value(None, False, float("nan"), 20.0) is None
  assert lateral_accel_value(None, False, 0.002, float("inf")) is None


class _FakeLateralState:
  def __init__(self, kind, torque_state=None):
    self._kind = kind
    self.torqueState = torque_state

  def which(self):
    return self._kind


class _FakeSM:
  def __init__(self, data, alive=None):
    self.data = data
    self.alive = dict(alive or {})

  def __getitem__(self, key):
    return self.data[key]


def _live_source(controls_state, car_state, alive=None):
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  src.sm = _FakeSM({"controlsState": controls_state, "carState": car_state}, alive)
  return src


def test_live_source_reads_actual_lateral_accel_then_curvature_fallback():
  cs_active = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=True, actualLateralAccel=-1.84)),
                 curvature=0.003)
  src = _live_source(cs_active, NS(vEgo=0.0), {"controlsState": True, "carState": True})
  assert src._live_lateral_accel() == pytest.approx(1.84)           # actualLateralAccel while active

  cs_inactive = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=False, actualLateralAccel=0.5)),
                   curvature=0.002)
  src = _live_source(cs_inactive, NS(vEgo=20.0), {"controlsState": True, "carState": True})
  assert src._live_lateral_accel() == pytest.approx(0.8)            # inactive -> fallback

  cs_pid = NS(lateralControlState=_FakeLateralState("pidState"), curvature=-0.002)
  src = _live_source(cs_pid, NS(vEgo=30.0), {"controlsState": True, "carState": True})
  assert src._live_lateral_accel() == pytest.approx(1.8)            # no torqueState -> fallback

  cs_stop = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=False, actualLateralAccel=0.0)),
               curvature=0.01)
  src = _live_source(cs_stop, NS(vEgo=0.0), {"controlsState": True, "carState": True})
  assert src._live_lateral_accel() == pytest.approx(0.0)            # standstill -> 0.00

  src = _live_source(cs_pid, NS(vEgo=30.0), {"controlsState": False, "carState": True})
  assert src._live_lateral_accel() is None                          # controlsState not alive -> blink
  src = _live_source(cs_pid, NS(vEgo=30.0), {"controlsState": True, "carState": False})
  assert src._live_lateral_accel() is None                          # carState (vEgo) not alive -> no fallback


# ---- blink timing ----------------------------------------------------------------------------------------------

def test_torque_release_blinks_2_8s_and_reengage_keeps_it():
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel=1.20)     # 76 % orange
  assert r[0].level == "orange" and r[0].blink is False
  r = watch.update(0.1, torque=0.0, torque_kind="torque", lat_accel=1.20)       # released -> trigger
  assert r[0].blink is True and r[0].blink_on is True                     # red on the trigger frame
  assert r[1].level == "green" and r[1].blink is False                    # lat accel row keeps its colour
  # 0.4 s period, 0.2 s on: on 0.1..0.3, off 0.3..0.5, on 0.5..0.7
  assert watch.update(0.25, torque=0.0, torque_kind="torque", lat_accel=1.20)[0].blink_on is True
  assert watch.update(0.35, torque=0.0, torque_kind="torque", lat_accel=1.20)[0].blink_on is False
  assert watch.update(0.51, torque=0.0, torque_kind="torque", lat_accel=1.20)[0].blink_on is True
  assert watch.update(0.71, torque=0.0, torque_kind="torque", lat_accel=1.20)[0].blink_on is False
  # 2.5 .. 3 s: still blinking at 2.89 s (0.1 + 2.79), over at 2.91 s (0.1 + 2.81)
  assert watch.update(2.89, torque=0.0, torque_kind="torque", lat_accel=1.20)[0].blink is True
  assert watch.update(2.91, torque=0.0, torque_kind="torque", lat_accel=1.20)[0].blink is False
  assert 2.5 <= lv.K9_TORQUE_ERROR_HOLD_S <= 3.0


def test_one_or_two_frame_drop_then_immediate_reengage_still_blinks_the_full_hold():
  watch = TorqueBarWatch()
  watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel=1.20)         # 76 %
  r = watch.update(0.1, torque=10.0, torque_kind="torque", lat_accel=1.20)      # 2.4 % for one frame
  assert r[0].blink is True and r[0].blink_on is True
  r = watch.update(0.2, torque=312.0, torque_kind="torque", lat_accel=1.20)     # back to 76 % at once
  assert r[0].blink is True and r[0].blink_on is True                     # red, not orange, on the on-phase
  assert r[0].level == "orange"
  r = watch.update(1.0, torque=312.0, torque_kind="torque", lat_accel=1.20)
  assert r[0].blink is True
  r = watch.update(2.95, torque=312.0, torque_kind="torque", lat_accel=1.20)    # 2.85 s after the drop
  assert r[0].blink is False


def test_release_needs_high_torque_before_and_a_real_drop():
  # 74 % -> 0 : not high torque before
  w = TorqueBarWatch()
  w.update(0.0, torque=303.0, torque_kind="torque", lat_accel=1.2)
  assert w.update(0.1, torque=0.0, torque_kind="torque", lat_accel=1.2)[0].blink is False
  # 80 % -> 6 % : a drop, but not released (< 5 %)
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel=1.2)
  assert w.update(0.1, torque=25.0, torque_kind="torque", lat_accel=1.2)[0].blink is False
  # 80 % -> 4.9 % : released
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel=1.2)
  assert w.update(0.1, torque=20.0, torque_kind="torque", lat_accel=1.2)[0].blink is True
  # 99 % -> 0 : released too
  w = TorqueBarWatch()
  w.update(0.0, torque=405.0, torque_kind="torque", lat_accel=1.2)
  assert w.update(0.1, torque=0.0, torque_kind="torque", lat_accel=1.2)[0].blink is True
  # a frame gap (> 1 s: HUD not drawn meanwhile) is not a release edge
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel=1.2)
  assert w.update(2.0, torque=0.0, torque_kind="torque", lat_accel=1.2)[0].blink is False
  # invalid torque in between forgets the previous value too
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel=1.2)
  w.update(0.1, torque=None, torque_kind="torque", lat_accel=1.2)
  assert w.update(0.2, torque=0.0, torque_kind="torque", lat_accel=1.2)[0].blink is False


def test_lat_accel_invalid_blink_holds_then_stops_and_is_independent_of_torque_blink():
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel=None)     # lat invalid, torque 76 % orange
  assert r[1].blink is True and r[1].blink_on is True
  assert r[0].blink is False and r[0].level == "orange"                   # torque row untouched
  # kept while invalid: phase toggles, timer moves on
  r = watch.update(0.25, torque=312.0, torque_kind="torque", lat_accel=None)
  assert r[1].blink is True and r[1].blink_on is False
  r = watch.update(0.45, torque=312.0, torque_kind="torque", lat_accel=None)
  assert r[1].blink is True and r[1].blink_on is True
  # data back at 1.2 s: holds 2.8 s from the last invalid sample (0.45 + 2.8 = 3.25 s), then normal again
  r = watch.update(1.2, torque=312.0, torque_kind="torque", lat_accel=1.20)
  assert r[1].valid and r[1].level == "green" and r[1].blink is True
  r = watch.update(3.24, torque=312.0, torque_kind="torque", lat_accel=1.20)
  assert r[1].blink is True
  r = watch.update(3.26, torque=312.0, torque_kind="torque", lat_accel=2.80)     # red while the blink is over
  assert r[1].blink is False and r[1].level == "red" and r[1].text == "횡가속 2800"
  # lat invalid does not touch a torque blink running at the same time, and the phase anchors stay separate
  watch = TorqueBarWatch()
  watch.update(0.0, torque=327.0, torque_kind="torque", lat_accel=1.20)         # 80 %
  watch.update(0.1, torque=0.0, torque_kind="torque", lat_accel=None)           # torque release + lat invalid
  r = watch.update(0.41, torque=0.0, torque_kind="torque", lat_accel=1.20)      # torque 0.31 s (off), lat 0.31 s (off), valid now
  assert r[0].blink is True and r[0].blink_on is False
  assert r[1].blink is True and r[1].blink_on is False


# ---- renderer placement / wiring -------------------------------------------------------------------------------

def _renderer():
  import cluster_renderer as cr
  return cr, cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)


def test_panel_box_is_middle_bottom_left_free_of_panels_ego_and_ego_lane():
  cr, r = _renderer()
  x0, y0, x1, y1 = r._k9l_torque_panel_rect()
  assert (x0, y0, x1, y1) == (cr.K9_TORQUE_PANEL_X0, cr.K9_TORQUE_PANEL_Y0, cr.K9_TORQUE_PANEL_X1, cr.K9_TORQUE_PANEL_Y1)
  # middle scene: starts at its left edge (392), inside the scene and the screen bottom
  assert x0 == cr.K9L_SCENE_X0 and x1 <= cr.K9L_SCENE_X1 and y0 < y1 <= cr.DESIGN_HEIGHT - 8.0
  # left list 32 .. 376 (and NOO / ATC badges) and right diagnostics 1408 .. 1888: air gaps
  left_end = cr.K9L_EDGE + cr.K9L_LIST_W
  assert x0 - left_end >= 8.0 and cr.K9R_X0 - x1 >= 8.0
  import k9_drive_badges as badges
  for bx, by in badges.BADGE_SPOTS:
    assert x1 < bx or x0 > bx + badges.BADGE_W or y1 < by or y0 > by + badges.BADGE_H
  # my K9 sprite (scene box cx +- w/2, rear bumper at K9_TURZX_ROAD_EGO_Y) through the res scene transform
  k, dy = cr.K9R_SCENE_S, cr.K9R_SCENE_DY
  s2x = lambda x: cr.K9L_SCENE_X0 + k * (x - cr.K9L_SCENE_X0)
  s2y = lambda y: dy + k * y
  ego_w = min(cr.K9L_EGO_MAX_W, cr.K9_TURZX_EGO_W * cr.K9L_ROAD_K)
  ego_x0, ego_x1 = s2x(cr.K9L_CX - ego_w * 0.5), s2x(cr.K9L_CX + ego_w * 0.5)
  ego_y1 = s2y(cr.K9_TURZX_ROAD_EGO_Y)
  assert x1 + 8.0 <= ego_x0 and x1 < ego_x1                              # left of my car, 8 px air
  assert 790.0 <= ego_x0 <= 840.0 and 940.0 <= ego_x1 <= 980.0                 # sanity: the sprite is beside the box
  # the ego lane's left line (debug 1 camera, res scene): its left edge stays right of the panel at every row
  cam = cr.k9_exp1_camera(False)
  room = max(1.0, cr.DESIGN_HEIGHT * 0.5 - cr.k9_exp1_horizon_y(cam))
  kz = max(1.0, (cr.DESIGN_HEIGHT * 0.5 + 1.0) / room)
  cam = (*cam[:4], cam[4] * kz / k)
  lane_left = 1e9
  f = -cr.K9_EXP1_BACK_M
  while f <= 20.0:
    px, py, px_per_m, _depth = cr.k9_exp1_project(cam, f, -1.8, cr.K9L_CX)
    sx, sy = s2x(px), s2y(py)
    if y0 - 4.0 <= sy <= y1 + 4.0:
      lane_left = min(lane_left, sx - max(1.4, 0.10 * px_per_m * k) * 0.5)
    f += 0.1
  assert lane_left < 1e8
  assert x1 + 4.0 <= lane_left, (x1, lane_left)                                # >= 4 px clear of the lane line
  # speed / km/h (top left of the scene) sits above the panel
  assert y0 > cr.K9L_KMH_BASE + 6.0


def test_row_texts_fit_the_panel_and_bars_run_inside_it():
  cr, r = _renderer()
  from PIL import ImageFont
  x0, y0, x1, y1 = r._k9l_torque_panel_rect()
  inner_w = (x1 - x0) - 2.0 * cr.K9_TORQUE_PANEL_PAD
  kr = ImageFont.truetype(str(cr.K9L_KR_FONT_PATH), round(cr.K9_TORQUE_TEXT_SIZE * cr.K9L_KR_INK))
  for text in ("토크 409/409 · 100%", "토크 312/409 · 76%", "토크 0/409 · 0%",
               "횡가속 0", "횡가속 420", "횡가속 1420", "횡가속 2500", "횡가속 2800", "횡가속 3000", "횡가속 4200",
               "횡가속 --", "토크 --"):
    assert kr.getlength(text) <= inner_w, (text, kr.getlength(text), inner_w)
  # text rows and bars stay inside the box (cap height ~ 0.71 x size x ink)
  cap = 0.71 * cr.K9_TORQUE_TEXT_SIZE * cr.K9L_KR_INK
  for i in range(2):
    base = cr.K9_TORQUE_ROW_BASE0 + i * cr.K9_TORQUE_ROW_STEP
    assert y0 < base - cap and base + cr.K9_TORQUE_BAR_DY + cr.K9_TORQUE_BAR_H < y1
  assert cr.K9_TORQUE_ROW_BASE0 - cap > y0 + 2.0
  # row 1 bar ends above row 2 text ink
  bar1_bottom = cr.K9_TORQUE_ROW_BASE0 + cr.K9_TORQUE_BAR_DY + cr.K9_TORQUE_BAR_H
  assert bar1_bottom < cr.K9_TORQUE_ROW_BASE0 + cr.K9_TORQUE_ROW_STEP - cap


def test_steer_fault_flag_blinks_torque_row_2_8s_without_a_torque_drop():
  # carState.steerFaultTemporary (EPS fault; seg 21 415 -> 0 -> 40 -> 415 in 0.05 s) seen by the 10 Hz HUD
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=20.0, torque_kind="torque", lat_accel=1.20, steer_fault=True)   # torque 5 %, no release
  assert r[0].valid and r[0].level == "green" and r[0].blink is True and r[0].blink_on is True
  assert r[1].blink is False and r[1].level == "green"                    # lat accel row keeps its colour
  # flag off next frame: the red blink still runs the full 2.8 s with the 0.4 s / 0.2 s phase
  assert watch.update(0.25, torque=20.0, torque_kind="torque", lat_accel=1.20, steer_fault=False)[0].blink_on is False   # 0.4 s period, 0.2 s on
  assert watch.update(0.45, torque=20.0, torque_kind="torque", lat_accel=1.20, steer_fault=False)[0].blink_on is True
  assert watch.update(2.79, torque=20.0, torque_kind="torque", lat_accel=1.20, steer_fault=False)[0].blink is True      # still running at 2.79 s
  assert watch.update(2.81, torque=20.0, torque_kind="torque", lat_accel=1.20, steer_fault=False)[0].blink is False     # over at 2.81 s
  # steerFaultPermanent alone does the same; a held flag keeps the blink going past 2.8 s
  watch = TorqueBarWatch()
  assert watch.update(0.0, torque=309.0, torque_kind="torque", lat_accel=1.20, steer_fault=True)[0].blink is True
  assert watch.update(2.75, torque=309.0, torque_kind="torque", lat_accel=1.20, steer_fault=True)[0].blink is True
  assert watch.update(3.00, torque=309.0, torque_kind="torque", lat_accel=1.20, steer_fault=True)[0].blink is True   # re-anchored
  assert watch.update(3.05, torque=309.0, torque_kind="torque", lat_accel=1.20, steer_fault=False)[0].blink is True
  assert watch.update(5.86, torque=309.0, torque_kind="torque", lat_accel=1.20, steer_fault=False)[0].blink is False
  # a fault while the torque row is invalid ("토크 --") still blinks red on the on-phase
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=None, torque_kind="torque", lat_accel=1.20, steer_fault=True)
  assert r[0].valid is False and r[0].text == "토크 --" and r[0].blink is True and r[0].blink_on is True
  # default (no flag) never blinks on its own
  assert _rows(0.0, torque=20.0, kind="torque")[0].blink is False


def test_live_source_reads_steer_fault_flags_from_car_state():
  src = _live_source(NS(lateralControlState=_FakeLateralState("pidState"), curvature=0.0),
                     NS(vEgo=0.0, steerFaultTemporary=True, steerFaultPermanent=False),
                     {"controlsState": True, "carState": True})
  assert src._live_steer_faults() == (True, False)
  src = _live_source(None, NS(vEgo=0.0, steerFaultTemporary=False, steerFaultPermanent=True),
                     {"controlsState": True, "carState": True})
  assert src._live_steer_faults() == (False, True)
  src = _live_source(None, NS(vEgo=0.0), {"controlsState": True, "carState": True})
  assert src._live_steer_faults() == (False, False)                      # fields absent -> no blink
  src = _live_source(None, NS(vEgo=0.0, steerFaultTemporary=True), {"controlsState": True, "carState": False})
  assert src._live_steer_faults() == (False, False)                      # carState not alive -> no blink


def test_renderer_draws_two_rows_with_bar_coloured_numbers(monkeypatch):
  from types import SimpleNamespace
  import time as real_time
  cr, r = _renderer()
  clock = {"t": 500.0}
  monkeypatch.setattr(cr, "time", SimpleNamespace(monotonic=lambda: clock["t"], perf_counter=real_time.perf_counter,
                                                  localtime=real_time.localtime, strftime=real_time.strftime,
                                                  time=real_time.time, sleep=real_time.sleep,
                                                  thread_time=real_time.thread_time))
  rects, texts, bars = [], [], []
  r._rounded_rect = lambda *a, **k: rects.append(a)
  r._k9l_width = lambda text, size, **k: 0.0
  r._k9l_text = lambda text, x, y, size, color, **k: texts.append((text, x, k.get("base"), size, color))
  r._k9l_torque_bar = lambda *a: bars.append(a)

  state = lambda torque, lat, fault_t=False, fault_p=False: SimpleNamespace(
      steering_output=torque, steering_output_kind="torque", steer_torque_max=None, lateral_accel_mps2=lat,
      steer_fault_temporary=fault_t, steer_fault_permanent=fault_p)
  r._k9l_draw_torque_bars(state(-312.0, 1.17))                    # 76 % orange, 횡가속 1.17 green
  x0, y0, x1, y1 = r._k9l_torque_panel_rect()
  assert rects[0][:4] == (x0, y0, x1 - x0, y1 - y0)              # the panel box first
  assert texts == [("토크 312/409 · 76%", x0 + cr.K9_TORQUE_PANEL_PAD, cr.K9_TORQUE_ROW_BASE0,
                    cr.K9_TORQUE_TEXT_SIZE, cr.K9_TORQUE_COLOR_ORANGE),
                   ("횡가속 1170", x0 + cr.K9_TORQUE_PANEL_PAD, cr.K9_TORQUE_ROW_BASE0 + cr.K9_TORQUE_ROW_STEP,
                    cr.K9_TORQUE_TEXT_SIZE, cr.K9_TORQUE_COLOR_GREEN)]
  assert len(bars) == 2
  for i, (bar_x, bar_y, bar_w, bar_h, fraction, color) in enumerate(bars):
    assert bar_x == x0 + cr.K9_TORQUE_PANEL_PAD and bar_w == (x1 - x0) - 2.0 * cr.K9_TORQUE_PANEL_PAD
    assert bar_y == cr.K9_TORQUE_ROW_BASE0 + i * cr.K9_TORQUE_ROW_STEP + cr.K9_TORQUE_BAR_DY
    assert bar_h == cr.K9_TORQUE_BAR_H and 0.0 <= fraction <= 1.0
  assert bars[0][4] == pytest.approx(312.0 / 409.0) and bars[0][5] == cr.K9_TORQUE_COLOR_ORANGE
  assert bars[1][4] == pytest.approx(1.17 / 3.0) and bars[1][5] == cr.K9_TORQUE_COLOR_GREEN

  # release from 76 % to 0 %: on-phase red (number and bar), lat accel row stays green
  clock["t"] = 500.1
  r._k9l_draw_torque_bars(state(0.0, 1.17))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN and bars[-1][5] == cr.K9_TORQUE_COLOR_GREEN
  # off-phase: back to the row's normal colour
  clock["t"] = 500.35
  r._k9l_draw_torque_bars(state(0.0, 1.17))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  # 98 % + torque and >= 2.70 m/s² lat accel: fixed red, no blink after the timer
  clock["t"] = 504.0
  r._k9l_draw_torque_bars(state(409.0, 2.80))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-1][0] == "횡가속 2800" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED and bars[-1][5] == cr.K9_TORQUE_COLOR_RED
  # orange band 2.00 .. 2.69
  clock["t"] = 504.05
  r._k9l_draw_torque_bars(state(100.0, 2.35))
  assert texts[-1][4] == cr.K9_TORQUE_COLOR_ORANGE and bars[-1][5] == cr.K9_TORQUE_COLOR_ORANGE
  # invalid lat accel only: lat row red on the on-phase, torque row keeps its colour
  clock["t"] = 504.1
  r._k9l_draw_torque_bars(state(100.0, None))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  assert texts[-1][0] == "횡가속 --" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  # steerFaultTemporary streamed in the snapshot: row 1 blinks red for 2.8 s although torque stays 100 (24 %)
  clock["t"] = 510.0
  r._k9l_draw_torque_bars(state(100.0, 1.17, fault_t=True))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-1][0] == "횡가속 1170" and texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN
  clock["t"] = 511.0
  r._k9l_draw_torque_bars(state(100.0, 1.17))                                # flag off: still blinking (on-phase)
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED
  clock["t"] = 511.1
  r._k9l_draw_torque_bars(state(100.0, 1.17))                                # off-phase -> normal green
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  clock["t"] = 512.85
  r._k9l_draw_torque_bars(state(100.0, 1.17))                                # 2.85 s after: blink over
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  clock["t"] = 520.0
  r._k9l_draw_torque_bars(state(100.0, 1.17, fault_p=True))                 # steerFaultPermanent alone
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED


def test_renderer_hud_wiring_state_field_and_snapshot_param():
  import cluster_renderer as cr
  import cluster_live
  import hud_protocol as P
  src = Path(cr.__file__).read_text(encoding="utf-8")
  body = src[src.index("    def _k9l_draw_hud("):src.index("    def _k9l_draw_drive_badges(")]
  assert "self._k9l_draw_torque_bars(state)" in body
  assert body.index("self._k9l_draw_torque_bars(state)") > body.index("rl.end_scissor_mode()")
  assert body.index("self._k9l_draw_torque_bars(state)") > body.index("self._k9l_draw_right(state)")
  # renderer reads the state fields and keeps one watch per renderer
  draw = src[src.index("    def _k9l_draw_torque_bars("):src.index("    def _k9l_draw_hud(")]
  for word in ("TorqueBarWatch", "steering_output", "steering_output_kind", "steer_torque_max",
               "lateral_accel_mps2", "steer_fault_temporary", "steer_fault_permanent"):
    assert word in draw, word
  from cluster_models import ClusterUiState
  assert ClusterUiState.__dataclass_fields__["steer_torque_max"].default is None
  assert ClusterUiState.__dataclass_fields__["lateral_accel_mps2"].default is None
  assert ClusterUiState.__dataclass_fields__["steer_fault_temporary"].default is False
  assert ClusterUiState.__dataclass_fields__["steer_fault_permanent"].default is False
  # the live source computes the real-time lateral acceleration (primary actualLateralAccel, curvature*vEgo^2 fallback)
  live_src = Path(cluster_live.__file__).read_text(encoding="utf-8")
  assert "steer_torque_max=steer_torque_max" in live_src
  assert "lateral_accel_mps2=lateral_accel_mps2" in live_src
  assert "steer_fault_temporary=steer_fault_temporary" in live_src
  assert "steer_fault_permanent=steer_fault_permanent" in live_src
  assert "lateral_accel_value(actual, torque_active, curvature, v_ego)" in live_src
  assert callable(cluster_live.OpenpilotLiveSource._live_steer_torque_max)
  assert callable(cluster_live.OpenpilotLiveSource._live_lateral_accel)
  assert callable(cluster_live.OpenpilotLiveSource._live_steer_faults)
  # the snapshot carState carry the EPS fault flags the steerFault blink reads
  assert "steerFaultTemporary" in P.SERVICE_FIELDS["carState"]
  assert "steerFaultPermanent" in P.SERVICE_FIELDS["carState"]
  # the snapshot already carries controlsState.lateralControlState (torqueState.actualLateralAccel included),
  # controlsState.curvature and carState.vEgo (see tools/jetlink/test_hud_payload.py)
  assert "lateralControlState" in P.SERVICE_FIELDS["controlsState"]
  assert "curvature" in P.SERVICE_FIELDS["controlsState"]
  assert "vEgo" in P.SERVICE_FIELDS["carState"]
  # Jetson external HUD snapshot carries the CustomSteerMax Param (0 / unset = 409 default in the renderer)
  assert "CustomSteerMax" in P.PARAMS
  import base64
  assert base64.b64decode(P.display_param("CustomSteerMax", 350)) == b"350"


class _Params:
  def __init__(self, values):
    self.values = values
    self.reads = 0

  def get_float(self, key):
    self.reads += 1
    return float(self.values.get(key, 0.0))


def test_live_source_reads_custom_steer_max_once_per_second():
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  src.params = _Params({})
  assert src._live_steer_torque_max(10.0) is None            # unset / 0 -> K9 default 409 in the renderer
  reads = src.params.reads
  assert src._live_steer_torque_max(10.5) is None and src.params.reads == reads   # cached 1 s
  src.params.values["CustomSteerMax"] = 350
  assert src._live_steer_torque_max(11.1) == pytest.approx(350.0)
  src.params.values["CustomSteerMax"] = -10
  assert src._live_steer_torque_max(12.2) is None
  src.params.values["CustomSteerMax"] = float("nan")
  assert src._live_steer_torque_max(13.3) is None
  src.params = None
  assert src._live_steer_torque_max(20.0) is None
