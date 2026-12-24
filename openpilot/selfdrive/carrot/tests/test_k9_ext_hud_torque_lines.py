"""External HUD torque lines (보노보노 2026-10-30 18:10 "마찰학습값이 0.11이면 웹에서설정하는것처럼 110", 18:24 "헌재 학습값
띄우게하고 100%안찻으면 아래에 퍼센트 띄워", 18:27 "학습값과 적용되고잇는값 위아래로 띄워"). Display only.
  '학습 횡가속 2745  마찰 105'  liveTorqueParameters Filtered, whatever LateralTorqueCustom is
  '적용 횡가속 2500  마찰 130'  applied_torque (what latcontrol_torque uses)
  '토크학습 61%'                only while calPerc < 100 ('-' unknown), its slot stays empty at 100
Numbers are the web menu units of LateralTorqueAccelFactor / LateralTorqueFriction: x 1000, round half up.
GL checks need xvfb-run."""
import os
import sys
from dataclasses import fields, replace
from pathlib import Path
from types import SimpleNamespace as NS

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER))

from cluster_lat_values import (
  applied_torque, learned_torque_filtered, torque_applied_text, torque_learn_text, torque_learned_text,
  learned_pid_text, learned_df_text, learned_angle_stiffness_text, learned_laneless_kova_text, parse_kova_learned,
)


def _lt(perc, af_f=2.745, fr_f=0.1046, af_raw=3.163, fr_raw=0.087):
  return NS(calPerc=perc, latAccelFactorRaw=af_raw, frictionCoefficientRaw=fr_raw,
            latAccelFactorFiltered=af_f, frictionCoefficientFiltered=fr_f)


def test_learned_line_is_filtered_x1000_whatever_custom():
  assert learned_torque_filtered(_lt(61)) == (pytest.approx(2.745), pytest.approx(0.1046))
  assert torque_learned_text(*learned_torque_filtered(_lt(61))) == "학습 횡가속 2745  마찰 105"
  assert torque_learned_text(*learned_torque_filtered(_lt(100))) == "학습 횡가속 2745  마찰 105"
  # LateralTorqueCustom 1: the applied line shows the menu values, the learned line still the Filtered ones (never Raw 3163 / 87)
  _, af, fr = applied_torque(_lt(61), 1, 2500, 130)
  assert torque_applied_text(af, fr) == "적용 횡가속 2500  마찰 130"
  assert torque_learned_text(*learned_torque_filtered(_lt(61))) == "학습 횡가속 2745  마찰 105"


def test_applied_line_is_applied_torque_x1000():
  assert torque_applied_text(*applied_torque(_lt(61), 0)[1:]) == "적용 횡가속 2745  마찰 105"      # custom 0 -> Filtered
  assert torque_applied_text(*applied_torque(_lt(61), 1, 2500, 131)[1:]) == "적용 횡가속 2500  마찰 131"
  assert torque_applied_text(*applied_torque(_lt(100), 1, 3300, 95)[1:]) == "적용 횡가속 3300  마찰 95"
  assert torque_applied_text(*applied_torque(_lt(61), None, 2500, 131)[1:]) == "적용 횡가속 -  마찰 -"   # menu not read yet


def test_web_units_round_half_up():
  # x 1000, then round half up (not Python's round-half-even): 0.1105 -> 110.5 -> 111
  assert torque_learned_text(2.4495, 0.1105) == "학습 횡가속 2450  마찰 111"
  assert torque_learned_text(2.4494, 0.1104) == "학습 횡가속 2449  마찰 110"
  assert torque_applied_text(2.5, 0.0005) == "적용 횡가속 2500  마찰 1"
  assert torque_applied_text(2.0, 0.0) == "적용 횡가속 2000  마찰 0"


def test_unknown_values_dash():
  assert torque_learned_text(None, None) == "학습 횡가속 -  마찰 -"
  assert torque_applied_text(float("nan"), float("inf")) == "적용 횡가속 -  마찰 -"
  assert learned_torque_filtered(None) == (None, None)
  assert learned_torque_filtered(NS(calPerc=50)) == (None, None)                       # broken message
  assert learned_torque_filtered(_lt(61, float("nan"), -0.1)) == (None, None)          # non-finite / impossible
  assert learned_torque_filtered(_lt(61, 0.0, 0.0)) == (None, pytest.approx(0.0))


def test_percent_line_only_while_learning():
  assert torque_learn_text(99) == "토크학습 99%"
  assert torque_learn_text(0) == "토크학습 0%"
  assert torque_learn_text(100) is None
  assert torque_learn_text(None) == "토크학습 -"


def test_new_state_fields_default_unknown():
  from cluster_models import ClusterUiState
  defaults = {f.name: f.default for f in fields(ClusterUiState)}
  assert defaults["torque_filtered_lat_accel_factor"] is None and defaults["torque_filtered_friction"] is None


def test_live_source_learned_reads_filtered():
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  sm = {"liveTorqueParameters": _lt(61)}
  src._service_data = lambda n: sm.get(n)
  src._service_alive = lambda n: sm.get(n) is not None
  assert src._live_torque_learned() == (pytest.approx(2.745), pytest.approx(0.1046))
  sm.clear()
  assert src._live_torque_learned() == (None, None)


def _lat_state(perc=61, unknown=False):
  if unknown:
    return NS(applied_steer_ratio=None, applied_steer_delay_s=None, delay_learn_perc=None, delay_learn_s=None,
              torque_learn_perc=None, torque_learn_lat_accel_factor=None, torque_learn_friction=None,
              torque_filtered_lat_accel_factor=None, torque_filtered_friction=None, learned_steer_ratio=None,
              learned_kp=None, learned_ki=None, learned_kf=None, learned_kd=None,
              learned_angle_offset_deg=None, learned_stiffness_factor=None, learned_laneless_centering=None,
              learned_kova_shifts=None)
  return NS(applied_steer_ratio=12.9, applied_steer_delay_s=0.2, delay_learn_perc=63, delay_learn_s=0.24,
            torque_learn_perc=perc, torque_learn_lat_accel_factor=2.5, torque_learn_friction=0.13,
            torque_filtered_lat_accel_factor=2.745, torque_filtered_friction=0.1046, learned_steer_ratio=13.4167,
            learned_kp=1.035, learned_ki=0.1, learned_kf=0.995, learned_kd=0.05,
            learned_angle_offset_deg=0.12, learned_stiffness_factor=1.03, learned_laneless_centering=80,
            learned_kova_shifts=(0.12, 0.08, 0.05))


def test_learned_only_lines_replace_the_applied_values():
  # 2026-12-24 (준이님 "자동학습적용되는목록으로 바꿔라" / "적용값제외하고 학습값만띄워"): no 적용 line;
  # learned 조향비/지연, 횡가속/마찰 and the P·I·F·D learner gains in web units x100.
  assert learned_pid_text(1.035, 0.1) == "학습 Kp 104  학습 Ki 10"      # x100 round half up
  assert learned_df_text(0.995, 0.05) == "학습 Kf 100  학습 Kd 5"
  assert learned_pid_text(None, None) == "학습 Kp -  학습 Ki -"
  assert learned_df_text(float("nan"), float("inf")) == "학습 Kf -  학습 Kd -"
  for text in (learned_pid_text(1.0, 0.1), learned_df_text(1.0, 0.0)):
    assert "적용" not in text
  # 2026-12-24 "글자크기줄여서라도 다넣어": the rest of the learned steering values, lines 5 and 6.
  assert learned_angle_stiffness_text(0.12, 1.03) == "학습 영점 0.12°  학습 강성 1.03"
  assert learned_angle_stiffness_text(-0.08, 0.995) == "학습 영점 -0.08°  학습 강성 1.00"
  assert learned_angle_stiffness_text(None, None) == "학습 영점 -  학습 강성 -"
  assert learned_angle_stiffness_text(float("nan"), float("inf")) == "학습 영점 -  학습 강성 -"
  assert learned_laneless_kova_text(80, (0.12, 0.08, 0.05)) == "학습 레인리스 80%  학습 코바 +12/+8/+5cm"
  assert learned_laneless_kova_text(100, (-0.08, 0.0, 0.30)) == "학습 레인리스 100%  학습 코바 -8/0/+30cm"
  assert learned_laneless_kova_text(None, None) == "학습 레인리스 -  학습 코바 -"
  assert learned_laneless_kova_text(80, (None, 0.1, 0.2)) == "학습 레인리스 80%  학습 코바 -"


def test_parse_kova_learned():
  record = ('{"version":1,"carFingerprint":"KIA_K9","modelKey":"jetlink:abc","s":[0.12,0.08,0.05],'
            '"n":[600,300,120]}')
  assert parse_kova_learned(record) == (pytest.approx(0.12), pytest.approx(0.08), pytest.approx(0.05))
  assert parse_kova_learned(record.encode()) == (pytest.approx(0.12), pytest.approx(0.08), pytest.approx(0.05))
  assert parse_kova_learned(None) is None
  assert parse_kova_learned(b"not json") is None
  assert parse_kova_learned('{"s":[0.1,0.2]}') is None
  assert parse_kova_learned('{"s":[0.1,null,0.3]}') is None
  assert parse_kova_learned('{"version":1}') is None
  assert parse_kova_learned([0.1, 0.2, 0.3]) is None


def test_live_learned_centering_reads_params_once_a_second():
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  kova = '{"version":1,"s":[0.12,0.08,0.05],"n":[1,1,1]}'
  src.params = {"LanelessCenteringLearned": b"80", "KovaLaneCenteringLearned": kova.encode()}
  laneless, shifts = src._live_learned_centering(1000.0)
  assert laneless == 80 and shifts == (pytest.approx(0.12), pytest.approx(0.08), pytest.approx(0.05))
  src.params["LanelessCenteringLearned"] = b"95"          # cached for 1 s
  assert src._live_learned_centering(1000.6)[0] == 80
  assert src._live_learned_centering(1001.1)[0] == 95
  src.params = {}
  assert src._live_learned_centering(1002.2) == (None, None)
  src.params = {"LanelessCenteringLearned": b"nan", "KovaLaneCenteringLearned": b"broken"}
  assert src._live_learned_centering(1003.3) == (None, None)


def test_live_learned_live_parameters_reads_angle_and_stiffness():
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  lp = NS(angleOffsetAverageDeg=0.12, angleOffsetDeg=0.5, stiffnessFactor=1.03)
  src._service_data = lambda name: lp if name == "liveParameters" else None
  src._service_alive = lambda name: name == "liveParameters"
  assert src._live_learned_live_parameters() == (pytest.approx(0.12), pytest.approx(1.03))
  lp = NS(angleOffsetDeg=-0.08, stiffnessFactor=0.97)     # no average field -> instant angleOffsetDeg
  assert src._live_learned_live_parameters() == (pytest.approx(-0.08), pytest.approx(0.97))
  src._service_alive = lambda name: False
  assert src._live_learned_live_parameters() == (None, None)


def test_live_learned_pif_reads_the_snapshot_params():
  from cluster_live import OpenpilotLiveSource
  src = object.__new__(OpenpilotLiveSource)
  src.params = {"LateralPifKp": b"1.0350", "LateralPifKi": b"0.1000", "LateralPifKf": "0.9950", "LateralPifKd": b"0.0500"}
  assert src._live_learned_pif(1000.0) == (pytest.approx(1.035), pytest.approx(0.1), pytest.approx(0.995), pytest.approx(0.05))
  # Learner off: keys omitted -> None ('-'), a stale read never lingers past the refresh.
  src.params = {}
  assert src._live_learned_pif(1000.6) == (None, None, None, None)


def test_renderer_fixed_slots():
  import cluster_renderer as cr
  calls = []
  r = object.__new__(cr.ClusterUiRenderer)
  r._draw_text_with_stroke = lambda text, x, y, *a, **k: calls.append((text, y))
  cr.ClusterUiRenderer._draw_lat_values(r, _lat_state(61))
  # 2026-12-24: applied lines removed; all 12 learned values on 6 fixed slots (2 pairs per line).
  assert calls == list(zip(("학습 조향비 13.42  학습지연 0.24초", "학습 횡가속 2745  마찰 105",
                            "학습 Kp 104  학습 Ki 10", "학습 Kf 100  학습 Kd 5",
                            "학습 영점 0.12°  학습 강성 1.03", "학습 레인리스 80%  학습 코바 +12/+8/+5cm"),
                           cr.LAT_VALUES_SLOT_Y, strict=True))
  first = list(calls)
  calls.clear()
  cr.ClusterUiRenderer._draw_lat_values(r, _lat_state(100))
  assert calls == first                                   # 2026-11-11: 토크학습 % line removed, torque calPerc changes nothing
  calls.clear()
  cr.ClusterUiRenderer._draw_lat_values(r, _lat_state(unknown=True))
  assert [t for t, _ in calls] == ["학습 조향비 --  학습지연 --", "학습 횡가속 -  마찰 -",
                                   "학습 Kp -  학습 Ki -", "학습 Kf -  학습 Kd -",
                                   "학습 영점 -  학습 강성 -", "학습 레인리스 -  학습 코바 -"]
  ys = list(cr.LAT_VALUES_SLOT_Y)
  assert len(ys) == cr.LAT_VALUES_LINES == 6
  assert ys == sorted(ys) and ys[-1] < cr.TPMS_STATUS_CAR_CENTER_Y - cr.TPMS_STATUS_ICON_H * 0.5
  assert cr.LAT_VALUES_SLOT_Y[:3] == cr.LAT_VALUES_LINE_Y and cr.LAT_VALUES_SLOT_Y[3:] == cr.TORQUE_LINE_Y
  # 6 lines fit the 111 px room (TPMS car centre - 150 .. icon top) at 16 px / 18 px step.
  assert ys[0] >= cr.TPMS_STATUS_CAR_CENTER_Y - 150.0 and ys[-1] + cr.LAT_VALUES_FONT_SIZE * 0.5 < 390.5


# ---------------------------------------------------------------- GL (xvfb-run)
gl = pytest.mark.skipif(not os.environ.get("DISPLAY"), reason="needs a GL display (xvfb-run)")


def _state(**kw):
  from cluster_models import DetectedVehicle, SimulatorInput
  from cluster_simulator import ClusterSimulator
  base = ClusterSimulator().update(SimulatorInput(), 0.05)
  return replace(base, speed_kph=62.0, cruise_kph=80, speed_limit_kph=80, onroad=True, gear_text="D",
                 left_lane_line_confidence=1.0, right_lane_line_confidence=1.0,
                 detected_vehicles=(DetectedVehicle("L1", 32.0, 0.0, source="radarState", primary=True,
                                                    absolute_speed_kph=58.0),), **kw)


def _rgb(png):
  import io
  from PIL import Image
  return Image.open(io.BytesIO(png)).convert("RGB")


@gl
def test_torque_lines_fixed_slots_no_overlap():
  from PIL import ImageChops
  from cluster_config import CLUSTER_PANEL_LAYOUT_DRIVING_LEFT, CLUSTER_PANEL_LAYOUT_DRIVING_RIGHT
  import cluster_renderer as cr
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r.open(hidden=True)
  try:
    for layout in (CLUSTER_PANEL_LAYOUT_DRIVING_LEFT, CLUSTER_PANEL_LAYOUT_DRIVING_RIGHT):
      r.set_panel_layout(layout)
      sx, sy = r.width / cr.DESIGN_WIDTH, r.height / cr.DESIGN_HEIGHT
      shift = 0.0 if layout == CLUSTER_PANEL_LAYOUT_DRIVING_LEFT else cr.NAVI_LIVE_PANEL_W
      drive = (int(shift * sx), 0, int((shift + cr.NAVI_LIVE_PANEL_X) * sx), r.height)
      shots = {}
      for name, kw in (("61", vars(_lat_state(61))), ("100", vars(_lat_state(100))), ("none", vars(_lat_state(unknown=True)))):
        s = _state(**kw)
        r.render_to_png_bytes(s)
        with_line = _rgb(r.render_to_png_bytes(s))
        orig = r._draw_lat_values
        r._draw_lat_values = lambda _s: None
        try:
          r.render_to_png_bytes(s)
          without = _rgb(r.render_to_png_bytes(s))
        finally:
          r._draw_lat_values = orig
        shots[name] = with_line
        diff = ImageChops.difference(with_line, without)
        half = cr.HUD_LINE_STEP * 0.5
        prev_bottom = None
        for i, y in enumerate(cr.LAT_VALUES_SLOT_Y):
          band = (drive[0], int(round((y - half) * sy)), drive[2], int(round((y + half) * sy)))
          b = diff.crop(band).getbbox()
          # 2026-11-11: line 5 is 학습 조향비 now, drawn in every case (토크학습 % line removed)
          assert b is not None, (layout, name, i)
          box = (b[0] + band[0], b[1] + band[1], b[2] + band[0], b[3] + band[1])
          # at least one empty row between neighbouring lines (a line running into the next slot would close it)
          assert prev_bottom is None or box[1] >= prev_bottom + 1, (layout, name, i, box, prev_bottom)
          prev_bottom = box[3]
          assert box[3] <= (cr.TPMS_STATUS_CAR_CENTER_Y - cr.TPMS_STATUS_ICON_H * 0.5) * sy   # above the TPMS car
          # nothing else drawn under the line (lane-probability badge, lane lines, car, other text)
          under = without.crop(box).convert("L")
          assert sum(under.histogram()[91:]) <= 0.01 * under.width * under.height, (layout, name, i, box)
      # fixed slots: lines 1..4 are the same pixels with (61 %) and without (100 %) the % line
      top = int(round((cr.LAT_VALUES_SLOT_Y[0] - cr.HUD_LINE_STEP * 0.5) * sy))
      bottom = int(round((cr.LAT_VALUES_SLOT_Y[3] + cr.HUD_LINE_STEP * 0.5) * sy))
      region = (drive[0], top, drive[2], bottom)
      assert ImageChops.difference(shots["61"].crop(region), shots["100"].crop(region)).getbbox() is None
  finally:
    r.close()
