"""Create the K9 Impala boot release offline from the signed K9 host and the official Impala ONNX.

Same flow as springbok_release.py: the base is the current K9-signed host
bundle pinned in rust/crates/jetlink/data/host_release.json, repinned to
Impala's ONNX identity (impala_onnx_v1.json) with this checkout's source
commit. Run on the signing host only; never edit a signed manifest by hand.
"""
import argparse
import base64
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / 'rust/crates/jetlink/data'
TOOLS = ROOT / 'tools/jetlink'
PIN = 'openpilot/selfdrive/modeld/jetlink/'
PINS = {PIN + name for name in ('jetson_model.json', 'cinque_v2.json')}
MODEL = '1c0b59d6b9e5a499cf491bdd7020303f30bd2b022a5fba68ca57d42f4cb2627d'
SIZE = 764143646
BASE = 'https://github.com/2020K9/carrotpilot/releases/download/'
MODEL_URL = BASE + 'k9-impala-' + MODEL[:16] + '/impala_onnx_v1.onnx'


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


def repin(source, target, commit, spec, original):
    # Preserve all existing K9 code, including the HUD and per-model backend.
    # Both legacy and modern host probes must see the same model.
    seen = set()
    with tarfile.open(source, 'r:gz') as src, tarfile.open(target, 'x:gz') as dst:
        for entry in src:
            if entry.name in seen:
                raise ValueError('Duplicate bundle member')
            seen.add(entry.name)
            stream = src.extractfile(entry) if entry.isfile() else None
            if entry.name in PINS or entry.name == 'SOURCE_COMMIT':
                if stream is None:
                    raise ValueError('Expected regular pin file')
                if entry.name in PINS:
                    if json.load(stream)['sha256'] != original['model']['sha256']:
                        raise ValueError('Unexpected original model pin')
                    data = spec
                else:
                    if stream.read().decode().strip() != original['source_commit']:
                        raise ValueError('Unexpected K9 runtime revision')
                    data = (commit + '\n').encode()
                entry.size = len(data)
                stream = io.BytesIO(data)
            dst.addfile(entry, stream)
        if not PINS.union({'SOURCE_COMMIT', 'tools/jetlink/runtime_compatibility.json'}).issubset(seen):
            raise ValueError('Incomplete K9 bundle')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base-bundle', type=Path, required=True)
    parser.add_argument('--onnx', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--key', type=Path, help='Existing K9 Ed25519 key, on the signing host only')
    args = parser.parse_args()
    original = json.loads((DATA / 'host_release.json').read_bytes())
    verify(original)
    check_file(args.base_bundle, original['bundle']['sha256'], original['bundle']['size'])
    raw = (DATA / 'impala_onnx_v1.json').read_bytes()
    spec = json.loads(raw)
    if spec['sha256'] != MODEL or spec['nbytes'] != SIZE:
        raise ValueError('Unexpected Impala spec')
    check_file(args.onnx, MODEL, spec['nbytes'])
    git = ['git', '-C', str(ROOT)]
    commit = subprocess.check_output(git + ['rev-parse', 'HEAD'], text=True).strip()
    subprocess.run(git + ['diff', '--exit-code', '--quiet', commit, '--',
                          'tools/jetlink', 'tools/k9-models', 'rust/crates/jetlink'], check=True)
    if commit == original['source_commit']:
        raise ValueError('Impala must have a distinct activation revision')
    args.out.mkdir(parents=True, exist_ok=True)
    bundle = args.out / 'precompiled-runtime.tar.gz'
    manifest = args.out / 'impala_host_release.json'
    if bundle.exists() or manifest.exists():
        raise FileExistsError('Use a fresh output directory for each release')
    with tempfile.TemporaryDirectory(dir=args.out) as work:
        candidate = Path(work) / bundle.name
        repin(args.base_bundle, candidate, commit, raw, original)
        if args.key:
            signed = Path(work) / manifest.name
            subprocess.run([sys.executable, str(TOOLS / 'sign_release.py'), '--bundle', str(candidate),
                            '--model-url', MODEL_URL, '--key', str(args.key), '--output', str(signed)], check=True)
            doc = json.loads(signed.read_bytes())
            verify(doc)
            if (doc['source_commit'] != commit or doc.get('storage_format') != 1
                    or doc['runtime'] != original['runtime'] or doc['model']['sha256'] != MODEL
                    or doc['model']['size'] != spec['nbytes'] or doc['model']['url'] != MODEL_URL
                    or doc['bundle']['url'] != BASE + 'k9-jetlink-host-' + commit + '/' + bundle.name):
                raise ValueError('Signed release does not match the prepared artifacts')
            check_file(candidate, doc['bundle']['sha256'], doc['bundle']['size'])
            signed.rename(manifest)
        candidate.rename(bundle)
    print('Host base', original['source_commit'], 'Impala release', commit)
    print('Signed' if args.key else 'Unsigned preview only. Do not deploy.')


if __name__ == '__main__':
    main()
