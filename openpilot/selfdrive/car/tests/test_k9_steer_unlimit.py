"""K9SteerUnlimit (실험중, 대감님 12/02 13:13·13:36): 0이면 지금과 같고, 1이면 값이 판다 실험 한도(768·10·rt 300) 안인지.

모델 시험: 실제 CarController·CarSpecificEvents를 돌려 값만 봄(차량 동작은 미검증).
"""
import re
from pathlib import Path

from opendbc.can import CANParser
from opendbc.car import Bus, DT_CTRL, structs
from opendbc.car.hyundai import carcontroller
from opendbc.car.hyundai.k9_steer_unlimit import (K9_FAULT_REPEAT_LIMIT, K9_UNLIMIT_DELTA_DOWN, K9_UNLIMIT_DELTA_UP,
                                                  K9_UNLIMIT_STEER_MAX, K9FaultRecovery, k9_steer_unlimit_applies)
from opendbc.car.hyundai.values import HyundaiFlags
from openpilot.selfdrive.car import car_specific
from openpilot.selfdrive.car.tests.test_k9_stop_soft_brake_removed import BASE_PARAMS, MemoryParams, make_cp, make_ci_state
from openpilot.selfdrive.controls.lib import drive_helpers

ROOT = Path(__file__).resolve().parents[4]
SAFETY_H = ROOT / "opendbc_repo/opendbc/safety/safety/safety_hyundai.h"
EventName = car_specific.EventName


def panda_limits():
  src = SAFETY_H.read_text()
  blk = src[src.index("#define HYUNDAI_K9_UNLIMIT_LIMITS"):]
  blk = blk[:blk.index("}")]
  def f(name):
    return int(re.search(r"\." + name + r" = (\d+)", blk).group(1))
  return f("max_steer"), f("max_rate_up"), f("max_rate_down"), f("max_rt_delta"), f("max_rt_interval")


def test_constants_are_the_panda_maximum():
  steer, up, down, rt, rt_us = panda_limits()
  ticks = round(rt_us * 1e-6 / DT_CTRL)
  assert K9_UNLIMIT_STEER_MAX == steer == 768
  assert K9_UNLIMIT_DELTA_UP == up == 10 and K9_UNLIMIT_DELTA_UP * (ticks + 1) <= rt
  assert K9_UNLIMIT_DELTA_DOWN == down == 10


def test_applies_only_to_legacy_torque():
  from types import SimpleNamespace
  assert k9_steer_unlimit_applies(make_cp())
  base = int(make_cp().flags)
  for flag in (HyundaiFlags.CANFD, HyundaiFlags.ANGLE_CONTROL, HyundaiFlags.ALT_LIMITS_2):
    assert not k9_steer_unlimit_applies(SimpleNamespace(brand="hyundai", flags=base | int(flag)))
  assert not k9_steer_unlimit_applies(SimpleNamespace(brand="kia_other", flags=base))


class LatRig:
  def __init__(self, monkeypatch, **values):
    self.params = MemoryParams({**BASE_PARAMS, **values})
    monkeypatch.setattr(carcontroller, "Params", lambda *a, **k: self.params)
    self.cc = carcontroller.CarController({Bus.pt: "hyundai_kia_generic"}, make_cp())
    self.parser = CANParser("hyundai_kia_generic", [("LKAS11", 0)], 0)
    self.lkas11 = dict(self.parser.vl["LKAS11"])
    self.frame = 0

  def step(self, torque, angle=0.0, lat=True, enabled=True, v=20.0):
    cc = structs.CarControl(enabled=enabled, latActive=lat)
    cc.actuators.torque = torque
    cs = make_ci_state()
    cs.lkas11 = dict(self.lkas11)
    cs.out = structs.CarState(vEgo=v, vEgoRaw=v, canValid=True, steeringAngleDeg=angle)
    _, sends = self.cc.update(cc.as_reader(), cs, self.frame * 10_000_000)
    self.frame += 1
    lk = [m for m in sends if m[0] == 832]
    req = None
    if lk:
      self.parser.update([self.frame * 10_000_000, lk])
      req = int(self.parser.vl["LKAS11"]["CF_Lkas_ActToi"])
    return self.cc.apply_torque_last, req, sorted((a, bytes(d), b) for a, d, b in sends)


def run(rig, n=800, enabled=True):
  out = []
  for i in range(n):
    torque = 1.0 if (i // 200) % 2 == 0 else -1.0
    out.append(rig.step(torque, angle=95.0 if 250 < i < 500 else 10.0, enabled=enabled))
  return out


def test_menu0_same_as_without_param(monkeypatch):
  a = run(LatRig(monkeypatch))
  b = run(LatRig(monkeypatch, K9SteerUnlimit=0))
  assert a == b
  torques = [t for t, _, _ in a]
  assert max(map(abs, torques)) == 409
  assert any(r == 0 for _, r, _ in a)  # 85° 끊김 그대로


def test_menu1_no_cruise_condition(monkeypatch):
  # 크루즈 조건 없음(대감님 14:17): 항시 조향만(크루즈 꺼짐)일 때도 768까지
  a = run(LatRig(monkeypatch, K9SteerUnlimit=1), enabled=False)
  b = run(LatRig(monkeypatch, K9SteerUnlimit=1), enabled=True)
  assert [(t, r) for t, r, _ in a] == [(t, r) for t, r, _ in b]  # steering same (SCC sends differ by enabled)
  assert max(abs(t) for t, _, _ in a) == 768


def test_menu1_low_speed_zero_torque(monkeypatch):
  # 판다는 2 km/h 미만 토크를 막음 -> openpilot은 2.5 km/h 미만 토크 0, 빨라지면 0부터 올림
  rig = LatRig(monkeypatch, K9SteerUnlimit=1)
  for _ in range(50):
    rig.step(1.0)
  assert rig.cc.apply_torque_last == 500
  assert rig.step(1.0, v=2.4 / 3.6)[0] == 0
  assert rig.step(1.0, v=2.6 / 3.6)[0] == K9_UNLIMIT_DELTA_UP
  rig0 = LatRig(monkeypatch, K9SteerUnlimit=0)
  assert rig0.step(1.0, v=1.0 / 3.6)[0] != 0  # 메뉴 0은 그대로


def test_menu1_within_panda_limits(monkeypatch):
  steer, up, down, rt, rt_us = panda_limits()
  ticks = round(rt_us * 1e-6 / DT_CTRL)
  rig = LatRig(monkeypatch, K9SteerUnlimit=1)
  out = run(rig)
  torques = [0] + [t for t, _, _ in out]
  assert max(map(abs, torques)) == steer
  for a, b in zip(torques, torques[1:], strict=False):
    if abs(b) > abs(a) and (a >= 0) == (b >= 0):
      assert abs(b) - abs(a) <= K9_UNLIMIT_DELTA_UP <= up
    else:
      assert abs(b - a) <= max(K9_UNLIMIT_DELTA_DOWN, K9_UNLIMIT_DELTA_UP) <= down
  # 판다 rt: 0.25초마다 기준을 다시 잡고, 그 사이 기준에서 0에서 먼 쪽으로 300 넘게 가면 거절
  for start in range(0, len(torques) - ticks, ticks):
    base = torques[start]
    for t in torques[start:start + ticks + 1]:
      assert min(base, 0) - rt <= t <= max(base, 0) + rt
  reqs = [r for _, r, _ in out if r is not None]
  assert reqs and all(r == 1 for r in reqs)  # 85° 넘어도 안 끊음


def test_menu1_restarts_from_zero_after_fault(monkeypatch):
  rig = LatRig(monkeypatch, K9SteerUnlimit=1)
  for _ in range(200):
    rig.step(1.0)
  assert rig.cc.apply_torque_last == 768
  rig.step(1.0, lat=False)  # controlsd: 일시 고장 동안 latActive 꺼짐
  assert rig.cc.apply_torque_last == 0
  assert rig.step(1.0)[0] == K9_UNLIMIT_DELTA_UP


def test_menu_off_again_restores(monkeypatch):
  rig = LatRig(monkeypatch, K9SteerUnlimit=1)
  rig.step(0.0)
  assert rig.cc.params.STEER_MAX == 768
  rig.params.values["K9SteerUnlimit"] = 0
  for _ in range(50):
    rig.step(0.0)
  assert (rig.cc.params.STEER_MAX, rig.cc.steerDeltaUp, rig.cc.steerDeltaDown) == (409, 3, 7)


def test_fault_recovery_repeat_limit():
  r = K9FaultRecovery(DT_CTRL)
  res = []
  for _ in range(K9_FAULT_REPEAT_LIMIT + 1):
    res.append(r.update(True))
    for _ in range(30):
      r.update(True)
    for _ in range(20):
      r.update(False)
  assert res == [True] * K9_FAULT_REPEAT_LIMIT + [False]  # 2초에 3번까지 복구, 4번째부터 기존대로
  for _ in range(int(2.0 / DT_CTRL)):
    r.update(False)
  assert r.update(True)  # 2초 지나면 다시 복구


class FakeCS:
  pass


def make_events(monkeypatch, value):
  params = MemoryParams({"K9SteerUnlimit": value})
  monkeypatch.setattr(car_specific, "Params", lambda *a, **k: params)
  return car_specific.CarSpecificEvents(make_cp())


def fault_events(ev, n=5):
  names = set()
  prev = structs.CarState(vEgo=20.0, gearShifter=structs.CarState.GearShifter.drive)
  for _ in range(n):
    cs = structs.CarState(vEgo=20.0, steerFaultTemporary=True, gearShifter=structs.CarState.GearShifter.drive)
    events = ev.update(cs, prev, structs.CarControl())
    names |= set(events.names)
    prev = cs
  return names


def test_events_menu1_keeps_engagement(monkeypatch):
  ev0 = make_events(monkeypatch, 0)
  ev0.steering_unpressed = 1000
  ev0.silent_steer_warning = 0
  n0 = fault_events(ev0)
  assert EventName.steerTempUnavailable in n0
  ev1 = make_events(monkeypatch, 1)
  ev1.steering_unpressed = 1000
  ev1.silent_steer_warning = 0
  n1 = fault_events(ev1)
  assert EventName.steerTempUnavailable not in n1 and EventName.steerTempUnavailableSilent in n1


def test_lat_limit_up_follows_unlimit():
  assert drive_helpers.read_lat_limit_up(MemoryParams({"K9SteerUnlimit": 1}))
  assert not drive_helpers.read_lat_limit_up(MemoryParams({"K9SteerUnlimit": 0}))
