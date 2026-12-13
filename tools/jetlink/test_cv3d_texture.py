"""Texture path of the centre 3D picture, against a fake pyray binding.

The HUD uses `pyray` (the cluster renderer's binding), which is not installed
here, so the calls the HUD makes are exercised here: the decoded frame is RGB24,
the texture is RGBA8, and the upload must therefore go through an opaque RGBA
staging buffer of width*height*4 bytes.
"""
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import cv3d_center as c


class FakeTexture:
  def __init__(self, width, height, fmt=7):
    self.id = 1
    self.width = width
    self.height = height
    self.format = fmt


class FakeFfi:
  @staticmethod
  def from_buffer(_type, data):
    return memoryview(data)

  @staticmethod
  def cast(_type, data):
    return data


def fake_raylib():
  """The subset of raylib 5.x that CenterTexture uses, recording every upload."""
  mod = type("raylib", (), {})()
  mod.ffi = FakeFfi
  mod.BLACK = (0, 0, 0, 255)
  mod.WHITE = (255, 255, 255, 255)
  mod.TextureFilter = type("TextureFilter", (), {"TEXTURE_FILTER_BILINEAR": 1})
  mod.Rectangle = lambda x, y, w, h: ("rect", x, y, w, h)
  mod.Vector2 = lambda x, y: ("vec", x, y)
  uploads = []
  mod.uploads = uploads

  def gen_image_color(w, h, color):
    return type("Image", (), {"width": w, "height": h, "format": 7, "data": None})()

  mod.gen_image_color = gen_image_color
  mod.load_texture_from_image = lambda image: FakeTexture(image.width, image.height, image.format)
  mod.unload_image = lambda image: None
  mod.unload_texture = lambda texture: None

  def update_texture(texture, pixels):
    uploads.append((texture.width, texture.height, bytes(pixels)))

  mod.update_texture = update_texture
  mod.draw_texture_pro = lambda *a, **k: None
  return mod


class Stream:
  def __init__(self, frame):
    self.frame = frame
    self.log = lambda *a, **k: None

  def latest(self, max_age=c.STALE_S):
    return self.frame


def test_upload_is_opaque_rgba_of_the_right_size(monkeypatch, tmp_path):
  np = pytest.importorskip("numpy")
  fake = fake_raylib()
  monkeypatch.setitem(sys.modules, "pyray", fake)
  monkeypatch.setenv("CV3D_DUMP_PATH", str(tmp_path / "first.png"))
  rgb = bytes([10, 20, 30, 40, 50, 60])          # 2x1 RGB24
  frame = c.Frame(rgb, 2, 1, 1, c.time.monotonic(), 10)
  tex = c.CenterTexture(Stream(frame))
  assert tex.draw(392.0, 0.0, 1160.0, 480.0) is True
  width, height, pixels = fake.uploads[-1]
  assert (width, height) == (2, 1)
  assert len(pixels) == 2 * 1 * 4                # RGBA8, not 3 bytes per pixel
  assert list(pixels) == [10, 20, 30, 255, 40, 50, 60, 255]
  assert tex._sequence == 1


def test_a_new_sequence_uploads_once_and_the_same_one_is_skipped(monkeypatch):
  pytest.importorskip("numpy")
  fake = fake_raylib()
  monkeypatch.setitem(sys.modules, "pyray", fake)
  monkeypatch.setenv("CV3D_DUMP", "0")
  frame = c.Frame(bytes(6), 2, 1, 1, c.time.monotonic(), 10)
  tex = c.CenterTexture(Stream(frame))
  tex.draw(0.0, 0.0, 10.0, 10.0)
  tex.draw(0.0, 0.0, 10.0, 10.0)
  assert len(fake.uploads) == 1


def test_bad_frame_size_is_refused_without_uploading(monkeypatch):
  pytest.importorskip("numpy")
  fake = fake_raylib()
  monkeypatch.setitem(sys.modules, "pyray", fake)
  frame = c.Frame(b"\x00" * 5, 2, 1, 1, c.time.monotonic(), 10)   # 5 bytes for 2x1x3
  tex = c.CenterTexture(Stream(frame))
  with pytest.raises(ValueError):
    tex.draw(0.0, 0.0, 10.0, 10.0)
  assert fake.uploads == []


def test_first_picture_is_saved_for_remote_inspection(monkeypatch, tmp_path):
  pytest.importorskip("numpy")
  pytest.importorskip("PIL")
  fake = fake_raylib()
  monkeypatch.setitem(sys.modules, "pyray", fake)
  target = tmp_path / "first.png"
  monkeypatch.setenv("CV3D_DUMP_PATH", str(target))
  frame = c.Frame(bytes(6), 2, 1, 1, c.time.monotonic(), 10)
  tex = c.CenterTexture(Stream(frame))
  tex.draw(392.0, 0.0, 1160.0, 480.0)
  assert target.is_file() and target.stat().st_size > 0
