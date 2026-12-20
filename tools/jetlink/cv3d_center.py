"""carrot-vision3d(당근 3D / TURZX 앱) 프레임을 젯슨 외부 HUD 가운데에 받아 그린다.

전송 규약 (APK `TurzxJetsonLink` / `assets/comma/cv3d-comma.sh` 호환)
  1. TCP 7790 연결 성립 (폰 -> 젯슨 서버 접속, 또는 젯슨 -> 폰 서버 능동 접속)
  2. 젯슨(수신기)이 먼저 b'CV3D-JETSON 1\\n' 를 보낸다.
  3. 폰이 JSON 한 줄을 보낸다.  예: {"cv3d":1,"w":462,"h":1920,"fps":15,"info":1}
  4. 이후 프레임마다  struct '>4sIIQ'  (magic b'CVF1', length, flags, capture_ms)
     flags 상위 바이트 = 폰이 보낸 fps, payload = H.264 Annex-B access unit.

폰이 그리는 화면은 패널과 같은 portrait 규격(가로 1920 x 세로 462 를 90도 돌린 형태)이다.
그래서 디코드한 프레임을 세워서(landscape) 쓰고, HUD 가운데 사각형에 cover 로 잘라 넣는다.

이 모듈은 raylib 없이도 동작한다(수신/디코드/미리보기 저장). raylib 그리기는 draw_scene_to_rect()
에서만 쓰고 그때 import 한다.
"""
from __future__ import annotations

import argparse
import errno
import ipaddress
import json
import os
from pathlib import Path
import selectors
import socket
import struct
import subprocess
import threading
import time

MAGIC = b"CVF1"
HEADER = struct.Struct(">4sIIQ")     # magic, payload bytes, flags(fps << 8), capture ms
MAX_FRAME = 2 << 20                  # cv3d_comma.py 와 같은 상한 (2 MiB)
HELLO = b"CV3D-JETSON 1\n"           # 수신기가 먼저 말한다 (폰 앱은 이 순서를 기대한다)
DEFAULT_PORT = 7790
STALE_S = 3.0                        # 이보다 오래된 프레임은 쓰지 않는다 (폰이 끊긴 상태)
IDLE_TIMEOUT_S = 15.0                # 데이터 무응답 시 반열림 소켓 정리 후 재접속
ROTATE_ENV = "CV3D_ROTATE"           # 270(기본) / 90 / 0 — 화면이 거꾸로면 90 으로 바꾼다
PEERS_ENV = "CV3D_PEERS"             # 쉼표 구분 고정 카링킷/폰 IP (예: 10.95.213.50 또는 10.95.213.50:7790)
PEER_ENV = "CV3D_PEER"
SCAN_ENV = "CV3D_SCAN"               # "0" 이면 자동 서브넷 스캔 끔, 기본 "1"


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


def _parse_peers(raw: str | None, default_port: int) -> list[tuple[str, int]]:
  if not raw:
    return []
  out: list[tuple[str, int]] = []
  for item in raw.split(","):
    token = item.strip()
    if not token:
      continue
    if ":" in token:
      h, p = token.rsplit(":", 1)
      if p.isdigit():
        out.append((h.strip(), int(p)))
        continue
    out.append((token, default_port))
  return out


def _is_usable_lan_ip(ip_str: str) -> bool:
  try:
    addr = ipaddress.IPv4Address(ip_str)
  except ValueError:
    return False
  if addr.is_loopback or addr.is_link_local or addr.is_multicast or addr.is_unspecified:
    return False
  # Tailscale CGNAT (100.64.0.0/10) 는 자동 탐색에서 제외 (필요시 CV3D_PEERS 로 명시 가능)
  if addr in ipaddress.IPv4Network("100.64.0.0/10"):
    return False
  return True


def _local_ipv4_addrs() -> list[str]:
  ips: set[str] = set()
  try:
    out = subprocess.check_output(["ip", "-4", "-o", "addr", "show"], text=True, timeout=1.5)
    for line in out.splitlines():
      parts = line.split()
      if "inet" in parts:
        idx = parts.index("inet")
        if idx + 1 < len(parts):
          ip_only = parts[idx + 1].split("/")[0]
          if _is_usable_lan_ip(ip_only):
            ips.add(ip_only)
  except Exception:
    pass
  if not ips:
    try:
      s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
      s.connect(("8.8.8.8", 80))
      ip_only = s.getsockname()[0]
      s.close()
      if _is_usable_lan_ip(ip_only):
        ips.add(ip_only)
    except OSError:
      pass
  return sorted(ips)


def _arp_and_gateway_ips() -> list[str]:
  ips: list[str] = []
  seen: set[str] = set()
  # 1. 디폴트 게이트웨이 (핫스팟 환경에서는 폰/카링킷이 게이트웨이일 수 있다)
  try:
    for line in Path("/proc/net/route").read_text().splitlines()[1:]:
      cols = line.split()
      if len(cols) >= 3 and cols[1] == "00000000":
        gw_hex = cols[2]
        if len(gw_hex) == 8:
          gw = socket.inet_ntoa(struct.pack("<I", int(gw_hex, 16)))
          if _is_usable_lan_ip(gw) and gw not in seen:
            seen.add(gw)
            ips.append(gw)
  except Exception:
    pass
  # 2. ARP 이웃 캐시
  try:
    for line in Path("/proc/net/arp").read_text().splitlines()[1:]:
      cols = line.split()
      if len(cols) >= 4:
        ip_str, flags, mac = cols[0], cols[2], cols[3]
        if flags != "0x0" and mac != "00:00:00:00:00:00" and _is_usable_lan_ip(ip_str) and ip_str not in seen:
          seen.add(ip_str)
          ips.append(ip_str)
  except Exception:
    pass
  return ips


def _scan_port_24(local_ips: list[str], port: int, timeout: float = 0.35, batch_size: int = 32) -> list[str]:
  """로컬 /24 서브넷에서 TCP port 가 열린 호스트를 논블로킹으로 가볍게 찾는다."""
  own = set(local_ips)
  targets: list[str] = []
  seen_nets: set[str] = set()
  for lip in local_ips:
    net = ".".join(lip.split(".")[:3])
    if net in seen_nets:
      continue
    seen_nets.add(net)
    for host in range(1, 255):
      cand = f"{net}.{host}"
      if cand not in own:
        targets.append(cand)

  found: list[str] = []
  for i in range(0, len(targets), batch_size):
    chunk = targets[i:i + batch_size]
    sel = selectors.DefaultSelector()
    pending: dict[socket.socket, str] = {}
    for ip in chunk:
      s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
      s.setblocking(False)
      try:
        err = s.connect_ex((ip, port))
        if err == 0:
          found.append(ip)
          s.close()
        elif err in (errno.EINPROGRESS, errno.EALREADY, errno.EWOULDBLOCK):
          sel.register(s, selectors.EVENT_WRITE)
          pending[s] = ip
        else:
          s.close()
      except OSError:
        s.close()

    deadline = time.monotonic() + timeout
    while pending:
      rem = deadline - time.monotonic()
      if rem <= 0:
        break
      events = sel.select(timeout=rem)
      if not events:
        break
      for key, _ in events:
        s = key.fileobj
        ip = pending.pop(s, None)
        try:
          sel.unregister(s)
        except Exception:
          pass
        if ip is not None and s.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR) == 0:
          found.append(ip)
        try:
          s.close()
        except OSError:
          pass
    for s in list(pending.keys()):
      try:
        sel.unregister(s)
      except Exception:
        pass
      try:
        s.close()
      except OSError:
        pass
    sel.close()
    if found:
      return found
  return found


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
  """폰 한 대를 받는 TCP/UDP 수신기 + 능동 TCP 클라이언트. 최신 프레임만 보관한다."""

  def __init__(self, port: int = DEFAULT_PORT, host: str = "0.0.0.0", log=print,
               rotate: int | None = None, peers: list[tuple[str, int]] | None = None):
    self.port = int(port)
    self.host = host
    self.log = log
    self.rotate = int(os.environ.get(ROTATE_ENV, "270")) if rotate is None else int(rotate)
    env_peers = _parse_peers(os.environ.get(PEERS_ENV) or os.environ.get(PEER_ENV), self.port)
    self.peers: list[tuple[str, int]] = list(peers) if peers is not None else env_peers
    self.scan_enabled = os.environ.get(SCAN_ENV, "1").strip() != "0"

    self._lock = threading.Lock()
    self._session_lock = threading.Lock()
    self._frame: Frame | None = None
    self._sequence = 0
    self._stop = threading.Event()
    self._server: socket.socket | None = None
    self._client: socket.socket | None = None
    self._thread: threading.Thread | None = None
    self._udp_thread: threading.Thread | None = None
    self._active_thread: threading.Thread | None = None
    self._decoder: _Decoder | None = None
    self._last_good_peer: tuple[str, int] | None = None
    self.peer = None
    self.connected = False
    self.received = 0
    self.decoded = 0
    self.last_error = ""

  # ---- 수명
  def start(self):
    # PyAV 이 없는 환경이면 여기서 바로 실패시킨다(부르는 쪽이 HUD 를 그대로 두고 포기하게).
    self._decoder = _Decoder(self.rotate)
    self._thread = threading.Thread(target=self._serve, name="cv3d-center", daemon=True)
    self._thread.start()
    self._udp_thread = threading.Thread(target=self._discover_and_connect, name="cv3d-udp", daemon=True)
    self._udp_thread.start()
    self._active_thread = threading.Thread(target=self._active_connect_loop, name="cv3d-active", daemon=True)
    self._active_thread.start()
    return self

  def close(self):
    self._stop.set()
    for sock in (self._client, self._server):
      try:
        if sock is not None:
          sock.close()
      except OSError:
        pass
    for t in (self._thread, self._udp_thread, self._active_thread):
      if t is not None and t.is_alive():
        t.join(timeout=2.)

  # ---- 상태
  def latest(self, max_age: float = STALE_S) -> Frame | None:
    with self._lock:
      frame = self._frame
    if not self.connected or frame is None or time.monotonic() - frame.received_at > max_age:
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
            "rotate": self.rotate,
            "last_peer": f"{self._last_good_peer[0]}:{self._last_good_peer[1]}" if self._last_good_peer else None}

  # ---- 소켓 읽기 도우미 (타임아웃/중단 안전)
  def _recv_exact(self, sock: socket.socket, n: int, buf: bytearray) -> bytes | None:
    last_rx = time.monotonic()
    while len(buf) < n:
      if self._stop.is_set():
        return None
      try:
        chunk = sock.recv(max(4096, n - len(buf)))
      except socket.timeout:
        if time.monotonic() - last_rx > IDLE_TIMEOUT_S:
          raise TimeoutError("idle timeout")
        continue
      if not chunk:
        return None
      buf.extend(chunk)
      last_rx = time.monotonic()
    out = bytes(buf[:n])
    del buf[:n]
    return out

  def _recv_line(self, sock: socket.socket, buf: bytearray, max_len: int = 512) -> bytes | None:
    last_rx = time.monotonic()
    while True:
      nl = buf.find(b"\n")
      if nl != -1:
        line = bytes(buf[:nl + 1])
        del buf[:nl + 1]
        return line
      if len(buf) >= max_len:
        out = bytes(buf[:max_len])
        del buf[:max_len]
        return out
      if self._stop.is_set():
        return None
      try:
        chunk = sock.recv(512)
      except socket.timeout:
        if time.monotonic() - last_rx > 10.0:
          raise TimeoutError("handshake timeout")
        continue
      if not chunk:
        return None
      buf.extend(chunk)
      last_rx = time.monotonic()

  # ---- 공통 세션 실행 (중복 연결 방지)
  def _try_session(self, client: socket.socket, peer_label: str, source: str) -> bool:
    if not self._session_lock.acquire(blocking=False):
      try:
        client.close()
      except OSError:
        pass
      return False
    handshaked = False
    try:
      self.peer = peer_label
      self.log(f"cv3d: [{source}] connected {peer_label}")
      handshaked = self._session(client)
    except Exception as exc:
      self.last_error = f"{type(exc).__name__}: {exc}"
      self.log(f"cv3d: [{source}] session ended ({self.last_error})")
    finally:
      self.connected = False
      with self._lock:
        self._frame = None
      self._decoder = None
      try:
        client.close()
      except OSError:
        pass
      self._client = None
      self._session_lock.release()
      self.log(f"cv3d: [{source}] disconnected {peer_label}")
    return handshaked

  def _session(self, client: socket.socket) -> bool:
    self._client = client
    try:
      client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
      client.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)
    except OSError:
      pass
    client.settimeout(5.0)
    client.sendall(HELLO)
    buf = bytearray()
    line = self._recv_line(client, buf)
    if not line:
      return False
    hello = json.loads((line.decode("utf-8", "replace") or "{}").strip() or "{}")
    if hello.get("cv3d") != 1:
      raise ValueError(f"not the carrot-vision3d app: {hello}")
    self._decoder = _Decoder(self.rotate)
    with self._lock:
      self._frame = None
    self.connected = True
    self.last_error = ""
    self.log(f"cv3d: handshake {hello}")
    headers = misses = 0
    while not self._stop.is_set():
      header = self._recv_exact(client, HEADER.size, buf)
      if header is None:
        if headers == 0:
          self.log("cv3d: session closed before any frame header")
        return True
      magic, length, flags, capture_ms = HEADER.unpack(header)
      if magic != MAGIC or not 0 < length <= MAX_FRAME:
        raise ValueError(f"bad frame header magic={magic!r} length={length}")
      headers += 1
      if headers == 1:
        self.log(f"cv3d: first frame header len={length} flags=0x{flags:x} capture_ms={capture_ms}")
      payload = self._recv_exact(client, length, buf)
      if payload is None:
        return True
      fps = (flags >> 8) & 0xFF
      self.received += 1
      decoded = self._decoder.decode(payload)
      if decoded is None:
        misses += 1
        # decode failures are not fatal (one broken frame costs one picture), but the
        # journal has to show that frames arrived and why nothing was drawn.
        if misses in (1, 3, 10) or misses % 100 == 0:
          self.log(f"cv3d: decode miss {misses} (payload {length}B, decoder errors {self._decoder.errors})")
        continue
      rgb, width, height = decoded
      if not (0 < width <= 4096 and 0 < height <= 4096 and width * height <= 4096 * 2160 and len(rgb) == width * height * 3):
        self.last_error = "invalid RGB frame"
        continue
      self._sequence += 1
      self.decoded += 1
      if self._sequence == 1:
        self.log(f"cv3d: decoded frame {width}x{height} fps={fps or 10}")
      with self._lock:
        self._frame = Frame(rgb, width, height, self._sequence, time.monotonic(), fps or 10)
    return True

  # ---- 1. 기존 TCP 서버 (폰 -> 젯슨)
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
      self._try_session(client, f"{addr[0]}:{addr[1]}", "server")

  # ---- 2. 기존 UDP Discovery (CV3D-SENDER)
  def _discover_and_connect(self):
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
          self.log(f"cv3d: udp beacon {msg!r} from {addr[0]} -> connecting {addr[0]}:{port}")
          try:
            client = socket.create_connection((addr[0], port), timeout=3.)
          except Exception as exc:
            self.last_error = f"{type(exc).__name__}: {exc}"
            self.log(f"cv3d: udp connect failed ({self.last_error})")
            continue
          if self._try_session(client, f"{addr[0]}:{port}", "udp"):
            self._last_good_peer = (addr[0], port)
    finally:
      for s in socks:
        try:
          sel.unregister(s)
        except Exception:
          pass
        s.close()
      sel.close()

  # ---- 3. 능동 TCP 클라이언트 (젯슨 -> 카링킷 APK TCP 7790)
  def _candidate_peers(self, do_subnet_scan: bool) -> list[tuple[str, int]]:
    candidates: list[tuple[str, int]] = []
    seen: set[tuple[str, int]] = set()

    def add(ip: str, port: int):
      key = (ip, port)
      if key not in seen:
        seen.add(key)
        candidates.append(key)

    if self._last_good_peer is not None:
      add(*self._last_good_peer)
    for ip, port in self.peers:
      add(ip, port)
    for ip in _arp_and_gateway_ips():
      add(ip, self.port)
    if do_subnet_scan and self.scan_enabled:
      local_ips = _local_ipv4_addrs()
      for ip in _scan_port_24(local_ips, self.port):
        add(ip, self.port)
    return candidates

  def _active_connect_loop(self):
    self.log("cv3d: active client loop started" + (f" (peers={self.peers})" if self.peers else " (auto-discover)"))
    backoff = 2.0
    scan_tick = 0
    while not self._stop.is_set():
      if self.connected or self._client is not None:
        backoff = 2.0
        self._stop.wait(1.0)
        continue

      do_scan = (scan_tick % 3 == 0)
      scan_tick += 1
      candidates = self._candidate_peers(do_subnet_scan=do_scan)
      attempted_ok = False
      for ip, port in candidates:
        if self._stop.is_set() or self.connected or self._client is not None:
          break
        try:
          client = socket.create_connection((ip, port), timeout=1.2)
        except OSError:
          continue
        if self._try_session(client, f"{ip}:{port}", "active"):
          self._last_good_peer = (ip, port)
          backoff = 2.0
          attempted_ok = True
          break

      if attempted_ok:
        self._stop.wait(2.0)
      if not attempted_ok and not self._stop.is_set():
        self._stop.wait(backoff)
        backoff = min(backoff * 1.5, 12.0)


# ---- raylib 쪽 (HUD 렌더러에서 호출)
def _rl():
  """HUD 가 실제로 쓰는 raylib 바인딩은 클러스터 렌더러와 같은 `pyray` 다.

  (pip 의 `raylib` CFFI 패키지는 심볼이 달라 `gen_image_color` 조차 없다 — 2026-12-12
  젯슨 journal: "module 'raylib' has no attribute 'gen_image_color'". 렌더러와 같은
  모듈을 써야 텍스처·GL 상태도 한 쪽으로 모인다.)
  """
  import pyray
  return pyray


class CenterTexture:
  """최신 프레임을 raylib 텍스처로 올리고 HUD 가운데 사각형에 그린다."""

  def __init__(self, stream: CenterStream):
    self.stream = stream
    self._texture = None
    self._sequence = -1
    self._log = stream.log
    self._rgba = None
    self._failures = 0
    self._retry_at = 0.0
    self._last_log_at = float('-inf')
    self._dumped = False

  def _update(self, frame: Frame):
    rl = _rl()
    import numpy as np
    if not (0 < frame.width <= 4096 and 0 < frame.height <= 4096 and frame.width * frame.height <= 4096 * 2160):
      raise ValueError("invalid frame dimensions")
    if len(frame.rgb) != frame.width * frame.height * 3:
      raise ValueError("invalid RGB24 buffer size")
    recreate = self._texture is None or self._texture.width != frame.width or self._texture.height != frame.height
    if not recreate and self._sequence == frame.sequence:
      return self._texture
    rgba_format = int(getattr(rl, "PIXELFORMAT_UNCOMPRESSED_R8G8B8A8", 7))  # RGBA8
    shape = (frame.height, frame.width, 4)
    if self._rgba is None or self._rgba.shape != shape:
      self._rgba = np.empty(shape, dtype=np.uint8)
      self._rgba[:, :, 3] = 255
    self._rgba[:, :, :3] = np.frombuffer(frame.rgb, dtype=np.uint8).reshape(frame.height, frame.width, 3)
    try:
      ptr = rl.ffi.cast("void *", rl.ffi.from_buffer("const unsigned char[]", self._rgba))
    except (TypeError, BufferError):                    # numpy 버퍼를 cffi 가 못 받는 빌드면 한 번 복사
      ptr = rl.ffi.cast("void *", rl.ffi.from_buffer("const unsigned char[]", self._rgba.tobytes()))
    if recreate:
      texture = None
      try:
        image = rl.gen_image_color(frame.width, frame.height, rl.BLACK)
        try:
          if image.format != rgba_format or image.width != frame.width or image.height != frame.height:
            raise RuntimeError("unexpected image format or size")
          texture = rl.load_texture_from_image(image)
        finally:
          rl.unload_image(image)
        if not texture.id or texture.format != rgba_format or texture.width != frame.width or texture.height != frame.height:
          raise RuntimeError("RGBA8 texture allocation failed")
        rl.update_texture(texture, ptr)
      except Exception:
        if texture is not None and texture.id:
          rl.unload_texture(texture)
        raise
      # Commit only after allocation and synchronous upload call succeed.
      old = self._texture
      self._texture = texture
      self._sequence = frame.sequence
      if old is not None:
        rl.unload_texture(old)
    else:
      if self._texture.format != rgba_format:
        raise RuntimeError("unexpected texture format")
      rl.update_texture(self._texture, ptr)
      self._sequence = frame.sequence
    return self._texture

  def draw(self, x: float, y: float, width: float, height: float, align_x: float = .5) -> bool:
    """가운데 사각형에 cover 로 그린다. 프레임이 없으면 False (호출한 쪽이 원래 화면을 그린다)."""
    if time.monotonic() < self._retry_at:
      return False
    frame = self.stream.latest()
    if frame is None:
      return False
    rl = _rl()
    texture = self._update(frame)
    sx, sy, sw, sh = cover_source_rect(frame.width, frame.height, width, height, align_x)
    source = rl.Rectangle(sx, sy, sw, sh)
    dest = rl.Rectangle(x, y, width, height)
    rl.draw_texture_pro(texture, source, dest, rl.Vector2(0, 0), 0.0, rl.WHITE)
    self._failures = 0
    if not self._dumped:
      self._dumped = True
      self._dump(frame)
    return True

  def _dump(self, frame: Frame) -> None:
    """세션 첫 프레임을 /dev/shm 에 PNG 로 하나 남긴다(원격 확인용). 실패해도 화면엔 영향 없다."""
    if os.environ.get("CV3D_DUMP", "1").strip() == "0":
      return
    try:
      path = Path(os.environ.get("CV3D_DUMP_PATH", "/dev/shm/cv3d-center-first.png"))
      preview_png(frame, path)
      self._log(f"cv3d: first centre frame saved {path} {frame.width}x{frame.height}")
    except Exception as exc:
      self._log(f"cv3d: centre frame dump skipped ({type(exc).__name__})")

  def record_failure(self, exc):
    now = time.monotonic()
    self._failures += 1
    if now - self._last_log_at >= 5.0:
      self._last_log_at = now
      self._log(f"cv3d: render failed ({type(exc).__name__}): {exc}")
    if self._failures >= 3:
      self._retry_at = now + 5.0
      self._failures = 0

  def close(self):
    self._rgba = None
    if self._texture is not None:
      rl = _rl()
      rl.unload_texture(self._texture)
      self._texture = None
      self._sequence = -1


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
  parser.add_argument("--peer", action="append", default=None, help="직접 접속할 폰/카링킷 IP[:PORT] (반복 지정 가능)")
  parser.add_argument("--save", type=Path, help="디코드한 프레임을 PNG 로 남길 폴더 (예: /tmp/cv3d)")
  parser.add_argument("--seconds", type=float, default=0., help="0 = 계속, 아니면 그 시간 뒤 종료")
  args = parser.parse_args()
  log = lambda m: print(time.strftime("%H:%M:%S"), m, flush=True)
  peers = _parse_peers(",".join(args.peer), args.port) if args.peer else None
  stream = CenterStream(args.port, log=log, rotate=args.rotate, peers=peers).start()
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


# 클러스터 렌더러와 같은 카메라 모드 판정을 쓴다 (cluster_config: 2 = 일반 카메라,
# 3 = 광각, 4 = 속도 자동). 클러스터 모듈 없이 이 파일만 시험하는 환경에서는 숫자로 본다.
try:
  from cluster_config import cluster_camera_view_is_road_camera as _cluster_road_camera
except Exception:                                    # 젯슨 HUD 는 클러스터 모듈과 함께 뜬다
  _cluster_road_camera = None

ROAD_CAMERA_VIEW_MODES = (2, 3, 4)


def camera_view_takes_the_road(state) -> bool:
  """ClusterHudCameraViewMode 가 2/3/4(일반·광각·자동 카메라)면 참.

  대감님 2026-12-13 "일반카메라 안 뜨는 것": 이 모드에서 렌더러는 도로 영역에
  카메라 화면을 그린다(_k9_cam_background). 카메라 프레임이 없거나 offroad 면 그쪽이
  스스로 3D 도로로 돌아가므로, 3D 앱 영상보다 카메라가 먼저다.
  """
  mode = getattr(state, "camera_view_mode", None)
  if mode is None:
    return False
  if _cluster_road_camera is not None:
    try:
      return bool(_cluster_road_camera(mode))
    except Exception:
      return False
  try:
    return int(mode) in ROAD_CAMERA_VIEW_MODES
  except (TypeError, ValueError, OverflowError):
    return False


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
  cam_error_at = [0.0]
  # 2026-12-20 (준이님 "위에까지 화면채우는건 안됨"): the K9 road is drawn inside the res scene transform
  # (translate(K9L_SCENE_X0, K9R_SCENE_DY) then scale(K9R_SCENE_S) about the scene's left edge; see
  # _k9l_draw_hud). A dest rect at design y 0..height therefore landed on screen y dy..dy+k*height
  # (33..447 of 480) and the top and bottom 33 px bands were never covered by the 3D video. The dest rect
  # now uses the design coordinates that map to the full screen height 0..height under that transform
  # (design y = -dy/k, height = height/k); without the res scene (k9_hud_res False) design = screen.
  road_globals = getattr(orig_draw, "__globals__", {})
  try:
    res_s = float(road_globals.get("K9R_SCENE_S", 1.0) or 1.0)
    res_dy = float(road_globals.get("K9R_SCENE_DY", 0.0) or 0.0)
  except (TypeError, ValueError):
    res_s, res_dy = 1.0, 0.0

  def _dest_rect(self):
    """dest rect in the current design space covering screen y 0..height of the centre scene"""
    if getattr(self, "k9_hud_res", False) and res_s > 0.0:
      return float(x0), -res_dy / res_s, width, h / res_s
    return float(x0), 0.0, width, h

  def _draw_center(renderer):
    x, y, w, hh = _dest_rect(renderer)
    return tex.draw(x, y, w, hh)

  def _wrapped_draw_road(self, state):
    if camera_view_takes_the_road(state):
      # 카메라 모드(2/3/4)에서는 3D 앱 영상이 도로를 가로채면 안 된다. 원래 렌더러의
      # 카메라 배경에 넘기고, 카메라 프레임이 없으면 그쪽이 3D 도로를 그린다
      # (offroad·주차·스트림 미연결·stale 포함). 이 경로의 예외는 cv3d 오류가 아니므로
      # 따로 남기고 3D 영상으로 물러난다(HUD 는 멈추지 않는다). 원래 렌더러는 두 번
      # 부르지 않는다(같은 예외가 또 난다).
      try:
        return orig_draw(self, state)
      except Exception as exc:
        now = time.monotonic()
        if now - cam_error_at[0] >= 5.0:
          cam_error_at[0] = now
          print(f"cv3d: camera view draw failed ({type(exc).__name__}): {exc}", flush=True)
        try:
          if _draw_center(self):
            self._k9_cam_proj = None
        except Exception as tex_exc:
          try:
            tex.record_failure(tex_exc)
          except Exception:
            pass
        return
    try:
      if _draw_center(self):
        # 도로를 3D 영상으로 대체했으니 앞 프레임의 카메라 투영은 남기지 않는다.
        self._k9_cam_proj = None
        # 카메라 모드에서 돌아왔을 때 남은 라이브 카메라 뷰를 닫는다(텍스처 하나).
        close_cam = getattr(self, "_close_live_road_camera", None)
        if close_cam is not None and getattr(self, "_live_road_camera", None) is not None:
          try:
            close_cam()
          except Exception:
            pass
        return
    except Exception as exc:
      try:
        tex.record_failure(exc)
      except Exception:
        pass
    return orig_draw(self, state)

  renderer_cls._k9l_draw_road = _wrapped_draw_road
  renderer_cls._cv3d_attached = True
  # hud.py 의 상태 파일(display_metrics['cv3d'])이 이 이름으로 송신 상태를 읽는다.
  renderer_cls._cv3d_stream = stream
  print(f'cv3d: centre panel attached to {renderer_cls.__name__} '
        f'{x0:.0f}-{x1:.0f}x{height:.0f} (rotate {stream.rotate})', flush=True)
  return tex
