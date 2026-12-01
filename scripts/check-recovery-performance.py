#!/usr/bin/env python3
"""Run isolated release measurements of the engine with an enforced 32 MB RSS ceiling."""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, help='existing release test binary; builds it when omitted')
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    if args.binary is None:
        build = subprocess.run(['cargo', 'test', '-p', 'reyin-core', '--release', '--all-features',
                                '--test', 'recovery_performance', '--no-run', '--message-format=json'],
                               stdout=subprocess.PIPE, text=True, check=True)
        artifacts = [json.loads(line) for line in build.stdout.splitlines() if line.startswith('{')]
        binaries = [item['executable'] for item in artifacts
                    if item.get('reason') == 'compiler-artifact'
                    and item.get('target', {}).get('name') == 'recovery_performance'
                    and item.get('executable')]
        if len(binaries) != 1:
            parser.error('expected exactly one recovery_performance binary')
        args.binary = Path(binaries[0])
    system = platform.system()
    if system not in ('Darwin', 'Linux'):
        parser.error('RSS adapter supports macOS and Linux only')
    args.output.mkdir(parents=True, exist_ok=True)
    results = []
    for name in ('continuous_two_metre_peak_rss', 'warm_four_by_six_first_label_latency'):
        command = ['/usr/bin/time', '-l' if system == 'Darwin' else '-v',
                   str(args.binary.resolve()), '--exact', name, '--ignored', '--nocapture']
        completed = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                   text=True, check=False)
        log = args.output / (name + '.log')
        log.write_text(completed.stdout)
        pattern = (r'(\d+)\s+maximum resident set size' if system == 'Darwin'
                   else r'Maximum resident set size \(kbytes\):\s*(\d+)')
        match = re.search(pattern, completed.stdout)
        rss = int(match[1]) * (1 if system == 'Darwin' else 1024) if match else None
        footprint = re.search(r'(\d+)\s+peak memory footprint', completed.stdout)
        latency = re.search(r'warm 4x6 submit-to-confirmed=(\d+)ms', completed.stdout)
        passed = (completed.returncode == 0 and '1 passed' in completed.stdout and rss is not None)
        if name == 'continuous_two_metre_peak_rss':
            passed = passed and rss <= 32_000_000
        results.append({'test': name, 'exit_code': completed.returncode,
                        'max_rss_bytes': rss, 'rss_limit_bytes': 32_000_000 if name.startswith('continuous') else None,
                        'macos_peak_footprint_bytes': int(footprint[1]) if footprint else None,
                        'latency_ms': int(latency[1]) if latency else None,
                        'passed': bool(passed), 'log_sha256': hashlib.sha256(log.read_bytes()).hexdigest()})
    receipt = {'measured_at': datetime.datetime.now(datetime.timezone.utc).isoformat(),
               'platform': platform.platform(), 'architecture': platform.machine(),
               'binary_sha256': hashlib.sha256(args.binary.read_bytes()).hexdigest(),
               'method': 'isolated release test process; RSS includes simulator and harness; nominal USB full-speed 1500000 bytes/s; no mechanical delay',
               'results': results}
    (args.output / 'receipt.json').write_text(json.dumps(receipt, indent=2) + '\n')
    print(json.dumps(receipt, indent=2))
    return 0 if all(result['passed'] for result in results) else 1


if __name__ == '__main__':
    sys.exit(main())
