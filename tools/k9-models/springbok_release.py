"""Create the K9 Springbok model pin sharing the signed K9 host bundle (2026-12-28).

준이님 "모든 모델이 동일하게 나오게 해야지": host_release.json (which also serves
springbock-noo-v8) and springbok_host_release.json point at the SAME signed host bundle and source_commit
(d9a3f7ba8 and later). The host bundle carries every committed model spec in
openpilot/selfdrive/modeld/model_catalog (springbock.json = 833d8f96...), and the
update_host.py in that bundle selects a model by the manifest's model field
(MODEL_SELECTION = 1, release_spec checks the catalog), so Springbok no longer needs
a repinned private bundle with a distinct rust source_commit. Only the manifest
model field (k9-springbok-833d8f965c5db6dc/big_driving_supercombo.onnx) differs.
"""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import tarfile

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / 'rust/crates/jetlink/data'
TOOLS = ROOT / 'tools/jetlink'
MODEL = '833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432'
MODEL_SIZE = 766137036
BASE = 'https://github.com/2020K9/carrotpilot/releases/download/'
MODEL_URL = BASE + 'k9-springbok-' + MODEL[:16] + '/big_driving_supercombo.onnx'
PIN = 'openpilot/selfdrive/modeld/jetlink/'
CATALOG_PIN = 'openpilot/selfdrive/modeld/model_catalog/springbock.json'


def verify(manifest):
    from Crypto.PublicKey import ECC
    from Crypto.Signature import eddsa
    public = (TOOLS / 'release-signing-public.pem').read_bytes()
    body = {k: v for k, v in manifest.items() if k != 'signature'}
    canonical = json.dumps(body, sort_keys=True, separators=(',', ':')).encode()
    eddsa.new(ECC.import_key(public), 'rfc8032').verify(
        canonical, base64.b64decode(manifest['signature'], validate=True))


def check_file(path, digest, size):
    with path.open('rb') as stream:
        if path.stat().st_size != size or hashlib.file_digest(stream, 'sha256').hexdigest() != digest:
            raise ValueError('Wrong file identity: ' + path.name)


def check_host_bundle(path, host):
    """The shared host bundle must carry the Springbok spec and the shared-model updater."""
    with tarfile.open(path, 'r:gz') as archive:
        names = set(archive.getnames())
        source = archive.extractfile('SOURCE_COMMIT').read().decode().strip()
        if source != host['source_commit']:
            raise ValueError('Bundle source identity differs from host_release.json')
        if CATALOG_PIN not in names:
            raise ValueError('Host bundle has no Springbok catalog spec: ' + CATALOG_PIN)
        spec = json.load(archive.extractfile(CATALOG_PIN))
        if (spec.get('sha256'), spec.get('nbytes')) != (MODEL, MODEL_SIZE):
            raise ValueError('Host bundle Springbok catalog spec differs from springbok_onnx_v1.json')
        updater = 'tools/jetlink/update_host.py'
        if updater not in names:
            raise ValueError('Host bundle has no updater')
        text = archive.extractfile(updater).read().decode('utf-8')
        if 'MODEL_SELECTION = 1' not in text or 'def release_spec(' not in text:
            raise ValueError('Host bundle updater predates shared-bundle model selection')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base-bundle', type=Path, required=True,
                        help='Exact precompiled-runtime.tar.gz named by host_release.json')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--key', type=Path, help='Existing K9 Ed25519 key, on the signing host only')
    args = parser.parse_args()
    original = json.loads((DATA / 'host_release.json').read_bytes())
    verify(original)
    check_file(args.base_bundle, original['bundle']['sha256'], original['bundle']['size'])
    check_host_bundle(args.base_bundle, original)
    raw = (DATA / 'springbok_onnx_v1.json').read_bytes()
    spec = json.loads(raw)
    if spec['sha256'] != MODEL or spec['nbytes'] != MODEL_SIZE:
        raise ValueError('Unexpected Springbok spec')
    manifest = {
        'format': original['format'],
        'source_commit': original['source_commit'],
        'runtime': original['runtime'],
        'bundle': original['bundle'],
        'model': {'url': MODEL_URL, 'sha256': MODEL, 'size': MODEL_SIZE},
    }
    if 'storage_format' in original:
        manifest['storage_format'] = original['storage_format']
    if (manifest['format'] != 1 or manifest.get('storage_format') != 1
            or manifest['source_commit'] != original['source_commit']
            or manifest['bundle'] != original['bundle'] or manifest['runtime'] != original['runtime']):
        raise ValueError('Unified Springbok pin does not match the host release contract')
    if args.key:
        from Crypto.PublicKey import ECC
        from Crypto.Signature import eddsa
        key = ECC.import_key(args.key.read_text())
        expected = ECC.import_key((TOOLS / 'release-signing-public.pem').read_text())
        if key.public_key() != expected:
            raise ValueError('Signing key does not match the installed updater trust root')
        payload = json.dumps(manifest, sort_keys=True, separators=(',', ':')).encode()
        manifest['signature'] = base64.b64encode(eddsa.new(key, 'rfc8032').sign(payload)).decode()
        verify(manifest)
    args.out.mkdir(parents=True, exist_ok=True)
    path = args.out / 'springbok_host_release.json'
    path.write_text(json.dumps(manifest, indent=2) + '\n')
    print('Host bundle and source', manifest['source_commit'], manifest['bundle']['size'], 'bytes')
    print('Springbok model', manifest['model']['url'], MODEL_SIZE)
    print('Signed' if args.key else 'Unsigned preview only. Do not deploy.')


if __name__ == '__main__':
    main()
