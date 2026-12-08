"""carrot-vision3d(당근 3D / TURZX 앱) 프레임을 젯슨 외부 HUD 가운데에 받아 그린다.

전송 규약 (APK `assets/comma/cv3d-comma.sh` 안의 cv3d_comma.py 와 같은 것)
  1. 폰 앱이 젯슨 TCP 7790 으로 접속한다.
  2. 젯슨(수신기)이 먼저 b'CV3D-JETSON 1\\n' 를 보낸다.
  3. 폰이 JSON 한 줄을 보낸다.  예: {"cv3d":1,"w":462,"h":1920,...}
  4. 이후 프레임마다  struct '>4sIIQ'  (magic b'CVF1', length, flags, capture_ms)
     flags 상위 바이트 = 폰이 보낸 fps, payload = H.264 Annex-B access unit.

폰이 그리는 화면은 패널과 같은 portrait 규격(가로 1920 x 세로 462 를 90도 돌린 형태)이다.
그래서 디코드한 프레임을 세워서(landscape) 쓰고, HUD 가운데 사각형에 cover 로 잘라 넣는다.

이 모듈은 raylib 없이도 동작한다(수신/디코드/미리보기 저장). raylib 그리기는 draw_scene_to_rect()
에서만 쓰고 그때 import 한다.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import socket
import struct
import threading
import time

MAGIC = b"CVF1"
HEADER = struct.Struct(">4sIIQ")     # magic, payload bytes, flags(fps << 8), capture ms
MAX_FRAME = 2 << 20                  # cv3d_comma.py 와 같은 상한 (2 MiB)
HELLO = b"CV3D-JETSON 1\n"           # 수신기가 먼저 말한다 (폰 앱은 이 순서를 기대한다)
DEFAULT_PORT = 7790
STALE_S = 3.0                        # 이보다 오래된 프레임은 쓰지 않는다 (폰이 끊긴 상태)
ROTATE_ENV = "CV3D_ROTATE"           # 270(기본) / 90 / 0 — 화면이 거꾸로면 90 으로 바꾼다


class Frame:
  """디코드해서 landscape 로 세운 RGB 프레임 하나 (불변)."""

  __slots__ = ("rgb", "width", "height", "sequence", "received_at", "fps")

  def __init__(self, rgb, width, height, sequence, received_at, fps):
    self.rgb = rgb
    self.width = width
    self.height = height
    self.sequence = sequence
    self.received_at = received_at
    self.fps = fps


def rotate_rgb(rgb, width: int, height: int, degrees: int):
  """(height, width, 3) uint8 을 degrees 만큼 돌린다. numpy 없이 bytes 로도 되게 두 가지 경로."""
  try:
    import numpy as np
  except ImportError:                                  # 젯슨 venv 에는 numpy 가 있다
    return rgb, width, height
  arr = np.frombuffer(rgb, dtype=np.uint8).reshape(height, width, 3)
  if degrees % 360 == 90:
    arr = np.rot90(arr, k=3)                           # 시계 방향 90도
  elif degrees % 360 == 180:
    arr = np.rot90(arr, k=2)
  elif degrees % 360 == 270:
    arr = np.rot90(arr, k=1)
  arr = np.ascontiguousarray(arr)
  h, w = arr.shape[:2]
  return arr.tobytes(), w, h


def cover_source_rect(src_w: int, src_h: int, dst_w: float, dst_h: float, align_x: float = .5):
  """dest 를 꽉 채우는(cover) 원본 잘라내기 사각형 (raylib draw_texture_pro 의 source)."""
  if src_w <= 0 or src_h <= 0 or dst_w <= 0 or dst_h <= 0:
    return (0.0, 0.0, float(max(src_w, 0)), float(max(src_h, 0)))
  scale = max(dst_w / src_w, dst_h / src_h)
  view_w = min(float(src_w), dst_w / scale)
  view_h = min(float(src_h), dst_h / scale)
  x = (src_w - view_w) * min(max(align_x, 0.0), 1.0)
  return (x, (src_h - view_h) * .5, view_w, view_h)


class _Decoder:
  """Annex-B H.264 access unit -> RGB 프레임."""

  def __init__(self, rotate: int):
    import av
    self._av = av
    self.codec = av.CodecContext.create("h264", "r")
    self.rotate = rotate
    self.errors = 0

  def reset(self):
    try:
      self.codec.close()
    except Exception:
      pass
    self.codec = self._av.CodecContext.create("h264", "r")

  def decode(self, payload: bytes):
    """마지막으로 완성된 프레임(들)을 돌려준다. 없으면 None."""
    out = None
    try:
      packet = self._av.Packet(payload)
      for frame in self.codec.decode(packet):
        arr = frame.to_ndarray(format="rgb24")
        h, w = arr.shape[:2]
        rgb = arr.tobytes()
        rgb, w, h = rotate_rgb(rgb, w, h, self.rotate)
        out = (rgb, w, h)
    except Exception:
      self.errors += 1
      if self.errors % 50 == 1:                        # 조용히 계속 (한 프레임 깨져도 화면만 잃는다)
        self.reset()
    return out


class CenterStream:
  """폰 한 대를 받는 TCP 수신기. 최신 프레임만 보관한다 (화면은 lag 을 쌓지 않는다)."""

  def __init__(self, port: int = DEFAULT_PORT, host: str = "0.0.0.0", log=print, rotate: int | None = None):
    self.port = int(port)
    self.host = host
    self.log = log
    self.rotate = int(os.environ.get(ROTATE_ENV, "270")) if rotate is None else int(rotate)
    self._lock = threading.Lock()
    self._frame: Frame | None = None
    self._sequence = 0
    self._stop = threading.Event()
    self._server: socket.socket | None = None
    self._client: socket.socket | None = None
    self._thread: threading.Thread | None = None
    self._decoder: _Decoder | None = None
    self.peer = None
    self.connected = False
    self.received = 0
    self.decoded = 0
    self.last_error = ""

  # ---- 수명
  def start(self):
    self._decoder = _Decoder(self.rotate)
    self._thread = threading.Thread(target=self._serve, name="cv3d-center", daemon=True)
    self._thread.start()
    self._udp_thread = threading.Thread(target=self._discover_and_connect, name="cv3d-udp", daemon=True)
    self._udp_thread.start()
    return self

  def close(self):
    self._stop.set()
    for sock in (self._client, self._server):
      try:
        if sock is not None:
          sock.close()
      except OSError:
        pass
    if self._thread is not None:
      self._thread.join(timeout=2.)

  # ---- 상태
  def latest(self, max_age: float = STALE_S) -> Frame | None:
    with self._lock:
      frame = self._frame
    if frame is None or time.monotonic() - frame.received_at > max_age:
      return None
    return frame

  def status(self) -> dict:
    frame = self.latest()
    with self._lock:
      raw = self._frame
    return {"port": self.port, "peer": self.peer, "connected": self.connected, "received": self.received,
            "decoded": self.decoded, "seq": raw.sequence if raw else None,
            "age_s": round(time.monotonic() - raw.received_at, 2) if raw else None,
            "size": f"{frame.width}x{frame.height}" if frame else None, "error": self.last_error,
            "rotate": self.rotate}

  # ---- 서버
  def _serve(self):
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
      server.bind((self.host, self.port))
    except OSError as exc:
      self.last_error = f"bind {self.host}:{self.port}: {exc}"
      self.log(f"cv3d: {self.last_error}")
      return
    server.listen(2)
    server.settimeout(.5)
    self._server = server
    self.log(f"cv3d: listening on {self.host}:{self.port} (rotate {self.rotate})")
    while not self._stop.is_set():
      try:
        client, addr = server.accept()
      except socket.timeout:
        continue
      except OSError:
        break
      self.peer = f"{addr[0]}:{addr[1]}"
      self.log(f"cv3d: phone connected from {self.peer}")
      try:
        self._session(client)
      except Exception as exc:                        # 연결 하나가 끝나도 수신기는 계속 돈다
        self.last_error = f"{type(exc).__name__}: {exc}"
        self.log(f"cv3d: session ended ({self.last_error})")
      finally:
        self.connected = False
        try:
          client.close()
        except OSError:
          pass
        self._client = None
        self.log("cv3d: phone disconnected")

  def _session(self, client: socket.socket):
    self._client = client
    client.settimeout(10.)
    client.sendall(HELLO)
    reader = client.makefile("rb", buffering=64 * 1024)
    hello = json.loads((reader.readline(512) or b"{}").decode("utf-8", "replace") or "{}")
    if hello.get("cv3d") != 1:
      raise ValueError(f"not the carrot-vision3d app: {hello}")
    self.connected = True
    client.settimeout(None)
    self.log(f"cv3d: handshake {hello}")
    while not self._stop.is_set():
      header = reader.read(HEADER.size)
      if len(header) != HEADER.size:
        return
      magic, length, flags, capture_ms = HEADER.unpack(header)
      if magic != MAGIC or not 0 < length <= MAX_FRAME:
        raise ValueError(f"bad frame header magic={magic!r} length={length}")
      payload = reader.read(length)
      if len(payload) != length:
        return
      fps = (flags >> 8) & 0xFF
      self.received += 1
      decoded = self._decoder.decode(payload)
      if decoded is None:
        continue
      rgb, width, height = decoded
      self._sequence += 1
      self.decoded += 1
      with self._lock:
        self._frame = Frame(rgb, width, height, self._sequence, time.monotonic(), fps or 10)

  def _discover_and_connect(self):
    import selectors
    sel = selectors.DefaultSelector()
    socks = []
    for p in (7790, 7791, 7792, 7795):
      u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
      u.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
      try:
        u.bind(("", p))
        u.setblocking(False)
        sel.register(u, selectors.EVENT_READ)
        socks.append(u)
      except OSError:
        u.close()
    self.log(f"cv3d: udp discovery listening on {[s.getsockname()[1] for s in socks]}")
    try:
      while not self._stop.is_set():
        for key, _ in sel.select(timeout=.5):
          try:
            data, addr = key.fileobj.recvfrom(512)
          except OSError:
            continue
          msg = data.decode("utf-8", "replace").strip()
          if not msg.startswith("CV3D-SENDER"):
            continue
          parts = msg.split()
          port = int(parts[2]) if len(parts) >= 3 and parts[2].isdigit() else self.port
          if self.connected or self._client is not None:
            continue
          self.peer = f"{addr[0]}:{port}"
          self.log(f"cv3d: udp beacon {msg!r} from {addr[0]} -> connecting {self.peer}")
          try:
            client = socket.create_connection((addr[0], port), timeout=3.)
            client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            self._session(client)
          except Exception as exc:
            self.last_error = f"{type(exc).__name__}: {exc}"
            self.log(f"cv3d: udp connect ended ({self.last_error})")
          finally:
            self.connected = False
            if self._client is not None:
              try:
                self._client.close()
              except OSError:
                pass
              self._client = None
    finally:
      for s in socks:
        try:
          sel.unregister(s)
        except Exception:
          pass
        s.close()
      sel.close()


# ---- raylib 쪽 (HUD 렌더러에서 호출)
class CenterTexture:
  """최신 프레임을 raylib 텍스처로 올리고 HUD 가운데 사각형에 그린다."""

  def __init__(self, stream: CenterStream):
    self.stream = stream
    self._texture = None
    self._sequence = -1
    self._log = stream.log

  def _update(self, frame: Frame):
    import raylib as rl
    if self._texture is None or self._texture.width != frame.width or self._texture.height != frame.height:
      if self._texture is not None:
        rl.unload_texture(self._texture)
      image = rl.gen_image_color(frame.width, frame.height, rl.BLACK)
      self._texture = rl.load_texture_from_image(image)
      rl.unload_image(image)
    rl.update_texture(self._texture, rl.ffi.cast("void *",
                                                 rl.ffi.from_buffer("unsigned char[]", frame.rgb)))
    self._sequence = frame.sequence
    return self._texture

  def draw(self, x: float, y: float, width: float, height: float, align_x: float = .5) -> bool:
    """가운데 사각형에 cover 로 그린다. 프레임이 없으면 False (호출한 쪽이 원래 화면을 그린다)."""
    frame = self.stream.latest()
    if frame is None:
      return False
    import raylib as rl
    texture = self._update(frame)
    sx, sy, sw, sh = cover_source_rect(frame.width, frame.height, width, height, align_x)
    source = rl.Rectangle(sx, sy, sw, sh)
    dest = rl.Rectangle(x, y, width, height)
    rl.draw_texture_pro(texture, source, dest, rl.Vector2(0, 0), 0.0, rl.WHITE)
    return True

  def close(self):
    if self._texture is not None:
      import raylib as rl
      rl.unload_texture(self._texture)
      self._texture = None


def preview_png(frame: Frame, path: Path, canvas=(1920, 480), scene=(392.0, 1552.0)):
  """젯슨 없이 결과를 눈으로 보는용: 1920x480 캔버스 가운데에 cover 로 잘라 그린 PNG."""
  import numpy as np
  from PIL import Image
  cw, ch = canvas
  out = np.zeros((ch, cw, 3), dtype=np.uint8)
  out[:, :] = (6, 8, 14)
  out[:, int(scene[0]):int(scene[1])] = (18, 24, 36)
  src = Image.frombytes("RGB", (frame.width, frame.height), frame.rgb)
  sw, sh = scene[1] - scene[0], float(ch)
  scale = max(sw / frame.width, sh / frame.height)
  view_w = min(frame.width, int(round(sw / scale)))
  view_h = min(frame.height, int(round(sh / scale)))
  left = (frame.width - view_w) // 2
  top = (frame.height - view_h) // 2
  crop = src.crop((left, top, left + view_w, top + view_h)).resize((int(sw), ch), Image.BILINEAR)
  out[:, int(scene[0]):int(scene[1])] = np.asarray(crop)
  Image.fromarray(out).save(path)


def main():
  parser = argparse.ArgumentParser(description="carrot-vision3d(turzx) 수신기 단독 시험")
  parser.add_argument("--port", type=int, default=DEFAULT_PORT)
  parser.add_argument("--rotate", type=int, default=None)
  parser.add_argument("--save", type=Path, help="디코드한 프레임을 PNG 로 남길 폴더 (예: /tmp/cv3d)")
  parser.add_argument("--seconds", type=float, default=0., help="0 = 계속, 아니면 그 시간 뒤 종료")
  args = parser.parse_args()
  log = lambda m: print(time.strftime("%H:%M:%S"), m, flush=True)
  stream = CenterStream(args.port, log=log, rotate=args.rotate).start()
  started = time.monotonic()
  last_seq = -1
  try:
    while args.seconds <= 0 or time.monotonic() - started < args.seconds:
      time.sleep(.5)
      frame = stream.latest()
      if frame is not None and frame.sequence != last_seq:
        last_seq = frame.sequence
        log(f"frame {frame.sequence} {frame.width}x{frame.height} fps={frame.fps}")
        if args.save:
          args.save.mkdir(parents=True, exist_ok=True)
          preview_png(frame, args.save / f"center-{frame.sequence:06d}.png")
  except KeyboardInterrupt:
    pass
  finally:
    log(json.dumps(stream.status(), ensure_ascii=False))
    stream.close()


if __name__ == "__main__":
  main()


def attach(renderer_cls, x0: float = 392.0, x1: float = 1552.0, height: float = 480.0):
  """HealthRenderer._k9l_draw_road 를 turzx 3D 가운데 영상으로 안전하게 감싼다."""
  if getattr(renderer_cls, "_cv3d_attached", False):
    return
  orig_draw = getattr(renderer_cls, "_k9l_draw_road", None)
  if orig_draw is None:
    return
  stream = CenterStream().start()
  tex = CenterTexture(stream)
  width = float(x1 - x0)
  h = float(height)

  def _wrapped_draw_road(self, state):
    try:
      if tex.draw(float(x0), 0.0, width, h):
        return
    except Exception:
      pass
    return orig_draw(self, state)

  renderer_cls._k9l_draw_road = _wrapped_draw_road
  renderer_cls._cv3d_attached = True
