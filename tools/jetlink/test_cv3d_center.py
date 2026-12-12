"""carrot-vision3d centre panel: crop maths, frame parsing and the safe HUD hook.

Nothing here needs raylib, PyAV or a network: the stream is replaced by a stub so the
tests cover the contract the HUD relies on — a missing or broken phone stream must leave
the normal K9 road on screen and must never raise through the renderer.
"""
import struct
import sys
from pathlib import Path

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
