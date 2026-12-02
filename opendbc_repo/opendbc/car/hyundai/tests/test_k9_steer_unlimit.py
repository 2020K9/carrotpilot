"""K9SteerUnlimit 메뉴 0/1 값 확인 (대감님 12/02 13:13·13:36)."""
from opendbc.car.hyundai.k9_steer_unlimit import (K9_FAULT_REPEAT_LIMIT, K9_UNLIMIT_DELTA_DOWN, K9_UNLIMIT_DELTA_UP,
                                                  K9_UNLIMIT_STEER_MAX, K9FaultRecovery, k9_steer_unlimit_safety_param,
                                                  read_k9_steer_unlimit)
from opendbc.car.hyundai.values import HyundaiFlags, HyundaiSafetyFlags

DT = 0.01


class _Params:
  def __init__(self, value):
    self.value = value

  def get_int(self, key):
    if isinstance(self.value, Exception):
      raise self.value
    return self.value


def test_menu_values():
  assert K9_UNLIMIT_STEER_MAX == 768
  assert K9_UNLIMIT_DELTA_UP == 10
  assert K9_UNLIMIT_DELTA_DOWN == 10
  assert HyundaiSafetyFlags.K9_STEER_UNLIMIT == 1024
  assert read_k9_steer_unlimit(_Params(1))
  assert not read_k9_steer_unlimit(_Params(0))
  assert not read_k9_steer_unlimit(_Params(RuntimeError("no param")))


def test_rate_fits_panda_rt():
  # 0.25 s (26 frames with jitter) at 10/frame must stay under panda max_rt_delta 300
  assert K9_UNLIMIT_DELTA_UP * 26 <= 300
  assert K9_UNLIMIT_STEER_MAX <= 1023  # LKAS11 CR_Lkas_StrToqReq 11 bit, offset 1024


def test_safety_param():
  base = HyundaiSafetyFlags.CAMERA_SCC.value
  assert k9_steer_unlimit_safety_param(0, base, False) == base
  assert k9_steer_unlimit_safety_param(0, base, True) == base | 1024
  assert k9_steer_unlimit_safety_param(HyundaiFlags.CANFD.value, base, True) == base
  assert k9_steer_unlimit_safety_param(HyundaiFlags.ALT_LIMITS_2.value, base, True) == base
  pedal = (HyundaiSafetyFlags.LONG | HyundaiSafetyFlags.PEDAL_INTERCEPTOR).value
  assert k9_steer_unlimit_safety_param(0, pedal, True) == pedal


def _run(rec, pattern):
  return [rec.update(f) for f in pattern]


def test_fault_recovery_up_to_three_in_two_seconds():
  rec = K9FaultRecovery(DT)
  out = []
  for _ in range(K9_FAULT_REPEAT_LIMIT):
    out += _run(rec, [True] * 5 + [False] * 20)
  assert all(o for o, f in zip(out, ([True] * 5 + [False] * 20) * 3, strict=True) if f)


def test_fault_recovery_fourth_in_two_seconds_is_existing_behaviour():
  rec = K9FaultRecovery(DT)
  for _ in range(K9_FAULT_REPEAT_LIMIT):
    _run(rec, [True] * 5 + [False] * 20)
  assert not any(_run(rec, [True] * 5))


def test_fault_recovery_window_resets():
  rec = K9FaultRecovery(DT)
  for _ in range(K9_FAULT_REPEAT_LIMIT):
    _run(rec, [True] * 5 + [False] * 20)
  _run(rec, [False] * int(2.0 / DT))
  assert all(_run(rec, [True] * 5))
