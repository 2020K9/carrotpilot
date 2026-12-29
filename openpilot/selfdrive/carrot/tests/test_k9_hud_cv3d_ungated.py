"""2026-12-30 (준이님 '3D는 조건없이'): the 3D 주행화면 (K9 3-panel whose centre is the cv4 3D video) shows whenever
the 3D app is streaming, in every gear.

Spec:
  - `_cv3d_app_live()` = the CenterStream attached by tools/jetlink/cv3d_center.py (`_cv3d_stream`) holds a decoded
    frame within its stale window (latest() is not None).
  - `_k9_turzx_active()`: gear P / R no longer disables the K9 3-panel while the 3D app is live; without the app
    P / R still fall back to the parked / reverse reference screens (unchanged).
  - render(): the P parked screen and R reverse screen no longer take over when k9_road is active (3D app live);
    onroad, camera view modes 2/3/4 and the other screen modes keep their existing behaviour.
  - hud_health `_strip_reached()` follows the same branch (K9 3-panel active = not a park/reverse screen).
"""
import sys
from pathlib import Path
from types import SimpleNamespace

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
JETLINK = Path(__file__).resolve().parents[4] / "tools" / "jetlink"
sys.path.insert(0, str(CLUSTER))
sys.path.insert(0, str(JETLINK))

import cluster_renderer as cr  # noqa: E402

RENDERER = CLUSTER / "cluster_renderer.py"


class _Stream:
  def __init__(self, live=True, fail=False):
    self.live = live
    self.fail = fail
    self.calls = 0

  def latest(self, max_age=3.0):
    self.calls += 1
    if self.fail:
      raise RuntimeError("stream state error")
    return object() if self.live else None


def _renderer():
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  return r


def _state(**kw):
  base = dict(car_fingerprint="KIA_K9", onroad=True, gear_text="D", left_signal=False, right_signal=False,
              alert=None)
  base.update(kw)
  return SimpleNamespace(**base)


def test_without_the_3d_app_p_and_r_still_use_the_park_and_reverse_screens(monkeypatch):
  monkeypatch.delattr(cr.ClusterUiRenderer, "_cv3d_stream", raising=False)
  r = _renderer()
  assert r._cv3d_app_live() is False
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  assert r._k9_turzx_active(_state(gear_text="R")) is False
  assert r._k9_turzx_active(_state(gear_text="D")) is True


def test_with_the_3d_app_streaming_p_and_r_show_the_3d_driving_screen(monkeypatch):
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(live=True), raising=False)
  r = _renderer()
  assert r._cv3d_app_live() is True
  for gear in ("P", "R", "N", "D", "3"):
    assert r._k9_turzx_active(_state(gear_text=gear)) is True, gear
  # the other gates are untouched: offroad, camera view modes 2/3/4, other screen modes, other cars
  assert r._k9_turzx_active(_state(gear_text="P", onroad=False)) is False
  for cam in (2, 3, 4):
    assert r._k9_turzx_active(_state(gear_text="P", camera_view_mode=cam)) is False, cam
  assert r._k9_turzx_active(_state(gear_text="P", car_fingerprint="HYUNDAI_IONIQ_5")) is False
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_NAVI
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  assert r._k9_turzx_active(_state(gear_text="P")) is True


def test_a_stale_or_failing_3d_stream_is_not_live(monkeypatch):
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(live=False), raising=False)
  r = _renderer()
  assert r._cv3d_app_live() is False
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(fail=True), raising=False)
  assert r._cv3d_app_live() is False
  assert r._k9_turzx_active(_state(gear_text="P")) is False


def test_render_lets_the_3d_driving_screen_win_over_the_park_and_reverse_screens_only_when_k9_road():
  src = RENDERER.read_text(encoding="utf-8")
  body = src[src.index("        k9_road = self._k9_turzx_active(state)"):]
  body = body[:body.index("        elif k9_road:")]
  assert "if self._ev6_park_screen_active(state) and not k9_road:" in body
  assert "elif self._ev6_reverse_screen_active(state) and not k9_road:" in body


def test_strip_reached_follows_the_k9_turzx_branch():
  src = (JETLINK / "hud_health.py").read_text(encoding="utf-8")
  body = src[src.index("  def _strip_reached(self, state):"):]
  body = body[:body.index("  def _strip_outer(self):")]
  assert "return not self._k9_turzx_active(state)" in body
