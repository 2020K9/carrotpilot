"""K9 D HUD NOO / ATC badges (대감님 12/02 07:26 B안, 07:30 "켜져 있을 때가 아니고 작동되고 있을 때 색이 변해야지").

Green only while the function is acting right now; a menu that is merely on stays grey. Display only.
- NOO: a Jetson model is the running model now (jetlink model status active and fresh; N16 Nav with nav_map and
  Springbok 1.0 without it both count - 12/20 "aoo.atc불도 포함시켜"), its route inputs are live
  (navInstructionCarrot alive+valid, navRoute valid with coordinates) and openpilot is steering (carControl.latActive).
- ATC: AutoTurnControl is acting: carrotMan.atcType is a turn / fork / lane-change type (not "none", "... prepare",
  "... canceled", "straight") while carControl.latActive, or carrotMan.desiredSource is "atc"/"atc2" (the ATC speed
  is the speed carrot applies) below the set speed while carControl.enabled. carrot_serv already forces atcType
  "none" / the ATC speed to 250 when the AutoTurnControl menu disables that part, so the menu value is not read here.
"""
import math
import time

NAV_MODEL_STATUS_MAX_AGE_S = 2.5   # same lease as navigation.jetlink_demand.jetlink_map_demand
ATC_STEER_TYPES = ("turn left", "turn right", "atc left", "atc right", "fork left", "fork right")
ATC_SPEED_SOURCES = ("atc", "atc2")
ATC_NO_LIMIT_KPH = 250             # carrot_serv atc_desired when ATC does not limit the speed

BADGE_W, BADGE_H, BADGE_R = 120.0, 46.0, 8.0
BADGE_SPOTS = ((32.0, 418.0), (164.0, 418.0))   # 1920x480 screen px, left info column bottom (B안)
BADGE_ON_FILL = (40, 190, 90, 255)
BADGE_ON_TEXT = (255, 255, 255, 255)
BADGE_OFF_EDGE = (130, 130, 130, 255)
BADGE_OFF_TEXT = (150, 150, 150, 255)
BADGE_TEXT_SIZE = 32.0


def nav_model_running(status, now=None) -> bool:
    """jetlink model status dict (/dev/shm/carrot-jetlink-model.json): a Jetson model is running now.

    The badge shows that a model runs, not which model it is: Springbok 1.0 (no nav_map input, nav_model=false)
    counts as well as N16 Nav. Only a fresh active report is running.
    """
    if not isinstance(status, dict):
        return False
    updated = status.get("updated")
    now = time.monotonic() if now is None else now
    return (status.get("active") is True
            and type(updated) in (int, float) and math.isfinite(updated)
            and 0.0 <= now - updated < NAV_MODEL_STATUS_MAX_AGE_S)


def noo_active(nav_model_on: bool, nav_instruction_live: bool, nav_route_live: bool, lat_active: bool) -> bool:
    return bool(nav_model_on and nav_instruction_live and nav_route_live and lat_active)


def atc_active(atc_type, desired_source, desired_speed, cruise_kph, lat_active: bool, enabled: bool) -> bool:
    kind = str(atc_type or "").strip()
    steering = kind in ATC_STEER_TYPES and bool(lat_active)
    try:
        speed = float(desired_speed)
    except (TypeError, ValueError):
        speed = float("nan")
    try:
        cruise = float(cruise_kph) if cruise_kph is not None else None
    except (TypeError, ValueError):
        cruise = None
    limiting = (str(desired_source or "").strip() in ATC_SPEED_SOURCES and math.isfinite(speed)
                and 0.0 < speed < ATC_NO_LIMIT_KPH and (cruise is None or cruise <= 0.0 or speed < cruise))
    return steering or (limiting and bool(enabled))
