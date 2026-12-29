"""K9 3-panel external HUD: steering torque bar + real-time torque-gain lateral acceleration (LAF) bar, 2 rows.

Pure unit checks (no GL): the row colours / numbers / independent blink timers of cluster_lat_values.TorqueBarWatch,
the live value selection (torque_gain_lat_accel_value: torqueState.effectiveLatAccelFactor after the
K9HighTorqueNonlinearLaf ramp, else the applied latAccelFactor from applied_torque), the panel box against the K9
scene layout (left list, ego lane line, my K9 sprite, right block), the renderer wiring
(_k9l_draw_hud -> _k9l_draw_torque_bars) and the one snapshot Param the Jetson HUD needs for row 1 (CustomSteerMax).

Spec (준이님 2026-12-26, row 2 changed 2026-12-29 "그래프가 반대잔아... 숫자가내려가야 토크가쌔지는건데" /
"실시간 토크게인 횡가속으로 바꿔라"):
  row 1 steering torque 0..409 (Params CustomSteerMax when set, 0 = 409): 0..74 % green, 75..97 % orange,
        98..100 % fixed red (no blink); a release from >= 75 % to < 5 % (even 1-2 frames, even when it re-engages at
        once) or carState.steerFaultTemporary / steerFaultPermanent (EPS fault) blinks BOTH rows red for 4.0 s and
        HOLDS each row's text/bar at the value just before / at the pull-out (never 0 or '--' meanwhile); a bigger
        release or a new fault inside the 4 s refreshes the held value and restarts the 4 s.
  row 2 real-time torque-gain lateral acceleration: the latAccelFactor the torque model divides by this frame,
        shown as a rounded integer x1000 (e.g. "횡가속 2100"): <= 1700 fixed red, 1701..1999 orange, >= 2000 green;
        LOWER factor = STRONGER torque, so the bar is INVERTED: 1500 -> 100 %, 2100 -> 70 %, 2500 -> 50 %,
        3500 -> 0 % (clamped); missing / invalid data blinks THIS row only (with '횡가속 --').
The number colour is always the bar colour of that row (red on the on-phase of its blink).
"""
import math
import sys
from pathlib import Path
from types import SimpleNamespace as NS

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
REPO = Path(__file__).resolve().parents[4]
JETLINK = REPO / "tools" / "jetlink"
sys.path.insert(0, str(CLUSTER))
sys.path.insert(0, str(JETLINK))

import cluster_lat_values as lv  # noqa: E402
from cluster_lat_values import K9BarRow, TorqueBarWatch, k9_torque_limit, torque_gain_lat_accel_value  # noqa: E402


def _rows(t, torque=0.0, kind="torque", limit=None, laf=2.10, watch=None, steer_fault=False):
  w = watch or TorqueBarWatch()
  return w.update(t, torque, kind, limit, laf, steer_fault)


def _torque(torque, kind="torque", limit=None, t=0.0):
  return _rows(t, torque=torque, kind=kind, limit=limit)[0]


def _laf(laf, t=0.0):
  return _rows(t, torque=0.0, kind="torque", laf=laf)[1]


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


# ---- row 2: real-time torque-gain lateral acceleration (latAccelFactor, x1000, bar inverted) --------------------

@pytest.mark.parametrize("laf, level, text, fraction", (
    (1.00, "red", "횡가속 1000", 1.0),                        # below the range: clamped 100 %, red
    (1.50, "red", "횡가속 1500", 1.0),                        # 1500 -> full bar 100 %
    (1.70, "red", "횡가속 1700", 0.9),                        # <= 1700 -> fixed red
    (1.7004, "red", "횡가속 1700", 0.9),                      # rounds to 1700 -> red
    (1.7006, "orange", "횡가속 1701", 0.8995),                # rounds to 1701 -> orange
    (1.71, "orange", "횡가속 1710", 0.895),
    (1.90, "orange", "횡가속 1900", 0.8),
    (1.9994, "orange", "횡가속 1999", 0.7505),                # 1999 -> still orange
    (1.9996, "green", "횡가속 2000", 0.75),                   # rounds to 2000 -> green
    (2.00, "green", "횡가속 2000", 0.75),
    (2.10, "green", "횡가속 2100", 0.7),                      # recommended 2100 -> 70 %
    (2.50, "green", "횡가속 2500", 0.5),                      # default 2500 -> 50 %
    (2.835, "green", "횡가속 2835", 0.3325),                  # 2100 x 1.35 high-torque ramp -> 33 %
    (3.00, "green", "횡가속 3000", 0.25),
    (3.50, "green", "횡가속 3500", 0.0),                      # 3500 -> empty bar
    (4.20, "green", "횡가속 4200", 0.0),                      # above the range: clamped 0 %
    (9.99, "green", "횡가속 9990", 0.0),
))
def test_laf_thresholds_text_and_inverted_bar(laf, level, text, fraction):
  row = _laf(laf)
  assert row.valid and row.level == level and row.text == text
  assert row.fraction == pytest.approx(fraction, abs=1e-4)
  assert row.blink is False and row.blink_on is False
  assert (lv.K9_LAF_BAR_MIN, lv.K9_LAF_BAR_MAX) == (1500, 3500)
  assert (lv.K9_LAF_SCALE, lv.K9_LAF_ORANGE_INT, lv.K9_LAF_RED_INT) == (1000.0, 2000, 1700)
  assert row.text.split()[-1].isdigit()


def test_laf_bar_is_inverted_lower_number_bigger_bar():
  # 준이님 12-29: lower number = stronger torque -> the bar must grow as the number falls
  fractions = [_laf(v).fraction for v in (1.60, 1.80, 2.00, 2.20, 2.50, 3.00, 3.40)]
  assert fractions == sorted(fractions, reverse=True)
  assert fractions[0] > fractions[-1]
  assert _laf(1.50).fraction == 1.0 and _laf(3.50).fraction == 0.0


@pytest.mark.parametrize("laf", (None, 0.0, -2.10, float("nan"), float("inf"), -float("inf"), 10.0, 100.0, "x"))
def test_laf_invalid_data_blinks_the_laf_row_only(laf):
  watch = TorqueBarWatch()
  torque_row, laf_row = watch.update(100.0, torque=100.0, torque_kind="torque", lat_accel_factor=laf)  # torque 24 % green
  assert laf_row.valid is False and laf_row.text == "횡가속 --" and laf_row.fraction == 0.0 and laf_row.level == "dim"
  assert laf_row.blink is True and laf_row.blink_on is True
  assert torque_row.valid and torque_row.level == "green" and torque_row.blink is False   # independent


# ---- live value: full-range display curve primary, applied LAF fallback while the rust stack does not publish it --

def test_live_value_uses_display_lat_accel_factor_when_published():
  # rust controlsd torqueState.displayLatAccelFactor @15 (full-range display curve, 2026-12-30 '전구간'): wins
  assert torque_gain_lat_accel_value(2.56, 2.10, 1.9, 2.50) == pytest.approx(2.56)
  assert torque_gain_lat_accel_value(2.10, 1.0, 0.0, 2.50) == pytest.approx(2.10)
  assert torque_gain_lat_accel_value(2.10, None, None, None) == pytest.approx(2.10)


def test_live_value_extends_the_effective_factor_over_the_whole_range_when_display_field_is_absent():
  # older rust build (no @15): effectiveLatAccelFactor + desiredLateralAccel run through the same full-range curve
  # straight -> the base factor; gentle curve -> above the base although the applied effective factor is the base
  assert lv.torque_gain_lat_accel_value(None, 2.10, 0.0, 2.50) == pytest.approx(2.10)
  gentle = lv.torque_gain_lat_accel_value(None, 2.10, 1.0, 2.50)
  assert gentle == pytest.approx(2.10 * (1.0 + 0.35 * 1.0 / 3.2))
  assert gentle > 2.10
  # at the ramp cap (desired 3.2) the control factor is 1.35x base, the HUD computes exactly that factor back
  assert lv.torque_gain_lat_accel_value(None, 2.10 * 1.35, 3.2, 2.50) == pytest.approx(2.10 * 1.35)
  # negative desired accel (left curve) uses the magnitude
  assert lv.torque_gain_lat_accel_value(None, 2.10, -1.0, None) == pytest.approx(gentle)
  # middle of the control ramp: undo 1.175x -> base 2.10, then the linear 1.284375x display curve
  mid = lv.torque_gain_lat_accel_value(None, 2.10 * 1.175, 2.6, None)
  assert mid == pytest.approx(2.10 * (1.0 + 0.35 * 2.6 / 3.2))
  # effective without desired accel: the applied factor as is
  assert lv.torque_gain_lat_accel_value(None, 2.835, None, 2.10) == pytest.approx(2.835)


def test_live_value_falls_back_to_applied_laf_when_the_comma_publishes_neither_field():
  # older rust stack sends no field (0.0) or NaN -> the applied LAF (left panel '적용 횡가속')
  for missing in (None, 0.0, -1.0, float("nan"), float("inf"), 10.0, 100.0):
    assert torque_gain_lat_accel_value(missing, missing, None, 2.10) == pytest.approx(2.10), missing
    assert torque_gain_lat_accel_value(None, missing, missing, 2.50) == pytest.approx(2.50), missing
  # nothing usable from any source -> None (the row blinks)
  for bad in (None, 0.0, -1.0, float("nan"), float("inf"), 10.0):
    assert torque_gain_lat_accel_value(bad, bad, None, bad if bad != 10.0 else None) is None, bad
  assert torque_gain_lat_accel_value(float("nan"), None, None, None) is None


def test_full_range_display_curve_matches_the_rust_high_torque_laf_curve():
  # the HUD-side fallback curve uses the same constants as rust controlsd high_torque_laf.rs
  assert (lv.K9_LAF_RAMP_START, lv.K9_LAF_RAMP_FULL, lv.K9_LAF_RAMP_MAX) == (2.0, 3.2, 1.35)
  # input = the applied effectiveLatAccelFactor at that desired accel: base below 2.0, the 1.35x ramp at 3.2+
  assert lv.k9_full_range_torque_gain_laf(2.1, 0.0) == pytest.approx(2.1)
  assert lv.k9_full_range_torque_gain_laf(2.1, 0.8) == pytest.approx(2.1 * 1.0875)
  assert lv.k9_full_range_torque_gain_laf(2.1 * 1.35, 3.2) == pytest.approx(2.1 * 1.35)
  assert lv.k9_full_range_torque_gain_laf(2.1 * 1.35, 4.5) == pytest.approx(2.1 * 1.35)   # clamped at the cap
  assert lv.k9_full_range_torque_gain_laf(2.1, float("nan")) == pytest.approx(2.1)        # no desired accel -> applied
  assert lv.k9_full_range_torque_gain_laf(None, 1.0) is None
  # monotonic over the whole range (straight -> gentle -> corner) with the applied factor the control gives
  def applied(d):
    t = min(1.0, max(0.0, (abs(d) - 2.0) / 1.2))
    return 2.1 * (1.0 + 0.35 * (t * t * (3.0 - 2.0 * t)))
  vals = [lv.k9_full_range_torque_gain_laf(applied(d), d) for d in (0.0, 0.3, 0.8, 1.5, 2.0, 2.6, 3.2, 4.0)]
  assert vals == sorted(vals) and vals[0] < vals[2] < vals[-1]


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


def _live_source(controls_state, car_state=None, alive=None):
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  src.sm = _FakeSM({"controlsState": controls_state, "carState": car_state}, alive)
  return src


def test_live_source_reads_torque_state_effective_lat_accel_factor():
  cs = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=True, effectiveLatAccelFactor=2.835,
                                                             desiredLateralAccel=2.6, displayLatAccelFactor=2.697)))
  src = _live_source(cs, NS(vEgo=20.0), {"controlsState": True, "carState": True})
  assert src._live_effective_lat_accel_factor() == pytest.approx(2.835)      # after the nonlinear ramp
  assert src._live_torque_gain_laf_fields() == pytest.approx((2.697, 2.835, 2.6))   # display @15, effective, desired

  cs = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=False, effectiveLatAccelFactor=2.10)))
  src = _live_source(cs, NS(vEgo=0.0), {"controlsState": True, "carState": True})
  assert src._live_effective_lat_accel_factor() == pytest.approx(2.10)       # inactive frame = applied factor
  assert src._live_torque_gain_laf_fields() == (None, pytest.approx(2.10), None)    # older build: no @15 / desired

  cs = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=True)))  # older rust: field absent
  src = _live_source(cs, NS(vEgo=20.0), {"controlsState": True, "carState": True})
  assert src._live_effective_lat_accel_factor() is None                      # caller falls back to applied LAF
  assert src._live_torque_gain_laf_fields() == (None, None, None)
  cs = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=True, effectiveLatAccelFactor=0.0)))
  src = _live_source(cs, NS(vEgo=20.0), {"controlsState": True, "carState": True})
  assert src._live_effective_lat_accel_factor() == pytest.approx(0.0)        # capnp default 0.0 -> fallback too

  cs = NS(lateralControlState=_FakeLateralState("pidState"), curvature=-0.002)
  src = _live_source(cs, NS(vEgo=30.0), {"controlsState": True, "carState": True})
  assert src._live_effective_lat_accel_factor() is None                      # not torqueState -> applied fallback
  assert src._live_torque_gain_laf_fields() == (None, None, None)

  cs = NS(lateralControlState=_FakeLateralState("torqueState", NS(active=True, effectiveLatAccelFactor=2.835)))
  src = _live_source(cs, NS(vEgo=30.0), {"controlsState": False, "carState": True})
  assert src._live_effective_lat_accel_factor() is None                      # controlsState not alive -> fallback
  src = _live_source(None, NS(vEgo=30.0), {"controlsState": True, "carState": True})
  assert src._live_effective_lat_accel_factor() is None                      # no controlsState data -> fallback


# ---- blink timing ----------------------------------------------------------------------------------------------

def test_torque_release_blinks_4s_holds_the_pre_release_values_then_restores():
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)    # 76 % orange, LAF 2100 green
  assert r[0].level == "orange" and r[0].blink is False and r[0].text == "토크 312/409 · 76%"
  assert r[1].level == "green" and r[1].blink is False and r[1].text == "횡가속 2100"
  r = watch.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)      # released -> trigger
  assert r[0].blink is True and r[0].blink_on is True                     # red on the trigger frame
  # 2026-12-29 준이님 '에러풀림.순간풀림시 깜빡임넣어야지' · '4초간 수치고정 깜빡이': BOTH rows blink red for 4.0 s and
  # keep the value just before the pull-out (312 / 76 % orange, 횡가속 2100), never showing the dropped 0 / '--'
  assert r[0].text == "토크 312/409 · 76%" and r[0].fraction == pytest.approx(312.0 / 409.0) and r[0].level == "orange"
  assert r[1].text == "횡가속 2100" and r[1].fraction == pytest.approx(0.70) and r[1].level == "green"
  assert r[1].blink is True and r[1].blink_on is True
  # 0.4 s period, 0.2 s on: on 0.1..0.3, off 0.3..0.5, on 0.5..0.7 - values stay frozen at 312 / 2100 throughout
  for t, on in ((0.25, True), (0.35, False), (0.51, True), (0.71, False)):
    r = watch.update(t, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
    assert r[0].blink is True and r[0].blink_on is on and r[1].blink is True and r[1].blink_on is on, t
    assert r[0].text == "토크 312/409 · 76%" and r[1].text == "횡가속 2100", t
  # 4.0 s hold: still blinking + frozen at 4.09 s (0.1 + 3.99), over at 4.11 s (0.1 + 4.01) -> live values return
  r = watch.update(4.09, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is True and r[0].text == "토크 312/409 · 76%" and r[1].blink is True and r[1].text == "횡가속 2100"
  r = watch.update(4.11, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False and r[0].text == "토크 0/409 · 0%" and r[0].level == "green" and r[0].fraction == 0.0
  assert r[1].blink is False and r[1].text == "횡가속 2100" and r[1].level == "green"
  assert lv.K9_TORQUE_ERROR_HOLD_S == 4.0 and lv.K9_LAF_ERROR_HOLD_S == 4.0
  watch = TorqueBarWatch()
  assert watch.hold_s == 4.0 and watch.lat_hold_s == 4.0          # 12-29 '4초간 수치고정 깜빡이' defaults


def test_one_or_two_frame_drop_then_immediate_reengage_still_blinks_the_full_hold():
  watch = TorqueBarWatch()
  watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)    # 76 %
  r = watch.update(0.1, torque=10.0, torque_kind="torque", lat_accel_factor=2.10)  # 2.4 % for one frame
  assert r[0].blink is True and r[0].blink_on is True
  assert r[1].blink is True and r[1].blink_on is True                     # LAF row blinks too
  assert r[0].text == "토크 312/409 · 76%" and r[1].text == "횡가속 2100"
  r = watch.update(0.2, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)  # back to 76 % at once
  assert r[0].blink is True and r[0].blink_on is True                     # red, not orange, on the on-phase
  assert r[0].level == "orange" and r[0].text == "토크 312/409 · 76%"
  assert r[1].blink is True
  r = watch.update(1.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is True and r[1].blink is True
  r = watch.update(4.09, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)  # 3.99 s after the drop
  assert r[0].blink is True and r[1].blink is True
  r = watch.update(4.11, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)  # 4.01 s after the drop
  assert r[0].blink is False and r[1].blink is False and r[0].text == "토크 312/409 · 76%" and r[0].level == "orange"


def test_release_needs_high_torque_before_and_a_real_drop():
  # 74 % -> 0 : not high torque before (neither row blinks)
  w = TorqueBarWatch()
  w.update(0.0, torque=303.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False and r[1].blink is False
  # 80 % -> 6 % : a drop, but not released (< 5 %)
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.1, torque=25.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False and r[1].blink is False
  # 80 % -> 4.9 % : released -> both rows blink, held at the pre-release 80 %
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.1, torque=20.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is True and r[1].blink is True and r[0].text == "토크 327/409 · 80%"
  # 99 % -> 0 : released too
  w = TorqueBarWatch()
  w.update(0.0, torque=405.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is True and r[1].blink is True and r[0].text == "토크 405/409 · 99%"
  # a frame gap (> 1 s: HUD not drawn meanwhile) is not a release edge
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(2.0, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False and r[1].blink is False
  # invalid torque in between forgets the previous value too
  w = TorqueBarWatch()
  w.update(0.0, torque=327.0, torque_kind="torque", lat_accel_factor=2.10)
  w.update(0.1, torque=None, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.2, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False and r[1].blink is False


def test_laf_invalid_blink_holds_then_stops_and_is_independent_of_torque_blink():
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=None)   # LAF invalid, torque 76 % orange
  assert r[1].blink is True and r[1].blink_on is True
  assert r[0].blink is False and r[0].level == "orange"                   # torque row untouched
  # kept while invalid: phase toggles, timer moves on
  r = watch.update(0.25, torque=312.0, torque_kind="torque", lat_accel_factor=None)
  assert r[1].blink is True and r[1].blink_on is False
  r = watch.update(0.45, torque=312.0, torque_kind="torque", lat_accel_factor=None)
  assert r[1].blink is True and r[1].blink_on is True
  # data back at 1.2 s: holds 4.0 s from the last invalid sample (0.45 + 4.0 = 4.45 s), then normal again
  r = watch.update(1.2, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[1].valid and r[1].level == "green" and r[1].blink is True and r[1].text == "횡가속 2100"
  r = watch.update(4.44, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[1].blink is True
  r = watch.update(4.46, torque=312.0, torque_kind="torque", lat_accel_factor=1.70)  # red while the blink is over
  assert r[1].blink is False and r[1].level == "red" and r[1].text == "횡가속 1700"
  # LAF invalid does not touch a torque blink running at the same time, and the phase anchors stay separate
  watch = TorqueBarWatch()
  watch.update(0.0, torque=327.0, torque_kind="torque", lat_accel_factor=2.10)       # 80 %
  r = watch.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=None)     # torque release + LAF invalid -> both
  assert r[0].blink is True and r[0].blink_on is True and r[1].blink is True and r[1].blink_on is True
  # the LAF row holds the value it had before going invalid (2100) for the 4 s, never '--' meanwhile
  assert r[1].valid and r[1].text == "횡가속 2100" and r[0].text == "토크 327/409 · 80%"
  r = watch.update(0.41, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)    # 0.31 s after: both off-phase, valid now
  assert r[0].blink is True and r[0].blink_on is False
  assert r[1].blink is True and r[1].blink_on is False and r[1].text == "횡가속 2100"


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
               "횡가속 1500", "횡가속 2100", "횡가속 2500", "횡가속 2835", "횡가속 3500", "횡가속 4200",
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


def test_steer_fault_flag_blinks_both_rows_4s_and_holds_their_values():
  # carState.steerFaultTemporary (EPS fault; seg 21 415 -> 0 -> 40 -> 415 in 0.05 s) seen by the 10 Hz HUD
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=20.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)   # torque 5 %, no release
  assert r[0].valid and r[0].level == "green" and r[0].text == "토크 20/409 · 5%"
  assert r[0].blink is True and r[0].blink_on is True
  # 2026-12-29 준이님 '에러풀림.순간풀림시 깜빡임넣어야지': the LAF row blinks red too (level/number unchanged)
  assert r[1].valid and r[1].level == "green" and r[1].text == "횡가속 2100"
  assert r[1].blink is True and r[1].blink_on is True
  # flag off next frame: the red blink still runs 4.0 s with the 0.4 s / 0.2 s phase, both rows, values held
  r = watch.update(0.25, torque=20.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)   # 0.4 s period, 0.2 s on
  assert r[0].blink_on is False and r[1].blink_on is False
  r = watch.update(0.45, torque=20.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)
  assert r[0].blink_on is True and r[1].blink_on is True
  r = watch.update(3.99, torque=20.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)   # still running at 3.99 s
  assert r[0].blink is True and r[1].blink is True
  assert r[0].text == "토크 20/409 · 5%" and r[1].text == "횡가속 2100"
  r = watch.update(4.01, torque=20.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)   # over at 4.01 s
  assert r[0].blink is False and r[1].blink is False
  # steerFaultPermanent alone does the same; a held flag keeps the blink going past 4.0 s (re-anchored)
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=309.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].blink is True and r[1].blink is True
  r = watch.update(3.75, torque=309.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].blink is True and r[1].blink is True
  r = watch.update(4.00, torque=309.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)   # re-anchored
  assert r[0].blink is True and r[1].blink is True
  r = watch.update(4.05, torque=309.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)
  assert r[0].blink is True and r[1].blink is True
  r = watch.update(8.01, torque=309.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)
  assert r[0].blink is False and r[1].blink is False
  # a fault while the torque row is invalid ("토크 --") still blinks both rows on the on-phase
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=None, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].valid is False and r[0].text == "토크 --" and r[0].blink is True and r[0].blink_on is True
  assert r[1].valid and r[1].blink is True and r[1].blink_on is True and r[1].text == "횡가속 2100"
  # a fault while the LAF row is invalid: both blink and the invalid text stays
  watch = TorqueBarWatch()
  r = watch.update(0.0, torque=20.0, torque_kind="torque", lat_accel_factor=None, steer_fault=True)
  assert r[0].blink is True and r[1].valid is False and r[1].text == "횡가속 --" and r[1].blink is True
  # default (no flag) never blinks on its own
  assert _rows(0.0, torque=20.0, kind="torque")[0].blink is False


def test_fault_freezes_both_values_for_4s_even_when_torque_drops_to_zero_or_dash():
  # normal high torque 76 % (312) + LAF 2100, then the EPS fault lands together with the torque collapse (0 / '--')
  watch = TorqueBarWatch()
  watch.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  r = watch.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].text == "토크 312/409 · 76%" and r[0].fraction == pytest.approx(312.0 / 409.0)
  assert r[1].text == "횡가속 2100" and r[1].fraction == pytest.approx(0.70)
  assert r[0].blink is True and r[1].blink is True
  # live data keeps coming as 0, then invalid, then a different LAF: the held values never move within the 4 s
  for t, torque, laf in ((0.5, 0.0, 2.10), (1.0, 0.0, 2.835), (1.5, None, None), (2.5, None, 2.50), (3.99, 0.0, 2.10)):
    r = watch.update(t, torque=torque, torque_kind="torque", lat_accel_factor=laf, steer_fault=False)
    assert r[0].valid and r[0].text == "토크 312/409 · 76%" and r[0].fraction == pytest.approx(312.0 / 409.0), t
    assert r[1].valid and r[1].text == "횡가속 2100" and r[1].fraction == pytest.approx(0.70), t
    assert r[0].blink is True and r[1].blink is True, t
  # 4.01 s after the fault: blink over and the live values return (torque 0 % / LAF 2100)
  r = watch.update(4.11, torque=0.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=False)
  assert r[0].blink is False and r[1].blink is False
  assert r[0].text == "토크 0/409 · 0%" and r[1].text == "횡가속 2100"
  # fault with torque invalid from the start (nothing to hold on row 1): both blink, row 1 stays '토크 --'
  w = TorqueBarWatch()
  r = w.update(1.0, torque=None, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].text == "토크 --" and r[0].blink is True and r[1].text == "횡가속 2100" and r[1].blink is True


def test_bigger_release_or_new_fault_inside_the_4s_refreshes_the_held_values():
  # first release 312 -> 0 at 0.1 s: held at 312 until 4.1 s; a bigger release 350 -> 0 at 1.1 s refreshes it to 350
  # and restarts the 4 s (to 5.1 s)
  w = TorqueBarWatch()
  w.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].text == "토크 312/409 · 76%" and r[0].blink is True
  r = w.update(1.0, torque=350.0, torque_kind="torque", lat_accel_factor=2.10)     # re-engages high while the hold runs
  assert r[0].text == "토크 312/409 · 76%"                                        # still the held value
  r = w.update(1.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)      # bigger release 350 -> 0
  assert r[0].text == "토크 350/409 · 86%" and r[0].fraction == pytest.approx(350.0 / 409.0)
  assert r[0].blink is True and r[0].blink_on is True
  r = w.update(4.5, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)      # inside the restarted 4 s
  assert r[0].blink is True and r[0].text == "토크 350/409 · 86%"
  r = w.update(5.11, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)     # 4.01 s after the bigger release
  assert r[0].blink is False and r[0].text == "토크 0/409 · 0%"
  # a smaller release inside the 4 s (320 < held 409) extends the blink but keeps the bigger held 409
  w = TorqueBarWatch()
  w.update(0.0, torque=409.0, torque_kind="torque", lat_accel_factor=2.10)
  w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  w.update(1.0, torque=320.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(1.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].text == "토크 409/409 · 100%" and r[0].blink is True
  r = w.update(4.5, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is True and r[0].text == "토크 409/409 · 100%"
  r = w.update(5.11, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False
  # a new fault inside the 4 s refreshes the held row 1 to the value at that fault and restarts the 4 s
  w = TorqueBarWatch()
  w.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)
  w.update(1.0, torque=100.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(1.1, torque=100.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].text == "토크 100/409 · 24%" and r[0].blink is True and r[1].blink is True
  r = w.update(4.5, torque=100.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is True and r[1].blink is True
  r = w.update(5.11, torque=100.0, torque_kind="torque", lat_accel_factor=2.10)
  assert r[0].blink is False and r[1].blink is False
  # a new fault while the torque is still 0 after a release keeps the last pre-drop value (never freezes on 0 %)
  w = TorqueBarWatch()
  w.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)          # release -> held 312
  w.update(0.5, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)          # still 0: must not replace the held value
  r = w.update(0.6, torque=0.0, torque_kind="torque", lat_accel_factor=2.10, steer_fault=True)
  assert r[0].text == "토크 312/409 · 76%" and r[0].fraction == pytest.approx(312.0 / 409.0) and r[0].blink is True
  r = w.update(4.7, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)      # 4.1 s after the new fault
  assert r[0].blink is False and r[0].text == "토크 0/409 · 0%"


def test_laf_row_holds_its_value_for_4s_on_release_and_returns_to_live_laf():
  w = TorqueBarWatch()
  w.update(0.0, torque=312.0, torque_kind="torque", lat_accel_factor=2.10)
  r = w.update(0.1, torque=0.0, torque_kind="torque", lat_accel_factor=2.50)     # pull-out frame: LAF at the event
  assert r[1].text == "횡가속 2500" and r[1].fraction == pytest.approx(0.50) and r[1].blink is True
  for t, laf in ((0.5, 2.835), (1.0, 1.70), (2.0, None)):
    r = w.update(t, torque=0.0, torque_kind="torque", lat_accel_factor=laf)
    assert r[1].valid and r[1].text == "횡가속 2500" and r[1].fraction == pytest.approx(0.50), t
    assert r[1].level == "green" and r[1].blink is True, t
  r = w.update(4.11, torque=0.0, torque_kind="torque", lat_accel_factor=2.10)   # 4.01 s later: live again
  assert r[1].blink is False and r[1].text == "횡가속 2100" and r[1].level == "green"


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

  state = lambda torque, laf, fault_t=False, fault_p=False: SimpleNamespace(
      steering_output=torque, steering_output_kind="torque", steer_torque_max=None,
      torque_gain_lat_accel_factor=laf, steer_fault_temporary=fault_t, steer_fault_permanent=fault_p)
  r._k9l_draw_torque_bars(state(-312.0, 2.10))                    # 76 % orange, 횡가속 2100 green (bar 70 %)
  x0, y0, x1, y1 = r._k9l_torque_panel_rect()
  assert rects[0][:4] == (x0, y0, x1 - x0, y1 - y0)              # the panel box first
  assert texts == [("토크 312/409 · 76%", x0 + cr.K9_TORQUE_PANEL_PAD, cr.K9_TORQUE_ROW_BASE0,
                    cr.K9_TORQUE_TEXT_SIZE, cr.K9_TORQUE_COLOR_ORANGE),
                   ("횡가속 2100", x0 + cr.K9_TORQUE_PANEL_PAD, cr.K9_TORQUE_ROW_BASE0 + cr.K9_TORQUE_ROW_STEP,
                    cr.K9_TORQUE_TEXT_SIZE, cr.K9_TORQUE_COLOR_GREEN)]
  assert len(bars) == 2
  for i, (bar_x, bar_y, bar_w, bar_h, fraction, color) in enumerate(bars):
    assert bar_x == x0 + cr.K9_TORQUE_PANEL_PAD and bar_w == (x1 - x0) - 2.0 * cr.K9_TORQUE_PANEL_PAD
    assert bar_y == cr.K9_TORQUE_ROW_BASE0 + i * cr.K9_TORQUE_ROW_STEP + cr.K9_TORQUE_BAR_DY
    assert bar_h == cr.K9_TORQUE_BAR_H and 0.0 <= fraction <= 1.0
  assert bars[0][4] == pytest.approx(312.0 / 409.0) and bars[0][5] == cr.K9_TORQUE_COLOR_ORANGE
  assert bars[1][4] == pytest.approx(0.70) and bars[1][5] == cr.K9_TORQUE_COLOR_GREEN

  # release from 76 % to 0 %: on-phase red on BOTH rows (number and bar) - 12-29 '순간풀림시 깜빡임'
  clock["t"] = 500.1
  r._k9l_draw_torque_bars(state(0.0, 2.10))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-1][4] == cr.K9_TORQUE_COLOR_RED and bars[-1][5] == cr.K9_TORQUE_COLOR_RED
  # 4 s hold: the texts and bars stay at the pre-release 312 / 76 % and 2100 (not the dropped 0 %)
  assert texts[-2][0] == "토크 312/409 · 76%" and bars[-2][4] == pytest.approx(312.0 / 409.0)
  assert texts[-1][0] == "횡가속 2100" and bars[-1][4] == pytest.approx(0.70)
  # off-phase: back to the held values' colours (torque 76 % orange, LAF 2100 green)
  clock["t"] = 500.35
  r._k9l_draw_torque_bars(state(0.0, 2.10))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_ORANGE and texts[-2][0] == "토크 312/409 · 76%"
  assert texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN and bars[-1][5] == cr.K9_TORQUE_COLOR_GREEN
  # 98 % torque + high-torque ramp LAF 2835 (after the 4 s hold ended at 504.1): torque red, LAF green bar 33 %
  clock["t"] = 504.15
  r._k9l_draw_torque_bars(state(409.0, 2.835))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-1][0] == "횡가속 2835" and texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN
  assert bars[-1][4] == pytest.approx(0.3325) and bars[-1][5] == cr.K9_TORQUE_COLOR_GREEN
  # low factor 1700: red with the bar almost full (inverted: stronger torque = bigger bar)
  clock["t"] = 504.2
  r._k9l_draw_torque_bars(state(100.0, 1.70))
  assert texts[-1][0] == "횡가속 1700" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  assert bars[-1][4] == pytest.approx(0.90) and bars[-1][5] == cr.K9_TORQUE_COLOR_RED
  # orange band 1701 .. 1999
  clock["t"] = 504.25
  r._k9l_draw_torque_bars(state(100.0, 1.90))
  assert texts[-1][4] == cr.K9_TORQUE_COLOR_ORANGE and bars[-1][5] == cr.K9_TORQUE_COLOR_ORANGE
  assert bars[-1][4] == pytest.approx(0.80)
  # invalid LAF only: LAF row red on the on-phase, torque row keeps its colour
  clock["t"] = 504.3
  r._k9l_draw_torque_bars(state(100.0, None))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  assert texts[-1][0] == "횡가속 --" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  # steerFaultTemporary streamed in the snapshot: BOTH rows blink red for 4.0 s and hold 100 (24 %) / 2100
  clock["t"] = 510.0
  r._k9l_draw_torque_bars(state(100.0, 2.10, fault_t=True))
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and bars[-2][5] == cr.K9_TORQUE_COLOR_RED
  assert texts[-2][0] == "토크 100/409 · 24%"
  assert texts[-1][0] == "횡가속 2100" and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  assert bars[-1][5] == cr.K9_TORQUE_COLOR_RED
  clock["t"] = 511.0
  r._k9l_draw_torque_bars(state(100.0, 2.10))                                # flag off: still blinking (on-phase)
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and texts[-1][4] == cr.K9_TORQUE_COLOR_RED
  clock["t"] = 511.1
  r._k9l_draw_torque_bars(state(100.0, 2.10))                                # off-phase -> held colours (24 % green)
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN and texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN
  # during the hold even a torque drop to 0 keeps the frozen 100 / 2100 on screen
  clock["t"] = 512.0
  r._k9l_draw_torque_bars(state(0.0, 2.50))
  assert texts[-2][0] == "토크 100/409 · 24%" and bars[-2][4] == pytest.approx(100.0 / 409.0)
  assert texts[-1][0] == "횡가속 2100" and bars[-1][4] == pytest.approx(0.70)
  clock["t"] = 514.05
  r._k9l_draw_torque_bars(state(0.0, 2.50))                                  # 4.05 s after: blink over, live values
  assert texts[-2][0] == "토크 0/409 · 0%" and texts[-2][4] == cr.K9_TORQUE_COLOR_GREEN
  assert texts[-1][0] == "횡가속 2500" and texts[-1][4] == cr.K9_TORQUE_COLOR_GREEN
  clock["t"] = 520.0
  r._k9l_draw_torque_bars(state(100.0, 2.10, fault_p=True))                 # steerFaultPermanent alone
  assert texts[-2][4] == cr.K9_TORQUE_COLOR_RED and texts[-1][4] == cr.K9_TORQUE_COLOR_RED


def test_snapshot_copy_keeps_torque_state_effective_lat_accel_factor():
  # the comma snapshot path (hud_protocol.display_event, carrot-wip log.capnp) keeps the new @14 field of torqueState
  import hud_protocol as P
  from openpilot.cereal import log
  ev = log.Event.new_message()
  cs = ev.init("controlsState")
  ts = cs.lateralControlState.init("torqueState")
  ts.active = True
  ts.actualLateralAccel = 1.2
  ts.effectiveLatAccelFactor = 2.835
  ts.displayLatAccelFactor = 2.697
  raw = P.display_event("controlsState", ev.controlsState, ev.logMonoTime, ev.valid)
  with log.Event.from_bytes(raw) as dec:
    assert dec.controlsState.lateralControlState.which() == "torqueState"
    assert dec.controlsState.lateralControlState.torqueState.effectiveLatAccelFactor == pytest.approx(2.835)
    assert dec.controlsState.lateralControlState.torqueState.displayLatAccelFactor == pytest.approx(2.697)
    assert dec.controlsState.lateralControlState.torqueState.active is True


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
               "torque_gain_lat_accel_factor", "steer_fault_temporary", "steer_fault_permanent"):
    assert word in draw, word
  from cluster_models import ClusterUiState
  assert ClusterUiState.__dataclass_fields__["steer_torque_max"].default is None
  assert ClusterUiState.__dataclass_fields__["torque_gain_lat_accel_factor"].default is None
  assert ClusterUiState.__dataclass_fields__["steer_fault_temporary"].default is False
  assert ClusterUiState.__dataclass_fields__["steer_fault_permanent"].default is False
  # the live source resolves the real-time torque-gain LAF (torqueState.effectiveLatAccelFactor, applied LAF fallback)
  live_src = Path(cluster_live.__file__).read_text(encoding="utf-8")
  assert "steer_torque_max=steer_torque_max" in live_src
  assert "torque_gain_lat_accel_factor=torque_gain_laf" in live_src
  assert "steer_fault_temporary=steer_fault_temporary" in live_src
  assert "steer_fault_permanent=steer_fault_permanent" in live_src
  assert "torque_gain_lat_accel_value(display_laf, effective_laf, desired_laf, t_af)" in live_src
  assert "displayLatAccelFactor" in live_src
  assert "desiredLateralAccel" in live_src
  assert "effectiveLatAccelFactor" in live_src
  assert callable(cluster_live.OpenpilotLiveSource._live_steer_torque_max)
  assert callable(cluster_live.OpenpilotLiveSource._live_torque_gain_laf_fields)
  assert callable(cluster_live.OpenpilotLiveSource._live_effective_lat_accel_factor)
  assert callable(cluster_live.OpenpilotLiveSource._live_steer_faults)
  # the snapshot carState carry the EPS fault flags the steerFault blink reads
  assert "steerFaultTemporary" in P.SERVICE_FIELDS["carState"]
  assert "steerFaultPermanent" in P.SERVICE_FIELDS["carState"]
  # the snapshot carries controlsState.lateralControlState whole (torqueState.effectiveLatAccelFactor included)
  assert "lateralControlState" in P.SERVICE_FIELDS["controlsState"]
  # the Jetson host bundle's cereal schema (carrot-wip log.capnp) has the field at the same shared ordinal @14
  schema = (REPO / "openpilot" / "cereal" / "log.capnp").read_text(encoding="utf-8")
  block = schema[schema.index("  struct LateralTorqueState {"):]
  block = block[:block.index("}")]
  assert "effectiveLatAccelFactor @14 :Float32;" in block
  assert "displayLatAccelFactor @15 :Float32;" in block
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
