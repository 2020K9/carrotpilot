"""2026-12-27 (준이님 "원래 빈칸 네모였는데 왜 파란 네모에 빨간 줄이 있냐"): a car ahead on the K9 external HUD
(_k9l_vehicle, lead / other car) is a clean hollow box again - nearly transparent fill + crisp outline only.

No opaque blue body fill, no dark windshield box, no red tail light bar / red glow under the car, no floor shadow.
The box geometry (width / height / returned anchor) is unchanged so the distance tag and the text keep-out stay put.
"""
import sys
from pathlib import Path

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER))

import cluster_renderer as cr  # noqa: E402


class _RLRecorder:
  """Any raylib draw the vehicle box still makes is recorded (none expected: shadows / light bars are gone)."""

  def __init__(self):
    self.calls = []

  def __getattr__(self, name):
    def call(*args, **kwargs):
      self.calls.append((name, args, kwargs))
    return call

  @staticmethod
  def Color(*args):
    return args

  @staticmethod
  def Rectangle(*args):
    return args

  @staticmethod
  def Vector2(*args):
    return args


def _vehicle(method, *args):
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  rounded = []
  r._rounded_rect = lambda x, y, w, h, radius, fill, outline=None, outline_width=1.0: rounded.append(
      (x, y, w, h, radius, fill, outline, outline_width))
  rl_rec = _RLRecorder()
  saved = cr.rl
  cr.rl = rl_rec
  try:
    out = getattr(r, method)(*args)
  finally:
    cr.rl = saved
  return out, rounded, rl_rec.calls


def test_k9l_vehicle_is_a_hollow_outline_box():
  for lead in (True, False):
    for forward_m in (3.0, 22.0, 60.0):
      out, rounded, rl_calls = _vehicle("_k9l_vehicle", forward_m, 0.0, lead)
      assert rl_calls == [], rl_calls               # no floor shadow ellipse, no red light bar, no red road glow
      assert len(rounded) == 1, rounded             # one box: translucent fill + outline (no windshield box)
      x, y, w, h, radius, fill, outline, width = rounded[0]
      # geometry as before: w = max(18, 1.9 * scale), h = 0.58 w, anchor = (centre x, top y, w)
      assert w >= 18.0 and abs(out[2] - w) < 1e-9 and abs(out[1] - y) < 1e-9 and abs(out[0] - (x + w * 0.5)) < 1e-9
      assert abs(h - w * 0.58) < 1e-9
      assert abs(radius - w * 0.16) < 1e-9
      # very light fill (camera picture shows through), never an opaque blue body
      assert len(fill) == 4 and fill[3] <= 24, fill
      assert fill[:3] in ((22, 28, 44), (18, 26, 44))
      # crisp outline in the car's rim colour: champagne for the lead, steel blue-grey for the other cars
      rim = cr.K9L_CHAMPAGNE if lead else (130, 150, 186)
      assert outline == (*rim, 235), outline
      assert width == 1.6
      # no red anywhere in the box colours (the old tail lamp was (255, 60, 80))
      for c in (fill, outline):
        assert not (c[0] > 200 and c[1] < 120 and c[2] < 140), c


def test_k9_turzx_draw_vehicle_is_the_same_hollow_box():
  out, rounded, rl_calls = _vehicle("_k9_turzx_draw_vehicle", 22.0, 0.0, (46, 66, 110), (96, 130, 186))
  assert rl_calls == [], rl_calls                   # no dark windshield box, no side red tail lamps, no shadow
  assert len(rounded) == 1, rounded
  x, y, w, h, radius, fill, outline, width = rounded[0]
  assert abs(h - w * 0.62) < 1e-9 and abs(out[2] - w) < 1e-9 and abs(out[1] - y) < 1e-9
  assert len(fill) == 4 and fill[3] <= 24 and fill[:3] == (22, 28, 44)   # the opaque blue body fill is ignored
  assert outline == (96, 130, 186, 235) and width == 1.6


def test_car_boxes_are_still_recorded_for_the_text_keep_out():
  r = cr.ClusterUiRenderer.__new__(cr.ClusterUiRenderer)
  r._k9l_cars, r._k9l_car_rec = [], ()
  r._rounded_rect = lambda *a, **k: None
  r._k9l_vehicle(22.0, 0.0, True)
  r._k9l_vehicle(38.0, -3.6, False)
  assert len(r._k9l_cars) == 2
