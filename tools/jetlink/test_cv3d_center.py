"""carrot-vision3d centre panel: crop maths, frame parsing and the safe HUD hook.

Nothing here needs raylib, PyAV or a network: the stream is replaced by a stub so the
tests cover the contract the HUD relies on — a missing or broken phone stream must leave
the normal K9 road on screen and must never raise through the renderer.
"""
import struct
import sys
import types
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import cv3d_center as c


class StubStream:
  """CenterStream replacement: no sockets, no threads, only the surface attach() uses."""

  def __init__(self, frames=None, log=None):
    self.frames = list(frames or [])
    self.log = log or (lambda *a, **k: None)
    self.rotate = 270
    self.started = False
    self.closed = False

  def start(self):
    self.started = True
    return self

  def latest(self, max_age=c.STALE_S):
    return self.frames[0] if self.frames else None

  def close(self):
    self.closed = True


class Renderer:
  def __init__(self):
    self.roads = 0
    self._k9_cam_proj = None

  def _k9l_draw_road(self, state):
    self.roads += 1


def test_cover_source_rect_crops_the_wide_phone_picture_centred():
  # 1920x462 landscape phone picture into the 1160x480 centre panel: height binds, sides crop.
  x, y, w, h = c.cover_source_rect(1920, 462, 1160.0, 480.0)
  assert abs(h - 462.0) < 1e-6
  assert abs(w - 1160.0 / (480.0 / 462.0)) < 1e-6
  assert abs(x - (1920.0 - w) / 2.0) < 1e-6
  assert abs(y) < 1e-6
  # Degenerate sizes never divide by zero.
  assert c.cover_source_rect(0, 0, 10, 10) == (0.0, 0.0, 0.0, 0.0)


def test_peers_parse_accepts_ip_and_ip_port():
  assert c._parse_peers("10.0.0.5, 10.0.0.6:7800", 7790) == [("10.0.0.5", 7790), ("10.0.0.6", 7800)]
  assert c._parse_peers("", 7790) == []
  assert c._parse_peers(None, 7790) == []


def test_header_matches_the_app_protocol():
  assert c.HEADER.size == struct.calcsize(">4sIIQ") == 20
  assert c.HELLO == b"CV3D-JETSON 1\n"
  payload = struct.pack(">4sIIQ", b"CVF1", 1234, 15 << 8, 4567)
  magic, length, flags, capture_ms = c.HEADER.unpack(payload)
  assert (magic, length, (flags >> 8) & 0xFF, capture_ms) == (b"CVF1", 1234, 15, 4567)


def test_attach_without_the_k9_road_is_a_silent_no_op(monkeypatch):
  monkeypatch.setattr(c, "CenterStream", StubStream)

  class Plain:
    def draw(self, state):
      return "drawn"

  c.attach(Plain, 0.0, 100.0, 480.0)
  assert not getattr(Plain, "_cv3d_attached", False)
  assert Plain().draw(None) == "drawn"


def test_attach_keeps_the_k9_road_while_no_frame_arrives(monkeypatch):
  stream = StubStream()
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: stream)
  renderer = type("R", (Renderer,), {})
  c.attach(renderer, 392.0, 1552.0, 480.0)
  assert renderer._cv3d_attached is True
  assert stream.started is True
  inst = renderer()
  inst._k9l_draw_road(None)
  assert inst.roads == 1
  assert inst._k9_cam_proj is None


def test_a_failing_texture_falls_back_and_throttles(monkeypatch):
  frame = c.Frame(b"\x00" * (4 * 2 * 3), 4, 2, 1, 0.0, 10)
  stream = StubStream([frame])
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: stream)

  class BadTexture:
    def __init__(self, stream):
      self.failures = 0

    def draw(self, *a, **k):
      raise RuntimeError("texture upload failed")

    def record_failure(self, exc):
      self.failures += 1

  monkeypatch.setattr(c, "CenterTexture", BadTexture)
  renderer = type("R", (Renderer,), {})
  tex = c.attach(renderer, 392.0, 1552.0, 480.0)
  inst = renderer()
  for _ in range(4):
    inst._k9l_draw_road(None)
  assert inst.roads == 4          # every frame still drew the normal road
  assert tex.failures == 4        # and the failure was reported, not raised


def test_camera_view_helper_reads_numbers_and_digits():
  assert c.camera_view_takes_the_road(types.SimpleNamespace(camera_view_mode=4))
  assert c.camera_view_takes_the_road(types.SimpleNamespace(camera_view_mode="3"))
  assert not c.camera_view_takes_the_road(types.SimpleNamespace(camera_view_mode=1))
  assert not c.camera_view_takes_the_road(types.SimpleNamespace(camera_view_mode="default"))
  assert not c.camera_view_takes_the_road(types.SimpleNamespace())
  assert not c.camera_view_takes_the_road(None)
  assert not c.camera_view_takes_the_road(types.SimpleNamespace(camera_view_mode=float("inf")))


class RecordingTexture:
  """CenterTexture replacement: counts how often the 3D picture was drawn."""

  def __init__(self, stream):
    self.draws = 0
    self.failures = 0
    self.calls = []

  def draw(self, *a, **k):
    self.draws += 1
    self.calls.append(a)
    return True

  def record_failure(self, exc):
    self.failures += 1


def _attach_with_a_live_frame(monkeypatch):
  frame = c.Frame(bytes(4 * 2 * 3), 4, 2, 1, 0.0, 10)
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: StubStream([frame]))
  monkeypatch.setattr(c, "CenterTexture", RecordingTexture)
  renderer = type("R", (Renderer,), {})
  return renderer, c.attach(renderer, 392.0, 1552.0, 480.0)


def test_camera_view_modes_hand_the_road_to_the_renderer(monkeypatch):
  # 대감님 12-13 "일반카메라 안 뜬다": 2=일반, 3=광각, 4=속도 자동 에서는 3D 앱 영상이
  # 도로를 차지하면 안 되고, 원래 렌더러가 카메라(없으면 3D 도로)를 그린다.
  renderer, tex = _attach_with_a_live_frame(monkeypatch)
  inst = renderer()
  for mode in (2, 3, 4):
    inst._k9l_draw_road(types.SimpleNamespace(camera_view_mode=mode))
  assert inst.roads == 3
  assert tex.draws == 0


def test_every_other_view_keeps_the_3d_picture(monkeypatch):
  renderer, tex = _attach_with_a_live_frame(monkeypatch)
  inst = renderer()
  for state in (types.SimpleNamespace(camera_view_mode=0), types.SimpleNamespace(camera_view_mode=1),
                types.SimpleNamespace(camera_view_mode=9), types.SimpleNamespace(), None):
    inst._k9l_draw_road(state)
  assert tex.draws == 5
  assert inst.roads == 0


def test_a_camera_view_that_raises_falls_back_to_the_3d_picture(monkeypatch):
  calls = []

  class Boom(Renderer):
    def _k9l_draw_road(self, state):
      calls.append(state)
      raise RuntimeError("renderer broke")

  frame = c.Frame(bytes(4 * 2 * 3), 4, 2, 1, 0.0, 10)
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: StubStream([frame]))
  monkeypatch.setattr(c, "CenterTexture", RecordingTexture)
  renderer = type("B", (Boom,), {})
  tex = c.attach(renderer, 392.0, 1552.0, 480.0)
  inst = renderer()
  inst._k9l_draw_road(types.SimpleNamespace(camera_view_mode=2))
  assert tex.draws == 1        # 카메라 경로가 터지면 3D 영상으로 화면을 지킨다
  assert len(calls) == 1       # 원래 렌더러를 두 번 부르지 않는다(같은 예외가 또 난다)


def test_a_camera_view_that_raises_without_a_3d_frame_does_not_raise(monkeypatch):
  calls = []

  class Boom(Renderer):
    def _k9l_draw_road(self, state):
      calls.append(state)
      raise RuntimeError("renderer broke")

  class BadTexture(RecordingTexture):
    def draw(self, *a, **k):
      raise RuntimeError("texture upload failed")

  frame = c.Frame(bytes(4 * 2 * 3), 4, 2, 1, 0.0, 10)
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: StubStream([frame]))
  monkeypatch.setattr(c, "CenterTexture", BadTexture)
  renderer = type("C", (Boom,), {})
  tex = c.attach(renderer, 392.0, 1552.0, 480.0)
  renderer()._k9l_draw_road(types.SimpleNamespace(camera_view_mode=3))   # must not raise
  assert len(calls) == 1
  assert tex.failures == 1


def test_attach_is_idempotent(monkeypatch):
  stream = StubStream()
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: stream)
  renderer = type("R", (Renderer,), {})
  c.attach(renderer, 392.0, 1552.0, 480.0)
  first = renderer._k9l_draw_road
  c.attach(renderer, 392.0, 1552.0, 480.0)
  assert renderer._k9l_draw_road is first


def test_rotate_rgb_turns_the_portrait_stream_into_landscape():
  np = __import__("pytest").importorskip("numpy")
  # 2 wide x 1 tall RGB with distinct pixels, as a (1, 2, 3) image
  rgb = bytes([1, 2, 3, 4, 5, 6])
  out, w, h = c.rotate_rgb(rgb, 2, 1, 270)
  assert (w, h) == (1, 2)
  arr = np.frombuffer(out, dtype=np.uint8).reshape(h, w, 3)
  assert arr[0, 0].tolist() == [4, 5, 6]
  assert arr[1, 0].tolist() == [1, 2, 3]


# 2026-12-20 (준이님 "위에까지 화면채우는건 안됨"): the HUD draws the K9 road inside the res scene transform
# (translate y=K9R_SCENE_DY, scale K9R_SCENE_S about the left edge of the scene); the CV3D video must cover
# screen y 0..480 (the top / bottom 33 px bands were empty before).
K9R_SCENE_S = 0.8620689655172414
K9R_SCENE_DY = 33.12


class ResRenderer(Renderer):
  k9_hud_res = True


def test_res_scene_dest_rect_maps_to_full_screen_height(monkeypatch):
  frame = c.Frame(bytes(4 * 2 * 3), 4, 2, 1, 0.0, 10)
  monkeypatch.setattr(c, "CenterStream", lambda *a, **k: StubStream([frame]))
  monkeypatch.setattr(c, "CenterTexture", RecordingTexture)
  cls = type("ResAttached", (ResRenderer,), {})
  tex = c.attach(cls, 392.0, 1552.0, 480.0)
  inst = cls()
  inst._k9l_draw_road(types.SimpleNamespace(camera_view_mode=0))
  assert tex.draws == 1 and inst.roads == 0
  x, y, w, h = tex.calls[-1]
  assert (x, w) == (392.0, 1160.0)
  assert y == pytest.approx(-K9R_SCENE_DY / K9R_SCENE_S)
  assert h == pytest.approx(480.0 / K9R_SCENE_S)
  # through the _k9l_draw_hud res transform (screen = dy + k*y): top row 0, bottom row 480
  assert K9R_SCENE_DY + K9R_SCENE_S * y == pytest.approx(0.0, abs=1e-6)
  assert K9R_SCENE_DY + K9R_SCENE_S * (y + h) == pytest.approx(480.0, abs=1e-6)


def test_non_res_dest_rect_is_the_design_box(monkeypatch):
  renderer, tex = _attach_with_a_live_frame(monkeypatch)
  inst = renderer()   # no k9_hud_res: design coords are screen coords
  inst._k9l_draw_road(types.SimpleNamespace(camera_view_mode=0))
  assert tex.calls[-1] == (392.0, 0.0, 1160.0, 480.0)
