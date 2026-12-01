"""Per-model backend on the Jetson: catalog models marked `"jetson_backend": "ort-cuda"`
(Jcd210, 대감님 12/01 06:25 A) run on onnxruntime-gpu's CUDA execution provider with the
model's own fp16 weights; every other model stays on the server's TensorRT backend.

The /etc unit pins `--backend trt` for the whole server and is read-only, so the choice is
made here, per model identity, behind the server's one backend and one cache:

  * `RoutedCache.entry(sha)` names an ORT artifact (`.ortcache`) for an ORT model and the
    usual TensorRT plan for anything else, without importing onnxruntime.
  * `RoutedBackend.load/build` hand an `.ortcache` artifact to the upstream `OrtBackend`
    (jetlink/server/backends/ort, reused unchanged, device 'cuda' only: no TensorRT EP, no
    engine build, no fp32 rewrite) and everything else to TensorRT.

onnxruntime-gpu is not in the server venv. It comes as a separately signed 2020K9 release
asset (`ort_runtime_release.json`, Ed25519 with the updater's release key): downloaded with
the updater's checked fetch, length and sha256 checked, unpacked once under the cache and
appended to sys.path (the ORT worker is a spawned child and inherits sys.path).
"""
from __future__ import annotations

import json
import logging
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import threading
import time
import zipfile

log = logging.getLogger('carrot.k9_ort')

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CATALOG = ROOT / 'openpilot/selfdrive/modeld/model_catalog'
RELEASE = HERE / 'ort_runtime_release.json'
ORT_CUDA = 'ort-cuda'
ORT_SUFFIX = '.ortcache'
INSTALLED = 'K9_ORT_INSTALLED.json'
# Never unpacked: the TensorRT execution provider is not to be used for these models.
SKIP = ('onnxruntime/capi/libonnxruntime_providers_tensorrt.so',)
_SHA = re.compile('[0-9a-f]{64}')
_ENSURE = threading.Lock()


def ort_models(catalog_dir: Path = CATALOG) -> frozenset[str]:
  """sha256 of every catalog model whose Jetson backend is onnxruntime CUDA."""
  try:
    catalog = json.loads((catalog_dir / 'catalog.json').read_text())
  except (OSError, ValueError):
    return frozenset()
  found = set()
  for entry in catalog.values():
    if not isinstance(entry, dict) or entry.get('jetson_backend') != ORT_CUDA:
      continue
    name = entry.get('jetson_spec')
    if not isinstance(name, str) or '/' in name or not name.endswith('.json'):
      continue
    try:
      sha = json.loads((catalog_dir / name).read_text())['sha256']
    except (OSError, ValueError, KeyError, TypeError):
      continue
    if isinstance(sha, str) and _SHA.fullmatch(sha):
      found.add(sha)
  return frozenset(found)


def validate_release(release: dict) -> dict:
  wheel = release.get('wheel') if isinstance(release, dict) else None
  if (release.get('format') != 1 or release.get('kind') != 'onnxruntime-gpu' or
      not isinstance(release.get('version'), str) or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', release['version']) or
      not isinstance(wheel, dict) or not isinstance(wheel.get('url'), str) or
      not isinstance(wheel.get('sha256'), str) or not _SHA.fullmatch(wheel['sha256']) or
      type(wheel.get('size')) is not int or not 0 < wheel['size'] <= 1 << 30 or
      release.get('runtime', {}).get('arch') != 'aarch64'):
    raise ValueError('Invalid onnxruntime-gpu release')
  return release


def load_release(path: Path = RELEASE) -> dict:
  from update_host import verify_signature
  release = validate_release(json.loads(path.read_text()))
  verify_signature(release)
  return release


def runtime_dir(cache_root: Path, release: dict) -> Path:
  return Path(cache_root) / 'k9_ortgpu' / release['wheel']['sha256'][:16]


def installed(target: Path, release: dict) -> bool:
  try:
    return json.loads((target / INSTALLED).read_text()) == {'sha256': release['wheel']['sha256'],
                                                           'version': release['version']}
  except (OSError, ValueError):
    return False


def _members(archive: zipfile.ZipFile, version: str) -> list[zipfile.ZipInfo]:
  wanted = ('onnxruntime/', f'onnxruntime_gpu-{version}.dist-info/')
  out = []
  for info in archive.infolist():
    name = info.filename
    if name.startswith('/') or '..' in name.split('/') or '\\' in name:
      raise ValueError(f'unsafe wheel member {name!r}')
    if name.startswith(wanted) and name not in SKIP and not info.is_dir():
      out.append(info)
  if not any(i.filename == 'onnxruntime/__init__.py' for i in out):
    raise ValueError('wheel has no onnxruntime package')
  return out


def unpack(wheel: Path, target: Path, release: dict) -> Path:
  """Unpack the verified wheel's onnxruntime package into `target`, atomically."""
  target.parent.mkdir(parents=True, exist_ok=True)
  staging = Path(tempfile.mkdtemp(dir=target.parent, prefix='.unpack-'))
  try:
    with zipfile.ZipFile(wheel) as archive:
      for info in _members(archive, release['version']):
        archive.extract(info, staging)
    (staging / INSTALLED).write_text(json.dumps({'sha256': release['wheel']['sha256'],
                                                 'version': release['version']}))
    if target.exists():
      shutil.rmtree(target)
    os.replace(staging, target)
  finally:
    shutil.rmtree(staging, ignore_errors=True)
  return target


def ensure_runtime(cache_root: Path, release_path: Path = RELEASE, fetch=None) -> Path:
  """The unpacked, signature- and checksum-verified onnxruntime-gpu, on sys.path."""
  with _ENSURE:
    return _ensure(cache_root, release_path, fetch)


def _ensure(cache_root, release_path, fetch):
  release = load_release(release_path)
  target = runtime_dir(cache_root, release)
  if not installed(target, release):
    if fetch is None:
      from update_host import fetch
    wheel = target.parent / f"{release['wheel']['sha256'][:16]}.whl"
    target.parent.mkdir(parents=True, exist_ok=True)
    fetch(release['wheel']['url'], wheel, release['wheel']['sha256'], release['wheel']['size'])
    from update_host import digest
    if wheel.stat().st_size != release['wheel']['size'] or digest(wheel) != release['wheel']['sha256']:
      raise ValueError('onnxruntime-gpu wheel checksum/length mismatch')
    unpack(wheel, target, release)
    wheel.unlink(missing_ok=True)
    log.info('onnxruntime-gpu %s unpacked to %s', release['version'], target)
  if str(target) not in sys.path:
    sys.path.append(str(target))   # after the venv: never shadows its numpy
  return target


def ort_tag(version: str) -> str:
  from jetlink.server.backends.base import sanitize
  from jetlink.server.platform import gpu_name
  return f"ort{sanitize(version)}.{sanitize('cuda-' + gpu_name())}"


def make_ort_backend(version: str):
  """Upstream OrtBackend on CUDA only. Its __init__ asks package metadata for
  'onnxruntime', which the onnxruntime-gpu wheel does not answer to."""
  from jetlink.server.backends import ort as upstream

  class K9OrtBackend(upstream.OrtBackend):
    def __init__(self):
      self._version = version
      self._weights_bytes = 0
      providers = upstream.available_providers()
      if upstream.PROVIDERS['cuda'] not in providers:
        raise RuntimeError(f'onnxruntime-gpu has no CUDAExecutionProvider (has {sorted(providers)})')
      self.device = 'cuda'

    def _providers(self, units, compiled_dir):
      return [(upstream.PROVIDERS['cuda'], {'device_id': 0}), upstream.PROVIDERS['cpu']]

  return K9OrtBackend()


class RoutedBackend:
  """The server's backend: TensorRT, except artifacts named for onnxruntime."""

  def __init__(self, default, cache_root: Path, release_path: Path = RELEASE, make_ort=None):
    self.default = default
    self.cache_root = Path(cache_root)
    self.release_path = release_path
    self._make_ort = make_ort
    self._ort = None
    self._lock = threading.Lock()
    self.name = default.name
    self.suffix = default.suffix

  def __getattr__(self, attr):
    return getattr(self.default, attr)

  def tag(self):
    return self.default.tag()

  def describe(self):
    return self.default.describe()

  def version(self) -> str:
    return validate_release(json.loads(Path(self.release_path).read_text()))['version']

  def ort(self):
    with self._lock:
      if self._ort is None:
        ensure_runtime(self.cache_root, self.release_path)
        self._ort = (self._make_ort or make_ort_backend)(self.version())
      return self._ort

  def _for(self, artifact) -> object:
    return self.ort() if str(artifact).endswith(ORT_SUFFIX) else self.default

  def load(self, artifact, report=None):
    return self._for(artifact).load(artifact, report=report)

  def build(self, onnx_path, out_path, report=None, meta_extra=None):
    return self._for(out_path).build(onnx_path, out_path, report=report, meta_extra=meta_extra)


def routed_cache(base_cls):
  class RoutedCache(base_cls):
    """One cache, keyed per model: ORT models get an onnxruntime artifact name."""

    def __init__(self, root, backend, models=None, tag=None):
      super().__init__(root, backend)
      self.ort_models = ort_models() if models is None else frozenset(models)
      self._ort_tag = tag

    def ort_tag(self):
      if self._ort_tag is None:
        self._ort_tag = ort_tag(self.backend.version())
      return self._ort_tag

    def key(self, model_sha256):
      if model_sha256 in self.ort_models:
        self._validate_sha256(model_sha256)
        return f"{model_sha256[:16]}.{self.ort_tag()}"
      return super().key(model_sha256)

    def entry(self, model_sha256):
      if model_sha256 in self.ort_models:
        from jetlink.server.cache import CacheEntry
        k = self.key(model_sha256)
        return CacheEntry(self.engines / f"{k}{ORT_SUFFIX}", self.engines / f"{k}.json")
      return super().entry(model_sha256)

    def prune(self, keep=None, protect=None):
      from jetlink.server.cache import KEEP_PLANS
      keep = KEEP_PLANS if keep is None else keep
      if protect is not None and str(protect).endswith(ORT_SUFFIX):
        protect = None   # plans are pruned among plans; the one ORT artifact is kept
      return super().prune(keep=keep, protect=protect)

  return RoutedCache


def cache_arg(argv) -> Path | None:
  for i, a in enumerate(argv):
    if a == '--cache' and i + 1 < len(argv):
      return Path(argv[i + 1])
    if a.startswith('--cache='):
      return Path(a.split('=', 1)[1])
  return None


def engine_cache(base, root, backend=None, models=None):
  """The server's cache for `backend`: routed per model when it is TensorRT and the
  catalog names onnxruntime models, otherwise the plain `base` cache."""
  models = ort_models() if models is None else frozenset(models)
  if backend is None or getattr(backend, 'name', None) != 'trt' or not models:
    return base(root, backend)
  return routed_cache(base)(root, RoutedBackend(backend, Path(root)), models=models)


def install(server_main) -> None:
  """Wrap jetlink.server.main's EngineCache so the chosen backend is routed per model."""
  base = server_main.EngineCache
  if getattr(base, '_k9_routed', False):
    return

  def make_cache(root, backend=None):
    return engine_cache(base, root, backend)

  make_cache._k9_routed = True
  server_main.EngineCache = make_cache


def prefetch(cache_root: Path, attempts: int = 60, interval: float = 60.0) -> threading.Thread | None:
  """Fetch the runtime in the background while the server serves, so the first
  Jcd210 request does not wait on the network. Failures only log."""
  if not ort_models():
    return None

  def run():
    for _ in range(attempts):
      try:
        ensure_runtime(cache_root)
        return
      except Exception as e:   # noqa: BLE001 - offline is the normal case
        log.info('onnxruntime-gpu not ready yet: %s', e)
        time.sleep(interval)

  t = threading.Thread(target=run, name='k9-ort-prefetch', daemon=True)
  t.start()
  return t
