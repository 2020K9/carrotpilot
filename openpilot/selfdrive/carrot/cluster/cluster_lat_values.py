"""SR / SAD text above the external HUD TPMS car (보노보노 2026-10-24 23:39).

Shows the steer ratio and the steer actuator delay that lateral control actually
uses, worked out the same way the control processes do. Display only: nothing
here is read back by controls.

- SR: controlsd.state_control -> VM.update_params(x, resolve_vehicle_model_steer_ratio(
  lp.steerRatio, SteerRatioRate, CustomSR)). CustomSR*0.1 > 1 wins (fixed), otherwise
  the learned liveParameters.steerRatio scaled by SteerRatioRate %. While liveParameters
  is not usable yet controlsd uses NominalLateralParameters(CP.steerRatio).
- SAD: modeld (laneless) uses SteerActuatorDelay*0.01 when > 0, otherwise
  liveDelay.lateralDelay (learned); controlsd lane mode does the same (== 0 -> liveDelay).

Lane line above it (보노보노 2026-10-25 20:16 "라이브값 따로 못보나, 좌우치우침"; the first 'OFS / LC' text of 7ba6432e is
replaced by the Korean line below since 6fc96445):
- offset: car (comma device, modelV2 y = 0) from the lane centre [m] (+ right, - left), modelV2 inner lane lines at x = 0,
  the same measurement K9LaneAssist's centre hold uses ( -(y1 + y2) / 2 ), with a 0.5 s low-pass. None ('--') while either
  inner line is weak (prob < LANE_P_MIN, std > LANE_STD_MAX) or the width is implausible (outside LANE_W_MIN..LANE_W_MAX).
- state: controlsState.k9LaneState from controlsd (0 switch off, 1 on but not holding, 2 / 3 holding). controlsState.k9LaneAccel
  (lateral accel the hold adds, m/s^2, + = toward the right) is logged but not shown.

2026-10-25 23:49 (보노보노 "hud는 수정 다 했니"): one Korean line, shown whatever K9LaneAssist is set to:
  '치우침 우 12cm · 좌 1.87m 우 1.63m · 보정 켬'
  치우침 = offset above (좌 / 우 + cm, '가운데' under 2 cm, '--' while the lines are weak); 보정 = 꺼짐 (switch 0) / 대기 (on, not
  pushing) / 켬 (pushing now).
  좌 / 우 (보노보노 2026-10-26 01:20 "콤마 기준"): distance from the car centre (comma device, modelV2 y = 0) to the middle of that
  inner lane line at x = 0, i.e. -y1 / y2 ('--' for a weak line, or outside GAP_MIN_M..GAP_MAX_M). So 좌 + 우 = lane width and
  (좌 - 우) / 2 = 치우침 to the right (before the 0.5 s low-pass): 우 12cm -> 좌 is 24 cm more than 우. Until then it was the gap
  from the car side (minus K9 half width 0.9575 m).

2026-10-26 (보노보노 2026-10-25 20:28 / 20:38 / 20:43 / 20:53, branch k9-hud-ld-lt): five Korean lines above the TPMS car, all
labels in Korean, no 적용 / 미적용 text, no 보정 state:
  1 '조향비 12.90  지연설정 0.20초'         (SR / SAD as above)
  2 '지연학습 63%  0.24초'                  (liveDelay.calPerc, learned lag: lateralDelayEstimate while calPerc < 100, lateralDelay at 100)
  3 '토크학습 61%  횡가속 3.16  마찰 0.09'  (liveTorqueParameters.calPerc, latAccelFactor / frictionCoefficient: Raw while calPerc < 100,
                                          Filtered at 100; '-' while nothing is learned yet: calPerc 0 and raw 0)
  4 '치우침 → 12cm'                         (offset above, → right / ← left (보노보노 2026-10-26 20:37 "좌우를 화살표로"), '가운데' under 2 cm, '--' weak lines)
  5 '좌 1.87m   우 1.63m'          (comma-centre gaps above, unchanged since 98c9e407)
  Lines 2 / 3 show the learners' current numbers whether or not lateral control uses them (SteerActuatorDelay > 0 and
  LateralTorqueCustom 1 mean the fixed values are used); the HUD does not say which.

2026-10-26 17:24 (보노보노 "외부uhd에 넣은거 콤마화면에서는 빼라", 17:23 "횡가속은 3.3~4 왔다갔다하는데 뭘 집어넣어 놓은 거니?"):
  - the comma (mici) screen no longer shows the two K9 lane lines (6fc96445); the external HUD keeps all five lines.
  - line 3 numbers = what latcontrol_torque applies (applied_torque), never Raw: LateralTorqueCustom > 0 -> the menu values
    LateralTorqueAccelFactor / LateralTorqueFriction x 0.001, else liveTorqueParameters Filtered (CarParams values until learned).
    Raw is the instant fit of whatever points torqued has (rlog 1ca / 1cc at calPerc 14..63 %: 2.78..3.54, while the full fits
    of 1c8 / 1c9 at 100 % were 2.59..2.97 with Filtered 2.62..2.75), it jumps every update and lateral control never uses it.
    The % stays liveTorqueParameters.calPerc.
  - (보노보노 17:29 "토크학습100%차면 현재학습값으로 변하게만들어") with LateralTorqueCustom 1 latcontrol_torque now cross-fades
    from the menu values to Filtered once torqued is valid (controls/lib/k9_torque_learn.py); the HUD runs the same rule.

2026-10-30 (보노보노 18:10 "마찰학습값이 0.11이면 웹에서설정하는것처럼 110", 18:24 "헌재 학습값 띄우게하고 100%안찻으면 아래에
퍼센트 띄워", 18:27 "학습값과 적용되고잇는값 위아래로 띄워"): line 3 becomes three lines, numbers in the web menu units of
LateralTorqueAccelFactor / LateralTorqueFriction (x 1000, round half up: 0.1105 -> 111, 2.4495 -> 2450):
  '학습 횡가속 2745  마찰 105'  liveTorqueParameters Filtered = what torqued publishes now, whatever LateralTorqueCustom is
  '적용 횡가속 2500  마찰 130'  applied_torque above (unchanged)
  '토크학습 61%'                calPerc, only while < 100 ('토크학습 -' when unknown), not drawn at 100
"""
from __future__ import annotations

from dataclasses import dataclass
import json
import math
from typing import Any

try:
    from openpilot.selfdrive.controls.lib.steer_ratio import resolve_vehicle_model_steer_ratio
except Exception:  # pragma: no cover - standalone HUD tools without the openpilot tree
    resolve_vehicle_model_steer_ratio = None


def _finite(value: Any) -> float | None:
    try:
        parsed = float(value)
    except (TypeError, ValueError):
        return None
    return parsed if math.isfinite(parsed) else None


def live_parameters_usable(lp: Any | None) -> bool:
    """controls/lib/lateral_readiness.live_parameters_ready without the SubMaster checks."""
    if lp is None:
        return False
    try:
        if not (lp.valid and lp.sensorValid and lp.posenetValid):
            return False
        values = (float(lp.steerRatio), float(lp.stiffnessFactor), float(lp.angleOffsetDeg), float(lp.roll))
    except Exception:
        return False
    return all(math.isfinite(v) for v in values) and values[0] > 1.0 and values[1] > 0.0


def applied_steer_ratio(live_steer_ratio: Any, live_ok: bool, nominal_steer_ratio: Any,
                        steer_ratio_rate_param: Any, custom_sr_param: Any) -> float | None:
    """Steer ratio fed to the vehicle model. Params are the raw stored numbers
    (CustomSR in 0.1 units, SteerRatioRate in %); missing params read as 0 like Params.get_float."""
    if resolve_vehicle_model_steer_ratio is None:
        return None
    custom = _finite(custom_sr_param)
    custom = 0.0 if custom is None else custom
    rate = _finite(steer_ratio_rate_param)
    rate = 0.0 if rate is None else rate
    base = _finite(live_steer_ratio) if live_ok else _finite(nominal_steer_ratio)
    if base is None:
        if not custom * 0.1 > 1.0:
            return None
        base = 0.0
    return _finite(resolve_vehicle_model_steer_ratio(base, rate, custom))


def applied_steer_delay_s(steer_actuator_delay_param: Any, live_lateral_delay: Any) -> float | None:
    """Steer actuator delay in seconds (SteerActuatorDelay param in 0.01 s)."""
    raw = _finite(steer_actuator_delay_param)
    fixed = 0.0 if raw is None else raw * 0.01
    if fixed > 0.0:
        return fixed
    return _finite(live_lateral_delay)


def _fmt(value: Any, spec: str, unit: str = "") -> str:
    v = _finite(value)
    return "-" if v is None else f"{v:{spec}}{unit}"


def lat_values_text(steer_ratio: float | None, steer_delay_s: float | None) -> str:
    """HUD line 1: '조향비 12.90  지연설정 0.20초'."""
    return f"조향비 {_fmt(steer_ratio, '.2f')}  지연설정 {_fmt(steer_delay_s, '.2f', '초')}"


def _perc(value: Any) -> int | None:
    v = _finite(value)
    return None if v is None else int(round(min(max(v, 0.0), 100.0)))


def learned_delay(live_delay: Any | None) -> tuple[int | None, float | None]:
    """(calPerc %, learned lag s) of liveDelay: lateralDelayEstimate while learning (< 100 %), lateralDelay once done."""
    if live_delay is None:
        return None, None
    try:
        perc = _perc(live_delay.calPerc)
        value = live_delay.lateralDelay if perc == 100 else live_delay.lateralDelayEstimate
    except Exception:
        return None, None
    value = _finite(value)
    return perc, value if value is not None and value > 0.0 else None


def learned_torque(live_torque: Any | None) -> tuple[int | None, float | None, float | None]:
    """(calPerc %, latAccelFactor, friction) of liveTorqueParameters: Raw while learning (< 100 %), Filtered once done;
    None for both values while nothing is learned yet (calPerc 0 with raw 0)."""
    if live_torque is None:
        return None, None, None
    try:
        perc = _perc(live_torque.calPerc)
        if perc == 100:
            af, fr = live_torque.latAccelFactorFiltered, live_torque.frictionCoefficientFiltered
        else:
            af, fr = live_torque.latAccelFactorRaw, live_torque.frictionCoefficientRaw
    except Exception:
        return None, None, None
    af, fr = _finite(af), _finite(fr)
    if perc in (0, None) and not af and not fr:
        return perc, None, None
    return perc, af, fr


def _custom_on(custom: Any) -> bool | None:
    c = _finite(custom)
    return None if c is None else c > 0


def applied_torque(live_torque: Any | None, custom: Any = None, custom_laf: Any = None,
                   custom_fr: Any = None, switch: Any = None) -> tuple[int | None, float | None, float | None]:
    """(calPerc %, latAccelFactor, friction) for HUD line 3 = the values latcontrol_torque applies:
    LateralTorqueCustom > 0 -> LateralTorqueAccelFactor / LateralTorqueFriction x 0.001 (menu values, fixed: latcontrol_torque
    ignores liveTorqueParameters then, 보노보노 10-31 16:48 "돌려놔"),
    LateralTorqueCustom 0 -> liveTorqueParameters Filtered (controlsd update_live_torque_params; the CarParams values until
    torqued has learned). Raw is never shown. Values None ('-') when unknown (menu not read yet, no message)."""
    perc = None
    if live_torque is not None:
        try:
            perc = _perc(live_torque.calPerc)
        except Exception:
            perc = None
    on = _custom_on(custom)
    if on is None:
        return perc, None, None
    if on:
        af, fr = _finite(custom_laf), _finite(custom_fr)
        af = af * 0.001 if af is not None and af > 0.0 else None
        fr = fr * 0.001 if fr is not None and fr >= 0.0 else None
        if switch is not None and af is not None and fr is not None:
            af, fr = switch.apply(af, fr)
        return perc, af, fr
    if live_torque is None:
        return perc, None, None
    try:
        af, fr = _finite(live_torque.latAccelFactorFiltered), _finite(live_torque.frictionCoefficientFiltered)
    except Exception:
        return perc, None, None
    return perc, af if af is not None and af > 0.0 else None, fr if fr is not None and fr >= 0.0 else None


def learned_torque_filtered(live_torque: Any | None) -> tuple[float | None, float | None]:
    """(latAccelFactor, friction) torqued publishes now = liveTorqueParameters Filtered, whatever LateralTorqueCustom is;
    None ('-') without a message or for a non-finite / impossible value (latAccelFactor <= 0, friction < 0)."""
    if live_torque is None:
        return None, None
    try:
        af, fr = _finite(live_torque.latAccelFactorFiltered), _finite(live_torque.frictionCoefficientFiltered)
    except Exception:
        return None, None
    return af if af is not None and af > 0.0 else None, fr if fr is not None and fr >= 0.0 else None


def _web_units(value: Any) -> str:
    """Web menu units of LateralTorqueAccelFactor / LateralTorqueFriction: x 1000, round half up (0.1105 -> 111), '-' unknown."""
    v = _finite(value)
    return "-" if v is None else str(int(math.floor(v * 1000.0 + 0.5)))


def delay_learn_text(perc: int | None, delay_s: float | None) -> str:
    """(not drawn since 대감님 11/18 18:16: HUD line 2 slot stays empty) 지연학습 63% 0.24초."""
    return f"지연학습 {'-' if perc is None else f'{perc}%'}  {_fmt(delay_s, '.2f', '초')}"


def torque_learned_text(lat_accel_factor: float | None, friction: float | None) -> str:
    """HUD line 3: '학습 횡가속 2745  마찰 105' (learned_torque_filtered in web menu units)."""
    return f"학습 횡가속 {_web_units(lat_accel_factor)}  마찰 {_web_units(friction)}"


def torque_applied_text(lat_accel_factor: float | None, friction: float | None) -> str:
    """HUD line 4: '적용 횡가속 2500  마찰 130' (applied_torque in web menu units)."""
    return f"적용 횡가속 {_web_units(lat_accel_factor)}  마찰 {_web_units(friction)}"


def torque_learn_text(perc: int | None) -> str | None:
    """HUD line 5: '토크학습 61%' while torqued is still learning (calPerc < 100), '토크학습 -' when unknown, None (not drawn)
    at 100."""
    if perc is None:
        return "토크학습 -"
    return None if perc >= 100 else f"토크학습 {perc}%"


def learned_steer_ratio_text(steer_ratio: float | None, delay_s: float | None = None) -> str:
    """HUD line 5 (대감님 2026-11-11 17:44/18:32): '학습 조향비 13.42  학습지연 0.24초'
    = liveParameters.steerRatio + liveDelay lateralDelay (same value as line 2), -- unknown."""
    sr = "--" if steer_ratio is None else f"{steer_ratio:.2f}"
    dl = "--" if delay_s is None else f"{delay_s:.2f}초"
    return f"학습 조향비 {sr}  학습지연 {dl}"


def _web_centi(value: Any) -> str:
    """Web menu units of the P/I/F/D gains: x 100, round half up (1.035 -> 104), '-' unknown."""
    v = _finite(value)
    # +1e-9: 1.035 * 100 is 103.49999999999999 in binary floating point.
    return "-" if v is None else str(int(math.floor(v * 100.0 + 0.5 + 1e-9)))


def learned_pid_text(kp: float | None, ki: float | None) -> str:
    """2026-12-24 P·I·F·D learner line: '학습 Kp 100  학습 Ki 10' (web units x100, '-' unknown)."""
    return f"학습 Kp {_web_centi(kp)}  학습 Ki {_web_centi(ki)}"


def learned_df_text(kf: float | None, kd: float | None) -> str:
    """2026-12-24 P·I·F·D learner line: '학습 Kf 100  학습 Kd 0' (web units x100, '-' unknown)."""
    return f"학습 Kf {_web_centi(kf)}  학습 Kd {_web_centi(kd)}"


def _fixed2(value: Any) -> str | None:
    """Two decimals, round half up (0.995 -> '1.00', -0.08 -> '-0.08'), None unknown."""
    v = _finite(value)
    if v is None:
        return None
    scaled = int(math.floor(abs(v) * 100.0 + 0.5 + 1e-9))
    sign = "-" if v < 0.0 and scaled else ""
    return f"{sign}{scaled // 100}.{scaled % 100:02d}"


def learned_angle_stiffness_text(angle_offset_deg: float | None, stiffness_factor: float | None) -> str:
    """2026-12-24 learned handle zero point / tyre stiffness line:
    '학습 영점 0.12°  학습 강성 1.02' = liveParameters.angleOffsetAverageDeg (angleOffsetDeg when the average is
    missing) and liveParameters.stiffnessFactor (display only, '-' unknown)."""
    angle = _fixed2(angle_offset_deg)
    stiff = _fixed2(stiffness_factor)
    return f"학습 영점 {'-' if angle is None else angle + '°'}  학습 강성 {'-' if stiff is None else stiff}"


def _signed_cm(value: Any) -> str:
    """Signed whole cm, round half up, '+' right / '-' left (0.12 -> '+12', -0.08 -> '-8', 0 -> '0')."""
    v = _finite(value)
    if v is None:
        return "-"
    cm = v * 100.0
    sign = "+" if cm > 0.0 else "-" if cm < 0.0 else ""
    return f"{sign}{int(math.floor(abs(cm) + 0.5 + 1e-9))}"


def parse_kova_learned(raw: Any) -> tuple[float, float, float] | None:
    """KovaLaneCenteringLearned JSON (rust controlsd kova.rs / kova-control centering.rs) -> the three learned
    low-speed lane-centre shifts [m] at 7.5 / 15 / 25 km/h (record['s']); None when missing / malformed / non-finite."""
    if raw is None:
        return None
    try:
        if isinstance(raw, (bytes, bytearray)):
            raw = raw.decode("utf-8")
        record = json.loads(raw) if isinstance(raw, str) else raw
    except Exception:
        return None
    if not isinstance(record, dict):
        return None
    values = record.get("s")
    if not isinstance(values, (list, tuple)) or len(values) < 3:
        return None
    out = tuple(_finite(v) for v in values[:3])
    if any(v is None for v in out):
        return None
    return out


def learned_laneless_kova_text(laneless_centering: int | float | None,
                               kova_shifts: tuple[float, float, float] | None) -> str:
    """2026-12-24 learned laneless centring strength / Kova low-speed bias line:
    '학습 레인리스 80%  학습 코바 +12/+8/+5cm' = Params LanelessCenteringLearned [%] and the KovaLaneCenteringLearned
    shifts [m] at 7.5 / 15 / 25 km/h, cm with sign ('-' unknown)."""
    pct = _finite(laneless_centering)
    laneless = "-" if pct is None else f"{int(round(pct))}%"
    try:
        shifts = tuple(kova_shifts or ())
    except TypeError:
        shifts = ()
    if len(shifts) < 3 or any(_finite(v) is None for v in shifts[:3]):
        kova = "-"
    else:
        kova = "/".join(_signed_cm(v) for v in shifts[:3]) + "cm"
    return f"학습 레인리스 {laneless}  학습 코바 {kova}"


LANE_P_MIN = 0.6
LANE_STD_MAX = 0.2
LANE_W_MIN, LANE_W_MAX = 2.6, 4.4
LANE_TAU_S = 0.5


def lane_offset_m(model: Any | None) -> float | None:
    """Car offset from the lane centre at the car [m], + right; None while the inner lines are weak."""
    if model is None:
        return None
    try:
        lines = model.laneLines
        probs = model.laneLineProbs
        stds = model.laneLineStds
        if len(lines) < 4 or len(probs) < 4 or len(lines[1].y) == 0 or len(lines[2].y) == 0:
            return None
        p1, p2 = float(probs[1]), float(probs[2])
        s1, s2 = (float(stds[1]), float(stds[2])) if len(stds) >= 4 else (0.0, 0.0)
        y1, y2 = float(lines[1].y[0]), float(lines[2].y[0])
    except Exception:
        return None
    if not all(math.isfinite(v) for v in (p1, p2, s1, s2, y1, y2)):
        return None
    if min(p1, p2) < LANE_P_MIN or max(s1, s2) > LANE_STD_MAX or not LANE_W_MIN <= y2 - y1 <= LANE_W_MAX:
        return None
    return -(y1 + y2) / 2.0


class LaneOffsetFilter:
    """0.5 s low-pass of lane_offset_m; restarts after a weak / missing frame (shows '--' meanwhile)."""

    def __init__(self, tau_s: float = LANE_TAU_S):
        self.tau_s = tau_s
        self.value: float | None = None
        self.t: float | None = None

    def update(self, offset_m: float | None, now: float) -> float | None:
        if offset_m is None:
            self.value, self.t = None, None
            return None
        if self.value is None or self.t is None:
            self.value = offset_m
        else:
            dt = min(max(now - self.t, 0.0), 1.0)
            self.value += dt / (self.tau_s + dt) * (offset_m - self.value)
        self.t = now
        return self.value


CENTER_BAND_M = 0.02     # |offset| below -> '치우침 가운데' (보노보노 2026-10-25 23:52)
# car centre <-> inner line [m]; real 1c9 / 1ca clear lines 0.25..2.70 m (p0.1 0.76, p99.9 2.31): keeps them all, '--' for a
# line under the car centre or farther than one wide lane
GAP_MIN_M, GAP_MAX_M = 0.2, 3.5


def _line_ok(model: Any, i: int) -> float | None:
    """y [m, + right] of lane line i at the car when that line is clear (prob >= LANE_P_MIN, std <= LANE_STD_MAX)."""
    try:
        line = model.laneLines[i]
        p = float(model.laneLineProbs[i])
        stds = model.laneLineStds
        s = float(stds[i]) if len(stds) > i else 0.0
        y = float(line.y[0])
    except Exception:
        return None
    if not all(math.isfinite(v) for v in (p, s, y)) or p < LANE_P_MIN or s > LANE_STD_MAX:
        return None
    return y


def lane_gaps_m(model: Any | None) -> tuple[float | None, float | None]:
    """(left, right) distance [m] from the car centre (comma, y = 0) to the middle of the inner lane line at the car
    (-y1, y2; left + right = lane width); None per weak line or outside GAP_MIN_M..GAP_MAX_M."""
    if model is None:
        return None, None
    try:
        if len(model.laneLines) < 4 or len(model.laneLineProbs) < 4:
            return None, None
    except Exception:
        return None, None
    y1, y2 = _line_ok(model, 1), _line_ok(model, 2)
    left = None if y1 is None else -y1
    right = None if y2 is None else y2
    left = left if left is not None and GAP_MIN_M <= left <= GAP_MAX_M else None
    right = right if right is not None and GAP_MIN_M <= right <= GAP_MAX_M else None
    return left, right


def lane_offset_text(offset_m: float | None) -> str:
    """HUD line 4: '치우침 → 12cm' / '치우침 ← 8cm' (→ right / ← left, 보노보노 2026-10-26 20:37) / '치우침 가운데' (|offset| < CENTER_BAND_M) / '치우침 --' (lines weak).
    offset = car from the lane centre in modelV2 y (+ = right)."""
    if offset_m is None or not math.isfinite(offset_m):
        return "치우침 --"
    if abs(offset_m) < CENTER_BAND_M:
        return "치우침 가운데"
    return f"치우침 {'→' if offset_m > 0 else '←'} {int(round(abs(offset_m) * 100.0))}cm"


def lane_assist_text(lane_state: Any) -> str:
    """'보정 꺼짐' (K9LaneAssist 0) / '보정 대기' (on, not pushing) / '보정 켬' (pushing now) / '보정 --' (unknown)."""
    try:
        state = int(lane_state)
    except (TypeError, ValueError):
        return "보정 --"
    return {0: "보정 꺼짐", 1: "보정 대기", 2: "보정 켬", 3: "보정 켬"}.get(state, "보정 --")


def lane_gap_text(left_m: float | None, right_m: float | None) -> str:
    """HUD line 5: '좌 1.87m   우 1.63m' (car centre / comma <-> lane line); '--' for a weak / missing line."""
    f = lambda v: "--" if v is None or not math.isfinite(v) else f"{v:.2f}m"
    return f"좌 {f(left_m)}   우 {f(right_m)}"


def lane_values_text(offset_m: float | None, lane_state: Any = None, gap_left_m: float | None = None,
                     gap_right_m: float | None = None) -> str:
    """HUD lines 4 and 5 joined by ' / ' (manual / tests): '치우침 → 12cm / 좌 1.87m   우 1.63m'. Shown whatever
    K9LaneAssist is; lane_state (보정) is no longer shown on the external HUD (2026-10-26), the argument is kept for callers."""
    return f"{lane_offset_text(offset_m)} / {lane_gap_text(gap_left_m, gap_right_m)}"


# ---- 치우침 / 좌·우 steady on screen (대감님 11/13 05:12 "치우침 좌우 유지시켜라 존나깜빡이내") -----------------------------
# Display only, nothing here goes to control. The old path (lane_offset_m -> LaneOffsetFilter) shows '--' on every single weak
# frame and flips ← / 가운데 / → around 0 every frame. LaneTextHold sits after the same model fields:
#   - hysteresis on line quality: a shown value stays while prob >= HOLD_P_OFF / std <= HOLD_STD_OFF (on: LANE_P_MIN / LANE_STD_MAX)
#   - a short drop keeps the last value for HOLD_S, only then '--' (대기)
#   - 가운데 band with two edges (in < HOLD_CENTER_IN, out > HOLD_CENTER_OUT); ← <-> → only after the new side held HOLD_FLIP_S
#   - shown numbers change only by >= HOLD_STEP (cm / m) or after HOLD_REFRESH_S
HOLD_P_OFF, HOLD_STD_OFF = 0.45, 0.3
HOLD_S = 1.5
HOLD_CENTER_IN, HOLD_CENTER_OUT = 0.015, 0.035
HOLD_FLIP_S = 0.4
HOLD_OFFSET_STEP, HOLD_GAP_STEP, HOLD_REFRESH_S = 0.02, 0.03, 0.6


def _lines_at_car(model: Any | None, p_min: float, std_max: float) -> tuple[float | None, float | None]:
    """y [m, + right] of lane lines 1 / 2 at the car, None per line weaker than p_min / std_max."""
    out = []
    for i in (1, 2):
        try:
            p = float(model.laneLineProbs[i])
            stds = model.laneLineStds
            s = float(stds[i]) if len(stds) > i else 0.0
            y = float(model.laneLines[i].y[0])
        except Exception:
            out.append(None)
            continue
        out.append(y if all(math.isfinite(v) for v in (p, s, y)) and p >= p_min and s <= std_max else None)
    return out[0], out[1]


class _HeldNumber:
    def __init__(self, step: float):
        self.step = step
        self.lp = LaneOffsetFilter()
        self.shown: float | None = None
        self.shown_t = 0.0
        self.seen_t: float | None = None

    def update(self, value: float | None, now: float) -> float | None:
        if value is None:
            if self.seen_t is None or now - self.seen_t > HOLD_S or now < self.seen_t:
                self.lp.value = self.lp.t = None
                self.shown = self.seen_t = None
            return self.shown
        if self.seen_t is not None and (now - self.seen_t > HOLD_S or now < self.seen_t):
            self.lp.value = self.lp.t = None
            self.shown = None
        self.seen_t = now
        v = self.lp.update(value, now)
        if self.shown is None or abs(v - self.shown) >= self.step or now - self.shown_t >= HOLD_REFRESH_S:
            self.shown, self.shown_t = v, now
        return self.shown


class LaneTextHold:
    """(치우침 m + right, 좌 m, 우 m) for the HUD text rows, steady; None = 대기 / --."""

    def __init__(self):
        self.offset = _HeldNumber(HOLD_OFFSET_STEP)
        self.gaps = (_HeldNumber(HOLD_GAP_STEP), _HeldNumber(HOLD_GAP_STEP))
        self.side = 0           # shown side: -1 ←, 0 가운데, +1 →
        self.other_since: float | None = None

    def reset(self) -> None:
        self.__init__()

    def _offset_raw(self, model: Any | None) -> float | None:
        if model is None:
            return None
        shown = self.offset.shown is not None
        y1, y2 = _lines_at_car(model, HOLD_P_OFF if shown else LANE_P_MIN, HOLD_STD_OFF if shown else LANE_STD_MAX)
        if y1 is None or y2 is None or not LANE_W_MIN <= y2 - y1 <= LANE_W_MAX:
            return None
        return -(y1 + y2) / 2.0

    def _gap_raw(self, model: Any | None, i: int) -> float | None:
        if model is None:
            return None
        shown = self.gaps[i].shown is not None
        y = _lines_at_car(model, HOLD_P_OFF if shown else LANE_P_MIN, HOLD_STD_OFF if shown else LANE_STD_MAX)[i]
        g = None if y is None else (-y if i == 0 else y)
        return g if g is not None and GAP_MIN_M <= g <= GAP_MAX_M else None

    def update(self, model: Any | None, now: float) -> tuple[float | None, float | None, float | None]:
        off = self.offset.update(self._offset_raw(model), now)
        gl = self.gaps[0].update(self._gap_raw(model, 0), now)
        gr = self.gaps[1].update(self._gap_raw(model, 1), now)
        if off is None:
            self.side, self.other_since = 0, None
            return None, gl, gr
        a = abs(off)
        want = self.side
        if self.side == 0:
            if a > HOLD_CENTER_OUT:
                want = 1 if off > 0 else -1
        elif a < HOLD_CENTER_IN:
            want = 0
        elif (off > 0) != (self.side > 0):
            want = 1 if off > 0 else -1
        if want == self.side:
            self.other_since = None
        elif want == 0 or self.side == 0:
            self.side, self.other_since = want, None   # into / out of 가운데 at the band edges
        else:
            if self.other_since is None:
                self.other_since = now
            if now - self.other_since >= HOLD_FLIP_S:
                self.side, self.other_since = want, None
        if self.side == 0:
            return 0.0, gl, gr
        return self.side * max(a, CENTER_BAND_M), gl, gr


# ---- K9 3-panel HUD: steering torque bar + real-time torque-gain lateral acceleration (LAF) bar ---------------
# (준이님 2026-12-26 '토크·LAF 2줄 바' / 2026-12-29 '그래프가 반대잔아... 숫자가내려가야 토크가쌔지는건데' ·
#  '실시간 토크게인 횡가속으로 바꿔라') Display only: nothing here is read back by controls. Two rows (renderer
# _k9l_draw_torque_bars) at the middle scene bottom-left (below km/h, left of my K9):
#   row 1 steering torque: |actuatorsOutput.torqueOutputCan| / CustomSteerMax (0 = K9 default 409 CAN torque units)
#         0..74 % green, 75..97 % orange, 98..100 % fixed red (no blink)
#         a release from >= 75 % to < 5 % (even 1-2 frames) or an EPS steer fault blinks THIS row red for 4.0 s and
#         holds its text/bar at the value just before / at the pull-out for those 4 s (12-29 '4초간 수치고정 깜빡이')
#   row 2 real-time torque-gain lateral acceleration = the latAccelFactor the torque model divides by this frame
#         (ControlsState.lateralControlState.torqueState.effectiveLatAccelFactor: the applied LAF after the
#         K9HighTorqueNonlinearLaf ramp, or the applied LAF from applied_torque while the rust stack does not publish
#         it) - torque_gain_lat_accel_value(); shown as a rounded integer x1000 (e.g. '횡가속 2100'): 준이님 2026-12-26
#         '2500처럼 × 1000 정수로 표기'. Lower factor = stronger torque, so the bar is INVERTED: 1.50 (100 %) ..
#         3.50 (0 %) (준이님 12-29 '숫자가 내려갈수록 바가 커져야'). >= 2000 green, 1701..1999 orange, <= 1700 fixed
#         red (the 12-26 LAF thresholds); missing / invalid data blinks THIS row. 2026-12-29 ('에러풀림.순간풀림시
#         깜빡임넣어야지' · '4초간 수치고정 깜빡이'): an EPS steer fault (carState.steerFaultTemporary/Permanent) or a
#         high-torque sudden release (>= 75 % -> < 5 %) also blinks THIS row red for 4.0 s and holds its text/bar at
#         the value just before / at the pull-out (its own timer/phase anchor), same as row 1 - a wheel that snapped
#         free under load shows on both rows; a bigger release / new fault inside the 4 s refreshes the held value;
#         invalid data still blinks this row only (with '횡가속 --')
#         2026-12-30 (준이님 '전구간'): the applied effectiveLatAccelFactor stays at the base factor below 2.0 m/s², so
#         the number sat still on straights and gentle curves. Row 2 now reads the display-only full-range curve
#         first: torqueState.displayLatAccelFactor (@15, rust controlsd high_torque_laf::display_factor: base x
#         linear 1.0 -> 1.35 over 0..3.2 m/s², equal to the applied factor at 3.2 and above); an older comma build
#         without @15 gets the same curve computed here from effectiveLatAccelFactor + desiredLateralAccel
#         (k9_full_range_torque_gain_laf). The applied LAF from applied_torque stays the last fallback.
#   row 1 also blinks red for 4.0 s when carState.steerFaultTemporary / steerFaultPermanent is True (EPS fault flag;
#         route 00000331 seg 21 released/re-engaged 415 -> 0 -> 40 -> 415 within 0.05 s, too fast for a 10 Hz drop edge)
K9_STEER_TORQUE_MAX = 409.0        # K9 LKAS CAN torque full scale (torqueOutputCan 0..409); CustomSteerMax 0 = this
K9_TORQUE_ORANGE_PCT = 75.0        # 0 .. 74 green
K9_TORQUE_RED_PCT = 98.0           # 75 .. 97 orange, 98 .. 100 red
K9_TORQUE_RELEASE_PREV_PCT = 75.0  # high torque (>= 75 %) ...
K9_TORQUE_RELEASE_DROP_PCT = 5.0   # ... suddenly released (torque < 5 %) -> error blink
K9_TORQUE_ERROR_HOLD_S = 4.0       # 2026-12-29 준이님 '4초간 수치고정 깜빡이': red blink + frozen value 4 s
K9_LAF_BAR_MIN = 1500              # x1000 integer, bar FULL 100 % (lowest factor = strongest torque, 1.50)
K9_LAF_BAR_MAX = 3500              # x1000 integer, bar EMPTY 0 % (3.50; K9 real range ~1500..3500, default 2500)
K9_LAF_SCALE = 1000.0              # shown as a rounded integer x1000 (same web units as '적용 횡가속')
K9_LAF_ORANGE_INT = 2000           # >= 2000 green (recommended 2100, default 2500)
K9_LAF_RED_INT = 1700              # <= 1700 fixed red; 1701 .. 1999 orange
K9_LAF_ERROR_HOLD_S = 4.0          # 4 s blink + frozen value (error/release); invalid data blinks this row too
# 2026-12-30 '전구간' full-range display curve: the same constants as rust controlsd high_torque_laf.rs
# (START_ACCEL, FULL_ACCEL, MAX_SCALE) so the HUD-side fallback curve matches the rust displayLatAccelFactor.
K9_LAF_RAMP_START = 2.0            # m/s²: where the control K9HighTorqueNonlinearLaf ramp starts
K9_LAF_RAMP_FULL = 3.2             # m/s²: control ramp cap and full-range display curve cap
K9_LAF_RAMP_MAX = 1.35             # multiplier at FULL_ACCEL (web 2100 -> ~2835)
K9_BAR_BLINK_PERIOD_S = 0.4        # red on 0.2 s / off 0.2 s
K9_BAR_BLINK_ON_SECONDS = 0.2
K9_BAR_STALE_S = 1.0               # frame gap longer than this forgets the previous torque (no release over a gap)


@dataclass(frozen=True, slots=True)
class K9BarRow:
    """One row of the K9 torque / torque-gain lateral acceleration bar: number text, bar fill, colour level and its
    own blink."""
    valid: bool
    text: str
    fraction: float      # bar fill 0..1
    level: str           # "green" | "orange" | "red" | "dim" (no data)
    blink: bool          # this row's error blink is running (independent per row)
    blink_on: bool       # True on the red phase of the blink


def k9_torque_limit(custom_steer_max: Any = None) -> float:
    """K9 torque bar full scale: Params CustomSteerMax (CAN torque units) when set (> 0), else the K9 default 409."""
    v = _finite(custom_steer_max)
    return v if v is not None and v > 0.0 else K9_STEER_TORQUE_MAX


def k9_full_range_torque_gain_laf(effective_laf: Any = None, desired_lat_accel: Any = None) -> float | None:
    """Row 2 full-range display value [m/s²] computed on the HUD when the comma does not publish
    torqueState.displayLatAccelFactor yet (older rust build): undo the K9HighTorqueNonlinearLaf control ramp from
    effective_laf with desired_lat_accel to recover the base factor, then apply the full-range display curve.
    Display only; same formula as rust controlsd high_torque_laf::display_scale / display_factor."""
    eff = _finite(effective_laf)
    if eff is None or not (0.0 < eff < 10.0):
        return None
    d = _finite(desired_lat_accel)
    if d is None:
        return eff          # no desired accel published: keep the applied factor as is
    a = abs(d)
    t = min(1.0, max(0.0, (a - K9_LAF_RAMP_START) / (K9_LAF_RAMP_FULL - K9_LAF_RAMP_START)))
    base = eff / (1.0 + (K9_LAF_RAMP_MAX - 1.0) * (t * t * (3.0 - 2.0 * t)))
    return base * (1.0 + (K9_LAF_RAMP_MAX - 1.0) * min(1.0, a / K9_LAF_RAMP_FULL))


def torque_gain_lat_accel_value(display_laf: Any = None, effective_laf: Any = None, desired_laf: Any = None,
                                applied_laf: Any = None) -> float | None:
    """Row 2 value [m/s²]: the real-time torque-gain lateral acceleration factor (latAccelFactor) the torque
    controller is using, moving over the whole range (2026-12-30 '전구간').
    1) display_laf = controlsState.lateralControlState.torqueState.displayLatAccelFactor (rust controlsd full-range
       display curve, @15) wins when published;
    2) else effective_laf = torqueState.effectiveLatAccelFactor (the applied LAF after the K9HighTorqueNonlinearLaf
       ramp) with desired_laf = torqueState.desiredLateralAccel gives the same full-range curve on the HUD
       (k9_full_range_torque_gain_laf; the plain effective factor when desired is absent);
    3) else the applied LAF from applied_torque (menu LateralTorqueAccelFactor under LateralTorqueCustom, else
       liveTorqueParameters.latAccelFactorFiltered).
    None = no usable factor (the row blinks). Display only."""
    for value in (display_laf,):
        v = _finite(value)
        if v is not None and 0.0 < v < 10.0:   # a factor of 0 / negative / absurd is no data (K9 runs ~1.5..3.5)
            return v
    full = k9_full_range_torque_gain_laf(effective_laf, desired_laf)
    if full is not None:
        return full
    v = _finite(applied_laf)
    if v is not None and 0.0 < v < 10.0:
        return v
    return None


@dataclass(frozen=True, slots=True)
class _HeldRow:
    """Row value held on screen while an error blink runs: text / bar / colour of the value just before (or at) the
    pull-out, plus its magnitude for the 'a bigger release refreshes the held value' rule."""
    text: str
    fraction: float
    level: str
    magnitude: float


class TorqueBarWatch:
    """K9 torque / torque-gain lateral acceleration (LAF) bar rows and their error blink timers (display only, one
    per renderer).

    2026-12-29 (준이님 '에러풀림.순간풀림시 깜빡임넣어야지' · '4초간 수치고정 깜빡이'): an EPS steer fault
    (carState.steerFaultTemporary / steerFaultPermanent) or a high-torque release (>= 75 % -> < 5 %) blinks BOTH rows
    red for 4.0 s and HOLDS each row's text and bar at the value just before / at the pull-out for those 4 s (never
    flipping to 0 or '--' meanwhile); a bigger release or a new fault inside the 4 s refreshes the held value and
    restarts the 4 s. Invalid LAF data still blinks that row with '횡가속 --' (and never the torque row)."""

    def __init__(self, hold_s: float = K9_TORQUE_ERROR_HOLD_S, lat_hold_s: float = K9_LAF_ERROR_HOLD_S,
                 period_s: float = K9_BAR_BLINK_PERIOD_S, on_s: float = K9_BAR_BLINK_ON_SECONDS,
                 stale_s: float = K9_BAR_STALE_S) -> None:
        self.hold_s, self.lat_hold_s = hold_s, lat_hold_s
        self.period_s, self.on_s, self.stale_s = period_s, on_s, stale_s
        self.reset()

    def reset(self) -> None:
        self.prev_torque_pct: float | None = None
        self.prev_steer_fault: bool = False
        self.last_t: float | None = None
        self.torque_err_started: float | None = None
        self.torque_err_until: float = float("-inf")
        self.laf_err_started: float | None = None
        self.laf_err_until: float = float("-inf")
        self.torque_hold: _HeldRow | None = None     # row 1 value frozen while its error blink runs
        self.laf_hold: _HeldRow | None = None        # row 2 value frozen while its error blink runs
        self.last_torque_row: _HeldRow | None = None  # last valid live row 1 (the pre-drop value on a release edge)
        self.last_laf_row: _HeldRow | None = None     # last valid live row 2

    def _phase_on(self, now: float, started: float | None) -> bool:
        if started is None:
            return False
        return max(0.0, now - started) % self.period_s < self.on_s

    def update(self, now: float, torque: Any = None, torque_kind: Any = None, torque_limit: Any = None,
               lat_accel_factor: Any = None, steer_fault: Any = False) -> tuple[K9BarRow, K9BarRow]:
        """(torque row, torque-gain lateral acceleration (LAF) row) for one rendered frame at `now` (monotonic seconds).
        lat_accel_factor: the real-time torque-gain latAccelFactor [m/s²] (cluster_lat_values.torque_gain_lat_accel_value).
        steer_fault: carState.steerFaultTemporary / steerFaultPermanent (EPS fault) - True (rising edge, and kept alive
        while held) starts the 4.0 s red blink + frozen value of BOTH rows, even when the torqueOutputCan release edge
        falls between two HUD frames; a release edge (>= 75 % -> < 5 %) does the same."""
        if self.last_t is not None and (now < self.last_t or now - self.last_t > self.stale_s):
            self.prev_torque_pct = None   # not a consecutive frame: never a release edge across the gap
        self.last_t = now
        torque_row, error_trigger = self._torque_row(now, torque, torque_kind, torque_limit, steer_fault)
        return torque_row, self._laf_row(now, lat_accel_factor, error_trigger)

    def _torque_row(self, now: float, torque: Any, kind: Any, limit: Any,
                    steer_fault: Any = False) -> tuple[K9BarRow, bool]:
        """(torque row, True when an EPS fault or a high-torque release edge fired this frame = blink + freeze both
        rows). While the 4 s blink runs the row shows the held snapshot (the value before / at the pull-out), never
        the dropped 0 / '--' value."""
        lim = k9_torque_limit(limit)
        raw = _finite(torque)
        # only the torque-control CAN torque (torqueOutputCan; 999 is the sentinel cluster_live rejects)
        live_ok = str(kind or "") == "torque" and raw is not None and abs(raw) <= 999.0
        live_row: _HeldRow | None = None
        pct: float | None = None
        if live_ok:
            mag = abs(raw)
            pct = min(100.0, max(0.0, mag / lim * 100.0))
            pct_int = int(math.floor(pct + 0.5))
            level = "red" if pct_int >= K9_TORQUE_RED_PCT else "orange" if pct_int >= K9_TORQUE_ORANGE_PCT else "green"
            text = f"토크 {int(math.floor(mag + 0.5))}/{int(math.floor(lim + 0.5))} · {pct_int}%"
            live_row = _HeldRow(text, pct / 100.0, level, mag)
        prev_pct = self.prev_torque_pct
        release_edge = (live_ok and prev_pct is not None and prev_pct >= K9_TORQUE_RELEASE_PREV_PCT
                        and pct < K9_TORQUE_RELEASE_DROP_PCT)
        fault = bool(steer_fault)
        fault_trigger = fault and (not self.prev_steer_fault or now >= self.torque_err_until)
        self.prev_steer_fault = fault
        self.prev_torque_pct = pct if live_ok else None
        trigger = release_edge or fault_trigger
        if trigger:
            # value frozen for the 4 s: the high-torque value right before the drop; on a fault with a usable current
            # torque, the value at the fault; never the dropped 0 / '--' itself.
            if release_edge:
                snap = self.last_torque_row
            else:
                snap = live_row if live_ok and pct >= K9_TORQUE_RELEASE_DROP_PCT else (self.last_torque_row or live_row)
            active = now < self.torque_err_until
            if snap is not None and (not active or self.torque_hold is None or fault_trigger
                                     or snap.magnitude >= self.torque_hold.magnitude):
                self.torque_hold = snap   # bigger release / new fault inside the 4 s refreshes the held value
            self.torque_err_started = now
            self.torque_err_until = now + self.hold_s
        if live_row is not None and pct >= K9_TORQUE_RELEASE_DROP_PCT:
            self.last_torque_row = live_row   # the last normal/high torque, never a dropped 0 % frame
        if now < self.torque_err_until and self.torque_hold is not None:
            f = self.torque_hold
            return (K9BarRow(True, f.text, f.fraction, f.level, True, self._phase_on(now, self.torque_err_started)),
                    trigger)
        if live_row is None:
            blink = now < self.torque_err_until
            return (K9BarRow(False, "토크 --", 0.0, "dim", blink, blink and self._phase_on(now, self.torque_err_started)),
                    trigger)
        blink = now < self.torque_err_until
        return (K9BarRow(True, live_row.text, live_row.fraction, live_row.level, blink,
                         blink and self._phase_on(now, self.torque_err_started)), trigger)

    @staticmethod
    def _laf_snapshot(lat_accel_factor: Any) -> _HeldRow | None:
        """Row 2 snapshot: latAccelFactor x1000 integer; the bar is inverted (lower factor = stronger torque =
        fuller bar); the shown integer drives both the colour and the bar."""
        v = _finite(lat_accel_factor)
        if v is None or not (0.0 < v < 10.0):
            return None
        scaled = int(math.floor(v * K9_LAF_SCALE + 0.5 + 1e-9))
        level = "red" if scaled <= K9_LAF_RED_INT else "orange" if scaled < K9_LAF_ORANGE_INT else "green"
        span = float(K9_LAF_BAR_MAX - K9_LAF_BAR_MIN)
        fraction = min(1.0, max(0.0, (K9_LAF_BAR_MAX - scaled) / span))   # inverted: 1500 -> 1.0, 3500 -> 0.0
        return _HeldRow(f"횡가속 {scaled}", fraction, level, v)

    def _laf_row(self, now: float, lat_accel_factor: Any, error_trigger: bool = False) -> K9BarRow:
        """K9 torque-gain lateral acceleration row. error_trigger (EPS steer fault / high-torque release edge from
        row 1) starts this row's own 4.0 s red blink and holds its text/bar at the value before / at the pull-out; a
        new trigger inside the 4 s refreshes it. Invalid data blinks this row too (and never the torque row)."""
        live = self._laf_snapshot(lat_accel_factor)
        if error_trigger:
            snap = live if live is not None else (self.last_laf_row or self.laf_hold)
            if snap is not None:
                self.laf_hold = snap
            self.laf_err_started = now
            self.laf_err_until = now + self.lat_hold_s
        if live is not None:
            self.last_laf_row = live
        if now < self.laf_err_until and self.laf_hold is not None:
            f = self.laf_hold
            return K9BarRow(True, f.text, f.fraction, f.level, True, self._phase_on(now, self.laf_err_started))
        if live is None:
            if now >= self.laf_err_until:
                self.laf_err_started = now
            self.laf_err_until = now + self.lat_hold_s
            self.laf_hold = None
            return K9BarRow(False, "횡가속 --", 0.0, "dim", True, self._phase_on(now, self.laf_err_started))
        blink = now < self.laf_err_until
        return K9BarRow(True, live.text, live.fraction, live.level, blink,
                        blink and self._phase_on(now, self.laf_err_started))
