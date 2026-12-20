"""NOO / ATC badges on the K9 D HUD (대감님 12/02 07:26 B안, 07:30 "켜져 있을 때가 아니고 작동되고 있을 때 색이 변해야지").

Green fill + white text only while acting; a menu that is only switched on stays grey. Three cases each:
acting / menu on but not acting / off. GL checks (xvfb-run) draw K9HudNavdy 0 and 1.
"""
import os
import sys
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import k9_drive_badges as b

gl = pytest.mark.skipif(not os.environ.get("DISPLAY"), reason="needs a GL display (xvfb-run)")
NOW = 500.0


# --- rules ---------------------------------------------------------------------------------------------------------

def test_nav_model_running_needs_active_fresh_jetson_model():
  ok = {"active": True, "nav_model": True, "updated": NOW - 1.0, "sha256": "01effc67"}
  assert b.nav_model_running(ok, NOW)
  springbok = {"active": True, "nav_model": False, "updated": NOW - 1.0, "model": "Springbok 1.0"}
  assert b.nav_model_running(springbok, NOW)                           # 20.8: Springbok 1.0 has no nav_map input
  assert not b.nav_model_running(dict(ok, active=False), NOW)          # comma's own model ran
  assert not b.nav_model_running(dict(springbok, active=False), NOW)
  assert not b.nav_model_running(dict(ok, updated=NOW - 3.0), NOW)     # modeld status stale
  assert not b.nav_model_running(dict(springbok, updated=NOW - 3.0), NOW)
  assert not b.nav_model_running({}, NOW) and not b.nav_model_running(None, NOW)


def test_noo_needs_every_part():
  assert b.noo_active(True, True, True, True)
  for i in range(4):
    parts = [True] * 4
    parts[i] = False
    assert not b.noo_active(*parts)


@pytest.mark.parametrize("kind", b.ATC_STEER_TYPES)
def test_atc_turn_or_lane_change_acting_while_steering(kind):
  assert b.atc_active(kind, "road", 250, 80, True, True)
  assert not b.atc_active(kind, "road", 250, 80, False, True)      # openpilot not steering


@pytest.mark.parametrize("kind", ("none", "", "turn left prepare", "fork right prepare", "atc left prepare",
                                  "fork left canceled", "straight", "straight prepare"))
def test_atc_menu_on_but_not_acting_is_grey(kind):
  assert not b.atc_active(kind, "road", 250, 80, True, True)


def test_atc_speed_acting_only_when_it_limits_while_engaged():
  assert b.atc_active("none", "atc", 40, 80, False, True)
  assert b.atc_active("none", "atc2", 55, 80, False, True)
  assert not b.atc_active("none", "atc", 40, 80, False, False)     # not engaged
  assert not b.atc_active("none", "atc", 250, 80, False, True)     # ATC speed = no limit
  assert not b.atc_active("none", "atc", 90, 80, False, True)      # above the set speed: not what limits
  assert not b.atc_active("none", "road", 40, 80, False, True)     # another source limits


# --- live source ---------------------------------------------------------------------------------------------------

def _source(*, model_on=True, lat=True, enabled=True, nav_alive=True, route=((1.0, 2.0),), atc="none",
            source_name="road", desired=250):
  import cluster_live
  src = object.__new__(cluster_live.OpenpilotLiveSource)
  data = {
    "carControl": SimpleNamespace(latActive=lat, enabled=enabled),
    "navInstructionCarrot": SimpleNamespace(),
    "navRoute": SimpleNamespace(coordinates=list(route)),
    "carrotMan": SimpleNamespace(atcType=atc, desiredSource=source_name, desiredSpeed=desired),
  }
  alive = {k: True for k in data}
  alive["navInstructionCarrot"] = nav_alive
  src._service_data = lambda s: data.get(s)
  src._service_alive = lambda s: alive.get(s, False)
  src._service_valid = lambda s: True
  src._k9_nav_model_on = model_on
  return src, data["carrotMan"]


def _badges(**kw):
  src, cm = _source(**kw)
  return src._live_drive_badges(cm, SimpleNamespace(cruise_kph=80))


def test_live_acting():
  assert _badges(atc="turn right") == (True, True)
  assert _badges(source_name="atc", desired=35) == (True, True)


def test_live_menu_on_not_acting():
  # N16 runs + route but openpilot not steering; ATC menu on, turn far ahead (prepare), no ATC speed
  assert _badges(lat=False, enabled=False, atc="turn right prepare") == (False, False)
  # steering, nav model on, but no route input / ATC waiting
  assert _badges(nav_alive=False, atc="atc left prepare") == (False, False)
  assert _badges(route=(), atc="fork left canceled") == (False, False)


def test_live_off():
  assert _badges(model_on=False, atc="none") == (False, False)


def test_noo_lights_with_springbok_model_running():
  # 20.8: Springbok 1.0 runs (nav_model=false in modeld status) + route inputs live + openpilot steering -> NOO green
  assert _badges() == (True, False)
  assert _badges(atc="turn left") == (True, True)


def test_jetson_panel_reads_comma_judgement():
  import cluster_live
  assert cluster_live.jetlink_nav_model_running(SimpleNamespace(jetlink_nav_model_active=lambda: True)) is True
  assert cluster_live.jetlink_nav_model_running(SimpleNamespace(jetlink_nav_model_active=lambda: False)) is False


def test_jetson_panel_accepts_older_comma_active_model_roundtrip(monkeypatch):
  sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "tools/jetlink"))
  import hud
  seen = {}
  monkeypatch.setattr(hud, "read_snapshot", lambda: (10.0, dict(version=1, **seen)))
  params = hud.DisplayParams()
  seen.update(jetlink_nav_model_active=False, jetlink_roundtrip_ms=None)
  assert params.jetlink_nav_model_active() is False
  seen.update(jetlink_nav_model_active=False, jetlink_roundtrip_ms=24.0)   # old comma: Springbok active, flag false
  assert params.jetlink_nav_model_active() is True
  seen.update(jetlink_nav_model_active=True, jetlink_roundtrip_ms=None)    # new comma or N16
  assert params.jetlink_nav_model_active() is True


def test_python_snapshot_nav_model_flag_uses_the_new_rule(tmp_path, monkeypatch):
  import json
  import time
  sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "tools/jetlink"))
  import hud_protocol
  from openpilot.common import jetlink_status
  status = tmp_path / "carrot-jetlink-model.json"
  monkeypatch.setattr(jetlink_status, "MODEL_STATUS", status)
  status.write_text(json.dumps({"active": True, "nav_model": False, "updated": time.monotonic() - 0.5}))
  assert hud_protocol.jetlink_nav_model_active() is True
  status.write_text(json.dumps({"active": False, "nav_model": False, "updated": time.monotonic() - 0.5}))
  assert hud_protocol.jetlink_nav_model_active() is False


def test_snapshot_carries_atc_type_and_nav_model_flag():
  sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "tools/jetlink"))
  import hud_protocol
  assert "atcType" in hud_protocol.SERVICE_FIELDS["carrotMan"]
  src = Path(hud_protocol.__file__).read_text()
  assert "record['jetlink_nav_model_active'] = jetlink_nav_model_active()" in src


def test_state_defaults_grey():
  from cluster_models import ClusterUiState
  f = ClusterUiState.__dataclass_fields__
  assert f["k9_noo_active"].default is False and f["k9_atc_active"].default is False


# --- drawing -------------------------------------------------------------------------------------------------------

def _render(navdy, noo, atc):
  import io
  from unittest.mock import patch
  from PIL import Image
  import cluster_renderer as cr
  import render_gear_screens as rg
  from k9_hud_road_state import road_state
  from cluster_system_monitor import SystemStats, SystemStatsSampler
  with patch.object(SystemStatsSampler, "sample", lambda *_: SystemStats()), \
       patch.object(cr.EV6_WEATHER, "snapshot", lambda: None):
    r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
    r.open(hidden=True)
    try:
      r.set_k9_hud_style(1); r.set_k9_hud_navdy(1); r.set_k9_hud_res(True); r.set_k9_hud_menu(navdy)
      r.set_k9_hud_smooth(navdy == 0)
      s = replace(road_state(rg.synthetic_state("D"), lead_d=35.0), k9_noo_active=noo, k9_atc_active=atc)
      r.render_to_png_bytes(s)
      return Image.open(io.BytesIO(r.render_to_png_bytes(s))).convert("RGB")
    finally:
      r.close()


def _green(px):
  return abs(px[0] - 40) < 25 and abs(px[1] - 190) < 25 and abs(px[2] - 90) < 25


@gl
@pytest.mark.parametrize("navdy", (0, 1))
def test_badges_drawn_green_only_when_acting(navdy):
  on = _render(navdy, True, True)
  assert on.size == (1920, 480)
  off = _render(navdy, False, False)
  mixed = _render(navdy, True, False)
  for (x, y) in b.BADGE_SPOTS:
    inside = (int(x + 12), int(y + 8))           # fill corner, away from the text
    assert _green(on.getpixel(inside))
    assert not _green(off.getpixel(inside))
    edge = (int(x + b.BADGE_W * 0.5), int(y))      # top edge line
    assert max(off.getpixel(edge)) >= 90          # grey edge drawn
  noo_in = (int(b.BADGE_SPOTS[0][0] + 12), int(b.BADGE_SPOTS[0][1] + 8))
  atc_in = (int(b.BADGE_SPOTS[1][0] + 12), int(b.BADGE_SPOTS[1][1] + 8))
  assert _green(mixed.getpixel(noo_in)) and not _green(mixed.getpixel(atc_in))
