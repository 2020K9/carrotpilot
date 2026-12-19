"""2026-12-19: JetsonHudFps (carrot web setting) drives the Jetson HUD render rate: 5..30, default 10.
Also: the CarParams 512 B ceiling refused the comma's 684 B CarParams; 2048 B accepts it."""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import hud
import hud_protocol as P


class Settings:
  def __init__(self, value):
    self.value = value

  def get_int(self, key):
    assert key == 'JetsonHudFps'
    return self.value


def test_fps_reader_defaults_and_clamps():
  assert hud.K9_FPS_BASE == 10
  assert (hud.K9_FPS_MIN, hud.K9_FPS_MAX) == (5, 30)
  assert hud.SnapshotFpsReader(None).read() == 10.0
  assert hud.SnapshotFpsReader(Settings(0)).read() == 10.0      # unset -> default 10
  assert hud.SnapshotFpsReader(Settings(15)).read() == 15.0
  assert hud.SnapshotFpsReader(Settings(2)).read() == 5.0       # below 5 -> 5
  assert hud.SnapshotFpsReader(Settings(99)).read() == 30.0     # above 30 -> 30


def test_snapshot_protocol_carries_fps_param_and_accepts_684b_carparams():
  assert 'JetsonHudFps' in P.PARAMS
  assert P.PARAM_LIMITS['CarParams'] >= 2048
  kept = hud.DisplayParams.merge({}, {'params': {'CarParams': 'A' * 684}})
  assert len(kept['CarParams']) == 684
