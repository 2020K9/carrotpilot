"""K9SteerUnlimit (실험중, 대감님 12/02 13:13·13:36): 옛 CAN 현대 토크 조향의 조향 제한을 풀고,
MDPS 일시 고장·끊김이 나도 개입을 끊지 않고 토크 0부터 다시 올림.

0 / 읽기 실패 = 지금 그대로(판다도 안전 플래그를 안 받아 그대로).
1 = openpilot 최대 768·틱당 올림 10·내림 10, 85° 요청 끊기 안 함, K9LatLimitUp 넓은 한도(크루즈 조건 없음,
    2.5 km/h 미만 토크 0). 판다는 HyundaiSafetyFlags.K9_STEER_UNLIMIT(다음 시동부터)로 크루즈·controls_allowed 조건 없이
    바퀴 속도 2 km/h 이상만 토크 허용, 운전자 손힘 우선·최대 768·틱당 10/10·0.25초 300을 어기면 그 프레임을 막음.
"""
from collections import deque

from opendbc.car.hyundai.values import HyundaiFlags, HyundaiSafetyFlags

K9_STEER_UNLIMIT_PARAM = "K9SteerUnlimit"

# 판다 safety_hyundai.h HYUNDAI_K9_UNLIMIT_LIMITS 와 같아야 함
K9_UNLIMIT_STEER_MAX = 768
K9_UNLIMIT_DELTA_UP = 10
K9_UNLIMIT_DELTA_DOWN = 10
K9_UNLIMIT_SAFETY_FLAG = HyundaiSafetyFlags.K9_STEER_UNLIMIT
K9_UNLIMIT_PANDA_MIN_SPEED_KPH = 2.0  # 판다: 바퀴 속도(0x386 FL·RR 평균) 이 아래면 토크 0만
K9_UNLIMIT_MIN_SPEED_OP = 2.5 / 3.6  # openpilot: 판다 문턱보다 0.5 km/h 위에서 토크 0

# 고장 복구 반복 한도: 2초 안에 일시 고장이 3번 넘게(4번째) 새로 생기면 그 고장은 기존대로(경고·soft disable)
K9_FAULT_REPEAT_WINDOW_S = 2.0
K9_FAULT_REPEAT_LIMIT = 3


def _limited_flags(flags: int) -> bool:
  return bool((flags & HyundaiFlags.CANFD) or (flags & HyundaiFlags.ANGLE_CONTROL) or (flags & HyundaiFlags.ALT_LIMITS_2))


def k9_steer_unlimit_applies(CP) -> bool:
  """옛 CAN 현대 토크 조향만(CAN-FD·각도 조향·ALT_LIMITS_2 제외)."""
  return getattr(CP, "brand", None) == "hyundai" and not _limited_flags(getattr(CP, "flags", 0))


def read_k9_steer_unlimit(params) -> bool:
  try:
    return params.get_int(K9_STEER_UNLIMIT_PARAM) == 1
  except Exception:
    return False


def k9_steer_unlimit_safety_param(flags: int, safety_param: int, menu_on: bool) -> int:
  """판다 안전 param에 실험 플래그를 넣을지. 페달 인터셉터(정확한 param 대조)는 건드리지 않음."""
  if not menu_on or _limited_flags(flags) or (safety_param & HyundaiSafetyFlags.PEDAL_INTERCEPTOR):
    return safety_param
  return safety_param | K9_UNLIMIT_SAFETY_FLAG.value


class K9FaultRecovery:
  """일시 고장이 새로 생긴 프레임을 2초 창에 셈. update()가 True면 개입 유지(경고만), False면 기존대로."""
  def __init__(self, dt: float):
    self.window = int(round(K9_FAULT_REPEAT_WINDOW_S / dt))
    self.frame = 0
    self.onsets: deque = deque()
    self.fault_prev = False
    self.blocked = False  # 이번 고장은 반복 한도를 넘어 기존대로

  def update(self, fault: bool) -> bool:
    self.frame += 1
    while self.onsets and self.frame - self.onsets[0] >= self.window:
      self.onsets.popleft()
    if fault and not self.fault_prev:
      self.onsets.append(self.frame)
      self.blocked = len(self.onsets) > K9_FAULT_REPEAT_LIMIT
    self.fault_prev = fault
    return fault and not self.blocked
