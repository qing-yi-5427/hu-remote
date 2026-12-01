"""Distinguish native original-screen source dimensions from local resize and UIA sampling."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import re
import time

from pywinauto.uia_element_info import UIAElementInfo
import win32gui
from websockets.exceptions import ConnectionClosed

from mac_fixture import credential_file, saved_mac
from legacy_session import wait_for
from single_file_smoke import native_window
from studio_display import viewer, window_handle


ROOT = Path(__file__).resolve().parent.parent
EXE = ROOT / 'target/gpu-probe-isolated/hu-remote.exe'
DIMENSIONS = re.compile(r'^(\d+) × (\d+)$')

# Read only the sizes from the bundled standard viewer's existing protocol log.
# Do not save the rest of the display payload (IDs, names, formats or pixels).
WIRE_TRACE = r"""(() => {
    if (!location.pathname.endsWith('/ard.html')) return;
    const trace = window.qaOriginalSizes = [];
    console.info = (message) => {
        if (trace.length >= 64 || typeof message !== 'string') return;
        const one = /^ARD: DisplayInfo — (\d+)x(\d+),/.exec(message);
        if (one) trace.push({atMs:performance.now(), encoding:'1101', advertisedPixels:one.slice(1).map(Number)});
        const two = /^ARD: DisplayInfo2 (rect|message) — .*payload: ([\da-f ]+)/.exec(message);
        if (!two) return;
        const data = two[2].trim().split(' ').slice(0, 10).map(v=>parseInt(v, 16));
        if (data.length !== 10 || !data.every(Number.isInteger)) return;
        const pair = at => [data[at]*256+data[at+1],data[at+2]*256+data[at+3]];
        const rect = /FBU rect=\d+,\d+ (\d+)x(\d+),/.exec(message);
        trace.push({atMs:performance.now(), encoding:two[1]==='rect'?'1105':'0x51',
            logical:pair(2), pixel:pair(6), rect:rect?.slice(1).map(Number)});
    };
    const url = new URL(location);
    url.searchParams.set('logging', 'info');
    history.replaceState(null, '', url);
})()"""

WIRE_STATE = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const r=ui.rfb;
    if (!r?.viewOnly || !r._ardEncryptionEnabled || !ui.connected || r.ardOnVirtualDisplay?.() ||
        r._ardHp?.state==='streaming' ||
        new URLSearchParams(location.search).get('deskClipboard')!=='0') return null;
    return {framebuffer:[r._fbWidth,r._fbHeight], sizes:window.qaOriginalSizes ?? null};
})()"""


def sample(hwnd):
    read_only = False
    extents = []
    for node in UIAElementInfo(hwnd).descendants():
        name = node.name
        if name in ('仅查看', 'View only'):
            read_only = True
        if match := DIMENSIONS.fullmatch(name):
            extents.append({'pixels': [int(v) for v in match.groups()], 'visible': node.visible})
    _, _, width, height = win32gui.GetClientRect(hwnd)
    return {'readOnly': read_only, 'sourceCandidates': extents, 'clientPixels': [width, height]}


def run(report, expected_sha, standard_wire=False):
    with EXE.open('rb') as binary:
        digest = hashlib.file_digest(binary, 'sha256').hexdigest()
    if digest != expected_sha.lower():
        raise RuntimeError('The executable differs from the requested QA build')
    report.update(buildSha256=digest, samples=[], actions=[], desktopPixelsRead=False,
                  requestedRemoteDisplayChange=False, clipboardEnabled=False, remoteInputSent=False)
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    if standard_wire:
        with viewer('share', 'physical', executable=EXE, autostart=False, mute_audio=True) as (dev, pid):
            wait_for(lambda: dev.js("!!document.querySelector('#start .primary')"),
                     6, 'The read-only Standard screen entry was unavailable')
            dev.call('Page.enable')
            dev.call('Page.addScriptToEvaluateOnNewDocument', source=WIRE_TRACE)
            dev.js("document.querySelector('#start').requestSubmit()")

            def state():
                if not dev.js("location.pathname.endsWith('/ard.html')"):
                    return None
                return dev.js(WIRE_STATE)

            first = wait_for(state, 14, 'Encrypted read-only Standard screensharing did not open')
            report['samples'].append({'phase':'first', **first})
            hwnd = window_handle(pid).value
            left, top, right, bottom = win32gui.GetWindowRect(hwnd)
            time.sleep(4)
            idle = state()
            if not idle:
                raise RuntimeError('The guarded Standard viewer disconnected during the idle sample')
            report['samples'].append({'phase':'idle', **idle})
            win32gui.SetWindowPos(hwnd, 0, 0, 0, right-left+150, bottom-top+96, 0x16)
            report['actions'].append({'action':'grow'})
            time.sleep(4)
            grown = state()
            if not grown:
                raise RuntimeError('The guarded Standard viewer disconnected after the local resize')
            report['samples'].append({'phase':'grow', **grown})
            report['wireObserver'] = ('unavailable' if grown['sizes'] is None else
                                      'observed' if grown['sizes'] else 'no messages observed')
        return
    target = saved_mac()
    username, password = credential_file().read_text(encoding='utf-8-sig').splitlines()[:2]
    profile = {'host':target['Host'], 'port':str(target['Port']), 'username':username,
               'screen':'Original', 'auth':'Mac', 'remember':True, 'reconnect':False,
               'clipboard':False, 'read_only':True}
    origin = time.monotonic()
    elapsed = lambda: round(1000 * (time.monotonic() - origin))
    with native_window(EXE, profile, password) as hwnd:
        def collect(seconds, phase):
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline:
                started = elapsed()
                row = sample(hwnd)
                report['samples'].append({'tMs':started, 'finishedMs':elapsed(), 'phase':phase, **row})
                time.sleep(.22)

        collect(12, 'idle after attach')
        if not any(row['readOnly'] and any(candidate['visible'] for candidate in row['sourceCandidates'])
                   for row in report['samples']):
            raise RuntimeError('Original screen did not provide a visible read-only dimension label')
        left, top, right, bottom = win32gui.GetWindowRect(hwnd)
        width, height = right-left, bottom-top
        # Only move the Windows viewer's edge. No button clicks or remote input.
        for label, dx, dy in [('grow', 150, 96), ('restore', 0, 0), ('grow again', 150, 96), ('restore again', 0, 0)]:
            report['actions'].append({'tMs':elapsed(), 'action':label, 'windowPixels':[width+dx, height+dy]})
            win32gui.SetWindowPos(hwnd, 0, 0, 0, width+dx, height+dy, 0x16)
            collect(3, label)
        collect(5, 'idle after local resizes')


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--report', type=Path, required=True)
    cli.add_argument('--expected-sha', required=True, help='SHA-256 of the build at the fixed QA path')
    cli.add_argument('--standard-wire', action='store_true',
                     help='Observe only protocol dimensions using the same executable in Standard share mode')
    args = cli.parse_args()
    report = {}
    try:
        run(report, args.expected_sha, standard_wire=args.standard_wire)
    except (ConnectionClosed, RuntimeError, ValueError, OSError, win32gui.error) as error:
        report['failure'] = str(error)
    finally:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False)+'\n', encoding='utf-8')
    method = 'Standard framebuffer' if args.standard_wire else 'UIA'
    print(report.get('failure') or f"{len(report['samples'])} {method} samples recorded")
    return int('failure' in report)


if __name__ == '__main__':
    raise SystemExit(main())
