"""Sign the onnxruntime-gpu wheel release (Jetson, per-model ORT backend) with the updater's release key."""
import argparse
import base64
import json
from pathlib import Path

from Crypto.PublicKey import ECC
from Crypto.Signature import eddsa
from update_host import checked_url, digest
from k9_ort_models import validate_release


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('--wheel', type=Path, required=True)
  parser.add_argument('--url', required=True)
  parser.add_argument('--version', required=True)
  parser.add_argument('--key', type=Path, required=True)
  parser.add_argument('--output', type=Path, required=True)
  args = parser.parse_args()
  checked_url(args.url)
  if not args.wheel.name.startswith(f'onnxruntime_gpu-{args.version}-cp310-cp310-linux_aarch64'):
    raise ValueError('Expected the cp310 aarch64 onnxruntime-gpu wheel')
  release = {'format': 1, 'kind': 'onnxruntime-gpu', 'version': args.version,
             'runtime': {'arch': 'aarch64', 'l4t': '36.4.7', 'cuda': '12.6', 'python': 'cp310'},
             'wheel': {'url': args.url, 'sha256': digest(args.wheel), 'size': args.wheel.stat().st_size}}
  validate_release(release)
  key = ECC.import_key(args.key.read_text())
  expected = ECC.import_key(Path(__file__).with_name('release-signing-public.pem').read_text())
  if key.public_key() != expected:
    raise ValueError('Signing key does not match the installed updater trust root')
  payload = json.dumps(release, sort_keys=True, separators=(',', ':')).encode()
  release['signature'] = base64.b64encode(eddsa.new(key, 'rfc8032').sign(payload)).decode()
  args.output.write_text(json.dumps(release, indent=2) + '\n')


if __name__ == '__main__':
  main()
