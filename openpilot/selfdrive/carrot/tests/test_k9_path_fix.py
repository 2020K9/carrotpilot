"""K9 D road (K9HudNavdy 0/1, 대감님 12/02 08:46 "검토하고 해결해 / 옆차선 차들 나오는 각도 이상하다"):
path band and chevrons square to the DRAWN path, band cut behind the car on the path (carrot model_path_end_m),
side cars turned by the drawn road direction (the debug 1 camera squeezes forward by 0.5)."""
import math
import sys
from pathlib import Path

CLUSTER_DIR = Path(__file__).resolve().parents[1] / "cluster"
sys.path.insert(0, str(CLUSTER_DIR))

import cluster_renderer as crm
from cluster_renderer import ClusterUiRenderer as R
from types import SimpleNamespace
from cluster_models import LaneMarking, ModelPathPoint


def bend(k, n=40, step=2.0):
  return [(1.0 / k * math.sin(s * k), 1.0 / k * (1.0 - math.cos(s * k))) for s in [i * step for i in range(n)]]


def test_straight_path_unchanged():
  path = [(float(f), 0.3) for f in range(0, 90, 5)]
  for fs in (1.0, 0.5):
    assert R.k9_path_side(path, -1.62, fs) == [(f, 0.3 - 1.62) for f, _ in path]
    assert R.k9_path_side(path, 1.62, fs) == [(f, 0.3 + 1.62) for f, _ in path]
  assert R.k9_path_normal(1.0, 0.0, 0.5) == (0.0, 1.0)


def test_band_square_to_drawn_path():
  # right bend, drawn with forward x0.5: the edges are 1.62 m from the centre line measured square in drawn metres
  fs = 0.5
  path = [p for p in bend(1.0 / 60.0) if p[0] <= 50.0]
  drawn = lambda pts: [(f * fs, lat) for f, lat in pts]
  centre = drawn(path)
  for off in (-1.62, 1.62):
    side = drawn(R.k9_path_side(path, off, fs))
    for qf, ql in side[3:-3]:
      d = min(math.hypot(qf - cf, ql - cl) for cf, cl in centre)
      assert abs(d - 1.62) < 0.08
    assert all(b[0] > a[0] for a, b in zip(side, side[1:], strict=False))
  # the old sideways shift is narrower than the lane square to the path on the bend
  f = 40.0
  i = min(range(len(path)), key=lambda j: abs(path[j][0] - f))
  old = drawn([(pf, pl + 1.62) for pf, pl in path])
  d_old = min(math.hypot(old[i][0] - cf, old[i][1] - cl) for cf, cl in centre)
  assert d_old < 1.62 - 0.2


def test_chevron_wings_square():
  nf, nl = R.k9_path_normal(1.0, 0.25, 0.5)  # heading right in the drawn road
  # wing vector (nf, nl) is perpendicular to the drawn step (0.5, 0.25)
  assert abs(nf * 0.5 + nl * 0.25) < 1e-9 and abs(math.hypot(nf, nl) - 1.0) < 1e-9 and nf < 0.0


def test_band_ends_behind_car_on_path():
  path = [(float(f), 0.0) for f in range(0, 90, 3)]
  assert R.k9_path_band_end(path, [], 3.5) is None
  end = R.k9_path_band_end(path, [(30.0, 0.2), (12.0, 3.6)], 3.5, 0.5)  # lead on the path, side car not
  assert abs(end - (30.0 - crm._k9_cs.PATH_BLOCKER_CLEARANCE_M / 0.5)) < 1e-9
  end = R.k9_path_band_end(path, [(30.0, 0.2), (18.0, 1.2)], 3.5, 1.0)  # a nearer car still on the path
  assert abs(end - (18.0 - crm._k9_cs.PATH_BLOCKER_CLEARANCE_M)) < 1e-9


def _curve_state(c):
  pts = lambda o: tuple(ModelPathPoint(float(f), o + c * f * f) for f in range(0, 120, 3))
  return SimpleNamespace(lanes=tuple(LaneMarking(o, model_points=pts(o)) for o in (-5.4, -1.8, 1.8, 5.4)))


def test_side_car_turns_with_drawn_lane():
  cam = crm.k9_exp1_camera()
  r = R.__new__(R)
  c = 0.0025
  f = 32.0
  lat = 3.6 + c * f * f
  h = r.k9_road_heading_deg(_curve_state(c), f, lat)
  assert abs(h - math.degrees(math.atan(2 * c * f))) < 0.6   # its own lane direction (data metres)
  yaw = R.k9_exp1_sprite_yaw(cam, f, lat, h)
  # what the camera sees: azimuth minus the DRAWN lane direction (forward squeezed by 0.5 -> steeper)
  wy = crm.EGO_FORWARD_M + f * 0.5 - cam[0][1]
  az = math.degrees(math.atan2(lat - cam[0][0], wy))
  drawn = math.degrees(math.atan2(2 * c * f, 0.5))
  assert abs(yaw - (az - drawn)) < 0.6
  old = az - h  # before 12/02: only about half the drawn bend
  assert abs(yaw - old) > 6.0
  # straight road: unchanged
  assert abs(R.k9_exp1_sprite_yaw(cam, f, 3.6, r.k9_road_heading_deg(_curve_state(0.0), f, 3.6)) -
             math.degrees(math.atan2(3.6 - cam[0][0], crm.EGO_FORWARD_M + f * 0.5 - cam[0][1]))) < 1e-9
