"""Distinguish native original-screen source dimensions from local resize and UIA sampling."""

import argparse
from contextlib import ExitStack, contextmanager
import ctypes
import hashlib
import json
from pathlib import Path
import re
import shlex
from subprocess import TimeoutExpired
import time

from pywinauto.uia_element_info import UIAElementInfo
import win32gui
from websockets.exceptions import ConnectionClosed

from mac_fixture import credential_file, remote_fixture_process, saved_mac
from legacy_session import wait_for
from single_file_smoke import native_window
from studio_display import viewer, window_handle


ROOT = Path(__file__).resolve().parent.parent
EXE = ROOT / 'target/gpu-probe-isolated/hu-remote.exe'
DIMENSIONS = re.compile(r'^(\d+) × (\d+)$')

# Query-only Quartz entry points. Each round trip is bracketed on the same
# Windows monotonic clock as the toolbar. No GUI or pixel surfaces are opened.
MAC_DISPLAY_PROBE = r'''
import ctypes as c
import json
import select
import sys
import time

cg = c.CDLL('/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics')
u32 = c.c_uint32
pointer = c.c_void_p

class Point(c.Structure):
    _fields_ = [('x', c.c_double), ('y', c.c_double)]

class Size(c.Structure):
    _fields_ = [('width', c.c_double), ('height', c.c_double)]

class Rect(c.Structure):
    _fields_ = [('origin', Point), ('size', Size)]

def function(name, result, *arguments):
    method = getattr(cg, name)
    method.restype = result
    method.argtypes = arguments
    return method

active = function('CGGetActiveDisplayList', c.c_int32, u32, c.POINTER(u32), c.POINTER(u32))
bounds = function('CGDisplayBounds', Rect, u32)
copy_mode = function('CGDisplayCopyDisplayMode', pointer, u32)
release_mode = function('CGDisplayModeRelease', None, pointer)
width = function('CGDisplayModeGetWidth', c.c_size_t, pointer)
height = function('CGDisplayModeGetHeight', c.c_size_t, pointer)
pixel_width = function('CGDisplayModeGetPixelWidth', c.c_size_t, pointer)
pixel_height = function('CGDisplayModeGetPixelHeight', c.c_size_t, pointer)
refresh = function('CGDisplayModeGetRefreshRate', c.c_double, pointer)
mode_id = function('CGDisplayModeGetIODisplayModeID', c.c_int32, pointer)
main = function('CGDisplayIsMain', u32, u32)
builtin = function('CGDisplayIsBuiltin', u32, u32)

def snapshot():
    before = time.monotonic_ns()
    ids = (u32 * 32)()
    count = u32()
    error = active(len(ids), ids, c.byref(count))
    displays = []
    if not error:
        for display in sorted(ids[:count.value]):
            rect = bounds(display)
            mode = copy_mode(display)
            entry = {'id':display, 'main':bool(main(display)), 'builtIn':bool(builtin(display)),
                     'bounds':[rect.origin.x,rect.origin.y,rect.size.width,rect.size.height], 'mode':None}
            if mode:
                try:
                    entry['mode'] = {'logical':[width(mode),height(mode)],
                                     'pixel':[pixel_width(mode),pixel_height(mode)],
                                     'refreshHz':refresh(mode),'ioDisplayModeId':mode_id(mode)}
                finally:
                    release_mode(mode)
            displays.append(entry)
    return {'cgError':error,'displays':displays,'atMacMonotonicNs':before,
            'queryMacNs':time.monotonic_ns()-before,'possiblyTruncated':count.value==len(ids)}

for _ in range(300):
    if not select.select([sys.stdin], [], [], 7)[0] or sys.stdin.readline() != 'sample\n':
        break
    print(json.dumps(snapshot(), allow_nan=False), flush=True)
'''


@contextmanager
def mac_display_sampler(report, elapsed):
    command = '/usr/bin/python3 -u -c ' + shlex.quote(MAC_DISPLAY_PROBE)
    rows = report['macDisplaySamples'] = []
    with remote_fixture_process(command, capture_errors=True) as process:
        def sample_display(phase):
            before = elapsed()
            process.stdin.write(b'sample\n')
            process.stdin.flush()
            response = process.stdout.readline(16_384)
            after = elapsed()
            if not response.endswith(b'\n'):
                raise RuntimeError('Read-only Quartz display query did not return a complete sample')
            rows.append({'tMs':before, 'finishedMs':after, 'phase':phase, **json.loads(response)})

        try:
            yield sample_display
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=10)
            except TimeoutExpired:
                process.kill()
                process.wait(timeout=3)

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


def run(report, expected_sha, standard_wire=False, mac_displays=False):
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
    with ExitStack() as scopes:
        if mac_displays:
            probe = scopes.enter_context(mac_display_sampler(report, elapsed))
            probe('before native launch')
        hwnd = scopes.enter_context(native_window(EXE, profile, password))

        def collect(seconds, phase):
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline:
                if mac_displays:
                    probe(phase)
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
    path = cli.add_mutually_exclusive_group()
    path.add_argument('--standard-wire', action='store_true',
                     help='Observe only protocol dimensions using the same executable in Standard share mode')
    path.add_argument('--mac-displays', action='store_true',
                      help='Pair native toolbar sampling with read-only Mac active-display metadata over SSH')
    args = cli.parse_args()
    report = {}
    try:
        run(report, args.expected_sha, standard_wire=args.standard_wire, mac_displays=args.mac_displays)
    except (ConnectionClosed, RuntimeError, ValueError, OSError, TimeoutExpired, win32gui.error) as error:
        report['failure'] = str(error)
    finally:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False)+'\n', encoding='utf-8')
    method = 'Standard framebuffer' if args.standard_wire else 'UIA'
    print(report.get('failure') or f"{len(report['samples'])} {method} samples recorded")
    return int('failure' in report)


if __name__ == '__main__':
    raise SystemExit(main())
