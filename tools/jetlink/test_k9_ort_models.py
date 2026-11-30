"""Per-model Jetson backend: Jcd210 on onnxruntime CUDA, every other model on TensorRT."""
import base64
import hashlib
import json
from pathlib import Path
import sys
import types
import zipfile

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[1] / 'third_party/jetlink'))
import k9_ort_models as K  # noqa: E402
from jetlink.server.cache import EngineCache  # noqa: E402

JCD = 'f73a9e535523d5e9acb9e642c64e33d631825dc8ba74123757d107cedd047bb5'
OTHER = 'a' * 64


def test_catalog_routes_only_jcd210_to_ort():
  catalog = json.loads((K.CATALOG / 'catalog.json').read_text())
  marked = {k for k, v in catalog.items() if isinstance(v, dict) and v.get('jetson_backend')}
  assert marked == {'jcd210'} and catalog['jcd210']['jetson_backend'] == 'ort-cuda'
  assert K.ort_models() == frozenset({JCD})
  for key, entry in catalog.items():
    if key != 'jcd210':
      sha = json.loads((K.CATALOG / entry['jetson_spec']).read_text())['sha256']
      assert sha not in K.ort_models()


def test_committed_release_is_signed_wheel_from_2020k9():
  release = K.load_release()   # raises on a bad signature
  assert release['version'] == '1.23.0' and release['kind'] == 'onnxruntime-gpu'
  assert release['runtime'] == {'arch': 'aarch64', 'l4t': '36.4.7', 'cuda': '12.6', 'python': 'cp310'}
  assert release['wheel']['url'].startswith('https://github.com/2020K9/carrotpilot/releases/download/')
  assert release['wheel']['url'].endswith('/onnxruntime_gpu-1.23.0-cp310-cp310-linux_aarch64.whl')


def test_tampered_release_is_rejected(tmp_path):
  release = json.loads(K.RELEASE.read_text())
  release['wheel']['size'] += 1
  path = tmp_path / 'r.json'
  path.write_text(json.dumps(release))
  with pytest.raises(ValueError):
    K.load_release(path)


class Fake:
  def __init__(self, name, suffix):
    self.name, self.suffix, self.calls = name, suffix, []

  def tag(self):
    return 'trt10.3.0.Orin'

  def describe(self):
    return {'backend': self.name}

  def load(self, artifact, report=None):
    self.calls.append(('load', Path(artifact).name))
    return self.name

  def build(self, onnx_path, out_path, report=None, meta_extra=None):
    self.calls.append(('build', Path(out_path).name))
    return out_path


def _routed(tmp_path):
  trt, ort = Fake('trt', '.plan'), Fake('ort', '.ortcache')
  backend = K.RoutedBackend(trt, tmp_path, make_ort=lambda v: ort)
  backend.ort = lambda: ort
  cache = K.routed_cache(EngineCache)(tmp_path, backend, models={JCD}, tag='ort1.23.0.cuda-Orin')
  return cache, backend, trt, ort


def test_entries_and_seam_route_per_model(tmp_path):
  cache, backend, trt, ort = _routed(tmp_path)
  jcd, other = cache.entry(JCD), cache.entry(OTHER)
  assert jcd.path.name == f'{JCD[:16]}.ort1.23.0.cuda-Orin.ortcache'
  assert jcd.meta_path.name == f'{JCD[:16]}.ort1.23.0.cuda-Orin.json'
  assert other.path.name == f'{OTHER[:16]}.trt10.3.0.Orin.plan'
  assert backend.load(jcd.path) == 'ort' and backend.load(other.path) == 'trt'
  backend.build(Path('m.onnx'), jcd.path)
  backend.build(Path('m.onnx'), other.path)
  assert ort.calls == [('load', jcd.path.name), ('build', jcd.path.name)]
  assert trt.calls == [('load', other.path.name), ('build', other.path.name)]
  assert backend.name == 'trt' and backend.describe() == {'backend': 'trt'}


def test_prune_keeps_ort_artifact_and_plan_budget(tmp_path):
  from jetlink.server.cache import KEEP_PLANS
  cache, *_ = _routed(tmp_path)
  for i in range(KEEP_PLANS + 2):
    (cache.engines / f'{i:016x}.trt10.3.0.Orin.plan').write_bytes(b'x')
  ortp = cache.entry(JCD).path
  ortp.mkdir()
  cache.prune(protect=ortp)
  assert len(list(cache.engines.glob('*.plan'))) == KEEP_PLANS and ortp.is_dir()


def test_install_routes_only_trt_server(monkeypatch, tmp_path):
  module = types.SimpleNamespace(EngineCache=EngineCache)
  K.install(module)
  routed = module.EngineCache(tmp_path, Fake('trt', '.plan'))
  assert isinstance(routed.backend, K.RoutedBackend) and JCD in routed.ort_models
  plain = module.EngineCache(tmp_path / 'b', Fake('tinygrad', '.pkl'))
  assert type(plain) is EngineCache
  K.install(module)   # idempotent
  assert module.EngineCache(tmp_path / 'c', Fake('trt', '.plan')).ort_models == routed.ort_models


def _wheel(tmp_path):
  path = tmp_path / 'onnxruntime_gpu-1.23.0-cp310-cp310-linux_aarch64.whl'
  with zipfile.ZipFile(path, 'w') as z:
    z.writestr('onnxruntime/__init__.py', "__version__ = '1.23.0'\n")
    z.writestr('onnxruntime/capi/libonnxruntime_providers_cuda.so', b'cuda')
    z.writestr('onnxruntime/capi/libonnxruntime_providers_tensorrt.so', b'trt')
    z.writestr('onnxruntime_gpu-1.23.0.dist-info/METADATA', 'Name: onnxruntime-gpu\n')
    z.writestr('numpy/__init__.py', '')
  return path


def _signed(tmp_path, wheel, monkeypatch):
  from Crypto.PublicKey import ECC
  from Crypto.Signature import eddsa
  key = ECC.generate(curve='ed25519')
  pem = tmp_path / 'pub.pem'
  pem.write_text(key.public_key().export_key(format='PEM'))
  import update_host

  def verify(manifest):
    value = {k: v for k, v in manifest.items() if k != 'signature'}
    payload = json.dumps(value, sort_keys=True, separators=(',', ':')).encode()
    eddsa.new(ECC.import_key(pem.read_text()), 'rfc8032').verify(payload, base64.b64decode(manifest['signature']))
  monkeypatch.setattr(update_host, 'verify_signature', verify)
  data = wheel.read_bytes()
  release = {'format': 1, 'kind': 'onnxruntime-gpu', 'version': '1.23.0',
             'runtime': {'arch': 'aarch64', 'l4t': '36.4.7', 'cuda': '12.6', 'python': 'cp310'},
             'wheel': {'url': 'https://github.com/2020K9/carrotpilot/releases/download/x/' + wheel.name,
                       'sha256': hashlib.sha256(data).hexdigest(), 'size': len(data)}}
  payload = json.dumps(release, sort_keys=True, separators=(',', ':')).encode()
  release['signature'] = base64.b64encode(eddsa.new(key, 'rfc8032').sign(payload)).decode()
  path = tmp_path / 'release.json'
  path.write_text(json.dumps(release))
  return path, release


def test_ensure_runtime_fetches_checks_unpacks_once(tmp_path, monkeypatch):
  wheel = _wheel(tmp_path)
  release_path, release = _signed(tmp_path, wheel, monkeypatch)
  fetched = []

  def fetch(url, path, sha256, size):
    fetched.append(url)
    path.write_bytes(wheel.read_bytes())
  cache = tmp_path / 'cache'
  target = K.ensure_runtime(cache, release_path, fetch=fetch)
  try:
    assert target == cache / 'k9_ortgpu' / release['wheel']['sha256'][:16]
    assert (target / 'onnxruntime/__init__.py').is_file()
    assert (target / 'onnxruntime/capi/libonnxruntime_providers_cuda.so').is_file()
    assert not (target / 'onnxruntime/capi/libonnxruntime_providers_tensorrt.so').exists()
    assert not (target / 'numpy').exists()
    assert not list(target.parent.glob('*.whl'))
    assert sys.path[-1] == str(target)
    K.ensure_runtime(cache, release_path, fetch=fetch)
    assert len(fetched) == 1
  finally:
    while str(target) in sys.path:
      sys.path.remove(str(target))


def test_ensure_runtime_rejects_wrong_bytes(tmp_path, monkeypatch):
  wheel = _wheel(tmp_path)
  release_path, _ = _signed(tmp_path, wheel, monkeypatch)
  with pytest.raises(ValueError):
    K.ensure_runtime(tmp_path / 'cache', release_path,
                     fetch=lambda url, path, sha, size: path.write_bytes(b'not the wheel'))
  assert not list((tmp_path / 'cache' / 'k9_ortgpu').glob('*/onnxruntime'))


def test_unsafe_wheel_member_rejected(tmp_path):
  path = tmp_path / 'bad.whl'
  with zipfile.ZipFile(path, 'w') as z:
    z.writestr('onnxruntime/__init__.py', '')
    z.writestr('onnxruntime/../../evil.py', '')
  with pytest.raises(ValueError):
    K.unpack(path, tmp_path / 'out', {'version': '1.23.0', 'wheel': {'sha256': '0' * 64}})


def test_ort_backend_is_cuda_only(monkeypatch):
  from jetlink.server.backends import ort as upstream
  monkeypatch.setattr(upstream, 'available_providers', lambda: ['TensorrtExecutionProvider', 'CUDAExecutionProvider', 'CPUExecutionProvider'])
  b = K.make_ort_backend('1.23.0')
  assert b.device == 'cuda' and b.runtime_version == '1.23.0' and b.suffix == '.ortcache'
  providers = b._providers(None, None)
  assert providers[0][0] == 'CUDAExecutionProvider' and 'TensorrtExecutionProvider' not in str(providers)
  monkeypatch.setattr(upstream, 'available_providers', lambda: ['CPUExecutionProvider'])
  with pytest.raises(RuntimeError):
    K.make_ort_backend('1.23.0')


def test_server_installs_router():
  text = (HERE / 'server.py').read_text()
  assert 'k9_ort_install(server)' in text and 'k9_ort_prefetch' in text
  assert text.index('k9_ort_install(server)') < text.index('raise SystemExit(server.main())')
