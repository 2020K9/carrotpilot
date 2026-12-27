"""External HUD K9 camera view (ClusterHudCameraViewMode 2 road / 3 wide / 4 by speed).
2026-12-28 (준이님 "일반카메라 내가보낸것처럼"): KIA_K9 camera view modes 2 / 3 / 4 now draw the upstream original
camera UI (camera picture filling the whole driving area 0 .. NAVI_LIVE_PANEL_X = 1124 behind the standard HUD), not
the K9 3-panel middle camera window - so the old K9 center clip is gone and _k9_turzx_active is False there.
Render checks need a GL display (xvfb-run)."""
import base64
import io
import os
import sys
import time
from dataclasses import replace
from pathlib import Path

import numpy as np
import pytest
from PIL import Image

CLUSTER = Path(__file__).resolve().parents[1] / "cluster"
JETLINK = Path(__file__).resolve().parents[4] / "tools" / "jetlink"
sys.path.insert(0, str(CLUSTER))
sys.path.insert(0, str(JETLINK))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import cluster_renderer as cr  # noqa: E402
from cluster_scene import Vec3, EGO_FORWARD_M  # noqa: E402


def _state(mode):
  import render_gear_screens as rg
  from k9_hud_road_state import road_state
  st = road_state(replace(rg.synthetic_state("D"), car_fingerprint="KIA_K9"))
  return replace(st, camera_view_mode=mode, onroad=True, camera_calibration_euler=(0.0, 0.01, 0.003),
                 wide_camera_from_device_euler=(0.0, -0.003, -0.01), road_transform_trans=(0.0, 0.0, 1.25))


@pytest.mark.parametrize("wide", [False, True])
def test_projection_matches_comma_camera_overlay(wide):
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r._camera_overlay_wide = wide
  st = _state(3 if wide else 2)
  proj = r._camera_overlay_projection(st, r.k9_cam_scene_rect())
  for f, lat in ((6.0, 0.0), (15.0, -1.8), (30.0, 1.7), (60.0, 3.5)):
    ref = r._camera_overlay_screen_xy(Vec3(lat, EGO_FORWARD_M + f, 0.0), proj)
    assert ref is not None
    x, y, k = r.k9_cam_project(proj, f, lat)
    assert abs(x - ref[0]) < 1e-6 and abs(y - ref[1]) < 1e-6 and k > 0.0
  # the camera fills the middle road area (scene coordinates of the res scene)
  d = proj.dest
  assert (d.x, d.width) == (cr.K9L_SCENE_X0, cr.K9L_SCENE_X1 - cr.K9L_SCENE_X0)
  v = proj.video_dest
  assert v.x <= d.x + 1e-6 and v.x + v.width >= d.x + d.width - 1e-6


class _Cam:
  is_wide = False
  display_frame = None

  def __init__(self, ok):
    self.ok, self.calls, self.closed = ok, [], 0

  def select_stream(self, prefer_wide):
    self.is_wide = prefer_wide
    return prefer_wide

  def draw(self, dest):
    self.calls.append((dest.x, dest.y, dest.width, dest.height))
    return self.ok

  def close(self):
    self.closed += 1


@pytest.mark.parametrize("mode", [0, 1])
def test_mode_0_1_never_touch_the_camera(mode):
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r.k9_hud_res = True
  r._k9_exp1_cam = cr.k9_exp1_camera(mode == 1)
  cam = r._live_road_camera = _Cam(True)
  assert r._k9_cam_background(_state(mode)) is None
  assert cam.calls == [] and cam.closed == 1 and r._live_road_camera is None


def test_no_frame_falls_back_to_3d_road():
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r.k9_hud_res = True
  r._k9_exp1_cam = cr.k9_exp1_camera(False)
  cam = r._live_road_camera = _Cam(False)
  for mode, wide in ((2, False), (3, True)):
    assert r._k9_cam_background(_state(mode)) is None
    assert cam.is_wide is wide
  assert len(cam.calls) == 2


def test_setting_text_names_k9_screen():
  import json
  root = Path(__file__).resolve().parents[2]
  for path in (root / "carrot_settings.json", root.parents[1] / "tools" / "carrot_assistant" / "catalog.json"):
    items = json.loads(path.read_text())
    stack, found = [items], None
    while stack:
      o = stack.pop()
      if isinstance(o, dict):
        if o.get("name") == "ClusterHudCameraViewMode":
          found = o
        stack.extend(o.values())
      elif isinstance(o, list):
        stack.extend(o)
    assert found is not None and found["max"] == 4  # no new menu numbers
    # 2026-12-24: the K9HudNavdy K9 D screen text is gone; the list names the plain camera views
    assert "일반 전방 카메라" in found["descr"] and "광각 전방 카메라" in found["descr"]


def _k9_state(mode, fingerprint="KIA_K9"):
  import render_gear_screens as rg
  from k9_hud_road_state import road_state
  st = road_state(replace(rg.synthetic_state("D"), car_fingerprint=fingerprint))
  return replace(st, car_fingerprint=fingerprint, camera_view_mode=mode, onroad=True,
                 camera_calibration_euler=(0.0, 0.01, 0.003), wide_camera_from_device_euler=(0.0, -0.003, -0.01),
                 road_transform_trans=(0.0, 0.0, 1.25))


def test_k9_camera_modes_route_to_the_upstream_camera_ui_not_the_3_panel():
  """2026-12-28 (준이님 "일반카메라 내가보낸것처럼"): KIA_K9 camera view modes 2/3/4 leave the K9 3-panel scene
  (_k9_turzx_active False) and use the upstream camera UI covering the whole driving area; the old K9 center clip is
  gone. 3D modes 0/1 keep the K9 3-panel scene, other cars / other modes are unchanged."""
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r.screen_mode = cr.CLUSTER_SCREEN_MODE_DEFAULT
  for mode in (2, 3, 4):
    st = _k9_state(mode)
    assert r._k9_camera_ui(st) is True and r._k9_turzx_active(st) is False
    assert r._k9_camera_center_clip(st) is None             # no middle-window clip: full camera picture 0 .. 1124
  for mode in (0, 1):
    st = _k9_state(mode)
    assert r._k9_camera_ui(st) is False and r._k9_turzx_active(st) is True   # 3D road: K9 3-panel untouched
    assert r._k9_camera_center_clip(st) is None
  other = _k9_state(2, "HYUNDAI_IONIQ_5")
  assert cr.ego_model_name(other.car_fingerprint) != "k9"
  assert r._k9_camera_ui(other) is False and r._k9_camera_center_clip(other) is None
  assert r._k9_camera_ui(_k9_state(0, "HYUNDAI_IONIQ_5")) is False


def test_camera_view_clip_rect_is_the_full_driving_area_for_k9_camera_modes():
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r._camera_overlay_wide = False
  k9 = _k9_state(2)
  proj = r._camera_overlay_projection(k9)
  assert (proj.dest.x, proj.dest.y, proj.dest.width, proj.dest.height) == (0.0, 0.0, cr.NAVI_LIVE_PANEL_X, cr.DESIGN_HEIGHT)
  for mode in (2, 3, 4):
    st = _k9_state(mode)
    clip = r._camera_view_clip_rect(st, r._camera_overlay_projection(st))
    assert (clip.x, clip.y, clip.width, clip.height) == (0.0, 0.0, cr.NAVI_LIVE_PANEL_X, cr.DESIGN_HEIGHT)
  # mode 0 / another car -> the whole driving area as before
  for st in (_k9_state(0), _k9_state(2, "HYUNDAI_IONIQ_5")):
    c = r._camera_view_clip_rect(st, r._camera_overlay_projection(st))
    assert (c.x, c.y, c.width, c.height) == (proj.dest.x, proj.dest.y, proj.dest.width, proj.dest.height)
  # driving-right panel layout shifts the full driving area with the driving panel
  from cluster_config import CLUSTER_PANEL_LAYOUT_DRIVING_LEFT, CLUSTER_PANEL_LAYOUT_DRIVING_RIGHT
  r.set_panel_layout(CLUSTER_PANEL_LAYOUT_DRIVING_RIGHT)
  proj2 = r._camera_overlay_projection(k9)
  clip2 = r._camera_view_clip_rect(k9, proj2)
  assert (clip2.x, clip2.width) == (cr.NAVI_LIVE_PANEL_W, cr.NAVI_LIVE_PANEL_X)
  assert proj2.dest.x == cr.NAVI_LIVE_PANEL_W
  r.set_panel_layout(CLUSTER_PANEL_LAYOUT_DRIVING_LEFT)


def test_k9_camera_background_scissors_to_the_full_driving_area(monkeypatch):
  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  s = _k9_state(2)
  r._camera_overlay_wide = False
  proj = r._camera_overlay_projection(s)
  calls = []
  monkeypatch.setattr(cr.rl, "begin_scissor_mode", lambda x, y, w, h: calls.append((x, y, w, h)))
  monkeypatch.setattr(cr.rl, "end_scissor_mode", lambda: None)
  monkeypatch.setattr(cr.rl, "draw_rectangle_rec", lambda *a, **k: None)
  monkeypatch.setattr(r, "_draw_signal_detections", lambda *a, **k: None)
  cam = r._live_road_camera = _Cam(True)
  r._draw_camera_background(s, proj)
  assert calls == [(0, 0, 1124, 480)]                      # upstream full driving-area camera, no middle window
  assert cam.calls and cam.calls[0][0] == 0.0 and cam.calls[0][2] == 1124.0  # the picture keeps its own coordinates
  monkeypatch.setattr(cr.rl, "begin_scissor_mode", lambda x, y, w, h: calls.append((x, y, w, h)))
  calls.clear()
  s2 = _k9_state(2, "HYUNDAI_IONIQ_5")
  r._live_road_camera = _Cam(True)
  r._draw_camera_background(s2, r._camera_overlay_projection(s2))
  assert calls == [(0, 0, 1124, 480)]


def _jpeg(rgb):
  import hud_camera
  ycc = np.asarray(Image.fromarray(rgb).convert("YCbCr"), np.uint8)
  uv = np.empty((hud_camera.HEIGHT // 2, hud_camera.WIDTH), np.uint8)
  uv[:, 0::2] = ycc[0::2, 0::2, 1]
  uv[:, 1::2] = ycc[0::2, 0::2, 2]
  return hud_camera.jpeg_preview(ycc[:, :, 0].tobytes() + uv.tobytes())


@pytest.mark.skipif(not os.environ.get("DISPLAY"), reason="needs a GL display (xvfb-run)")
def test_render_camera_modes_and_fallback(monkeypatch):
  import hud_camera
  import hud_protocol
  import cluster_live_camera
  from openpilot.common import indicator_display
  from openpilot.selfdrive.carrot import signal_mode
  monkeypatch.setattr(indicator_display, "current", lambda: None)
  monkeypatch.setattr(signal_mode, "signal_mode", lambda: 0)
  monkeypatch.setattr(cr.EV6_WEATHER, "snapshot", lambda: None)
  monkeypatch.setattr(cluster_live_camera, "LiveRoadCamera", hud_camera.RemoteRoadCamera)
  packet = {}
  monkeypatch.setattr(hud_protocol, "read_snapshot", lambda: (time.monotonic(), packet) if packet else None)
  green = np.zeros((hud_camera.HEIGHT, hud_camera.WIDTH, 3), np.uint8)
  green[:, :, 1] = 200
  red = np.zeros_like(green)
  red[:, :, 0] = 200

  def feed(fid):
    now = time.monotonic()
    packet.clear()
    packet.update(sent=now, cameras={name: {"width": hud_camera.WIDTH, "height": hud_camera.HEIGHT, "frame": fid,
                                            "time": now, "jpeg": base64.b64encode(_jpeg(img)).decode()}
                                     for name, img in (("road", green), ("wide", red))})

  r = cr.ClusterUiRenderer(language="ko", theme_mode="dark")
  r.open(hidden=True)
  try:
    r.set_k9_hud_style(1)
    r.set_k9_hud_res(True)
    r.set_k9_hud_smooth(False)

    def frame(mode, live):
      for k in range(4):
        if live:
          feed(k)
        else:
          packet.clear()
        png = r.render_to_png_bytes(_state(mode))
      return np.array(Image.open(io.BytesIO(png)).convert("RGB")).astype(int)
    base = frame(0, True)
    road, wide = frame(2, True), frame(3, True)
    gone = frame(2, False)
    sx, sy = r.width / cr.DESIGN_WIDTH, r.height / cr.DESIGN_HEIGHT
    # 2026-12-28: camera modes are the upstream camera UI - the picture fills the driving area (not the K9 middle window)
    patch = (slice(int(150 * sy), int(250 * sy)), slice(int(620 * sx), int(760 * sx)))  # camera picture, clear of HUD
    g, rr = road[patch].mean(axis=(0, 1)), wide[patch].mean(axis=(0, 1))
    assert g[1] > g[0] + 60 and rr[0] > rr[1] + 60
    assert not np.array_equal(gone, road)
    assert not np.array_equal(base[patch], road[patch])      # 3D K9 panel (mode 0) != camera UI (mode 2)
    left = (slice(None), slice(0, int(cr.K9L_SCENE_X0 * sx) - 2))
    assert not np.array_equal(base[left], road[left])        # full driving-area camera, not the old middle-only window
  finally:
    r.close()
