"""2026-12-30 (준이님 "p.r일땐 기존화면나와야지 주행화면 d드라이브시 3d나와야하고"): the 3D 주행화면 (K9 3-panel
whose centre is the cv4 3D video) belongs to the driving gears only. In P the K9 park screen and in R the reverse
reference screen stay exactly as before, even while the 3D app is streaming.

Spec:
  - `_cv3d_app_live()` = the CenterStream attached by tools/jetlink/cv3d_center.py (`_cv3d_stream`) holds a decoded
    frame within its stale window (latest() is not None).
  - `_k9_turzx_active()`: P / R are always False (the park / reverse reference screens win, live 3D app or not);
    D (and any other driving gear, e.g. N / 3) is True with no extra 3D-app gate. The other gates are unchanged:
    KIA_K9, onroad, camera view modes 2/3/4 (upstream camera UI), default screen mode.
  - render(): the P parked screen and R reverse screen are checked BEFORE k9_road again (no `and not k9_road`).
  - hud_health `_strip_reached()` matches: park / reverse screens count as reached; only the K9 3-panel returns early.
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


def test_p_and_r_keep_the_park_and_reverse_screens_even_with_the_3d_app_live(monkeypatch):
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(live=True), raising=False)
  r = _renderer()
  assert r._cv3d_app_live() is True
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  assert r._k9_turzx_active(_state(gear_text="R")) is False
  # driving gears show the K9 3D 주행화면 right away
  for gear in ("D", "N", "3"):
    assert r._k9_turzx_active(_state(gear_text=gear)) is True, gear


def test_without_the_3d_app_p_and_r_stay_false_and_driving_gears_true(monkeypatch):
  monkeypatch.delattr(cr.ClusterUiRenderer, "_cv3d_stream", raising=False)
  r = _renderer()
  assert r._cv3d_app_live() is False
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  assert r._k9_turzx_active(_state(gear_text="R")) is False
  assert r._k9_turzx_active(_state(gear_text="D")) is True
  assert r._k9_turzx_active(_state(gear_text="N")) is True


def test_the_other_gates_are_unchanged(monkeypatch):
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(live=True), raising=False)
  r = _renderer()
  assert r._k9_turzx_active(_state(gear_text="D", onroad=False)) is False
  assert r._k9_turzx_active(_state(gear_text="P", onroad=False)) is False
  for cam in (2, 3, 4):
    assert r._k9_turzx_active(_state(gear_text="D", camera_view_mode=cam)) is False, cam
  for cam in (0, 1):
    assert r._k9_turzx_active(_state(gear_text="D", camera_view_mode=cam)) is True, cam
  assert r._k9_turzx_active(_state(gear_text="D", car_fingerprint="HYUNDAI_IONIQ_5")) is False
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_NAVI
  assert r._k9_turzx_active(_state(gear_text="D")) is False
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  assert r._k9_turzx_active(_state(gear_text="D")) is True


def test_a_stale_or_failing_3d_stream_is_not_live(monkeypatch):
  r = _renderer()
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(live=False), raising=False)
  assert r._cv3d_app_live() is False
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  assert r._k9_turzx_active(_state(gear_text="D")) is True
  monkeypatch.setattr(cr.ClusterUiRenderer, "_cv3d_stream", _Stream(fail=True), raising=False)
  assert r._cv3d_app_live() is False
  assert r._k9_turzx_active(_state(gear_text="P")) is False
  assert r._k9_turzx_active(_state(gear_text="D")) is True


def test_render_checks_the_park_and_reverse_screens_before_k9_road():
  src = RENDERER.read_text(encoding="utf-8")
  body = src[src.index("        k9_road = self._k9_turzx_active(state)"):]
  body = body[:body.index("        elif k9_road:")]
  assert "if self._ev6_park_screen_active(state):" in body
  assert "elif self._ev6_reverse_screen_active(state):" in body
  assert "and not k9_road" not in body


def test_strip_reached_follows_the_park_reverse_and_k9_turzx_branches():
  src = (JETLINK / "hud_health.py").read_text(encoding="utf-8")
  body = src[src.index("  def _strip_reached(self, state):"):]
  body = body[:body.index("  def _strip_outer(self):")]
  assert "self._ev6_park_screen_active(state) or self._ev6_reverse_screen_active(state)" in body
  assert "not self._k9_turzx_active(state)" in body
