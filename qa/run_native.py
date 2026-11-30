"""Run the native Core or instrumented desktop against the saved, authorized Mac."""

import argparse
from contextlib import nullcontext
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from app_executable import app_executable
from mac_fixture import credential_file, mac_fixture, saved_mac
from process_resources import difference, snapshot


def run(binary, desktop, visual):
    user, password = credential_file().read_text(encoding='utf-8-sig').splitlines()
    target = saved_mac()
    with tempfile.TemporaryDirectory(prefix='arp-native-qa-') as folder, (mac_fixture() if visual else nullcontext()):
        if visual:
            time.sleep(1.5)
        env = os.environ.copy()
        args = [str(binary)]
        if desktop:
            args.extend(['--host', target['Host'], '--port', str(target['Port']), '--qa-dir', folder])
            env['MACDESK_QA_USERNAME'] = user
            env['MACDESK_QA_PASSWORD'] = password
            env['MACDESK_QA_SECONDS'] = '12'
            env.pop('MACDESK_QA_SCREENSHOT', None)
            env.pop('MACDESK_QA_REDUCED_COLOR', None)
            input_bytes = None
        else:
            values = ['visual' if visual else 'connect', target['Host'], str(target['Port']), user, password]
            input_bytes = ('\n'.join(values) + '\n').encode('utf-8')

        process = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
        try:
            if input_bytes is not None:
                process.stdin.write(input_bytes)
                process.stdin.flush()
            if desktop:
                time.sleep(3)
                before = snapshot(process.pid) if process.poll() is None else None
                time.sleep(6)
                if before and process.poll() is None:
                    print(json.dumps({'desktopResources': difference(before, snapshot(process.pid))}), flush=True)
            output, errors = process.communicate(timeout=35)
            metrics = Path(folder) / 'metrics.json'
            if desktop and metrics.is_file():
                print(json.dumps(json.loads(metrics.read_text(encoding='utf-8'))), flush=True)
            if output:
                for line in output.decode('utf-8', errors='replace').splitlines():
                    print(line, flush=True)
            if process.returncode:
                fail = errors.decode('utf-8', errors='replace').replace(password, '<redacted>').replace(user, '<redacted>').replace(target['Host'], '<redacted>')
                raise RuntimeError(fail.strip() or 'Native QA process exited with failure')
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=8)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--desktop', action='store_true')
    parser.add_argument('--visual', action='store_true')
    parser.add_argument('--exe', type=Path)
    args = parser.parse_args()
    executable = (app_executable(args.exe) if args.desktop else
                  (args.exe or Path('target/release/arp-qa-core-probe.exe')).resolve(strict=True))
    run(executable, args.desktop, args.visual)
