"""Read settled synthetic seam colors and small text from the Studio window with WGC."""

import argparse
import ctypes
import json
from pathlib import Path
import subprocess
import time

import win32gui

from clipboard_preflight import session_state
from hp_readback_effect import observe_session
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from small_text import reference_crop
from studio_display import studio_release_hash, viewer, window_handle


SHAPE = [3840, 2100]
IMAGE = [0, 2, *SHAPE]
STATE = """Promise.all([import('./noVNC/app/ui.js'),import('./noVNC/core/util/browser.js')])
    .then(([{default:ui},{isTouchDevice,supportsCursorURIs}])=>{
    const r=ui.rfb, h=r?._ardHp, sink=h?._sink, box=sink?._canvas?.getBoundingClientRect();
    if (!r?.viewOnly || !ui.connected || !r._ardEncryptionEnabled || !r.ardOnVirtualDisplay?.() ||
        document.visibilityState!=='visible' || h?.state!=='streaming' || !box ||
        new URLSearchParams(location.search).get('deskClipboard')!=='0') return null;
    return {codec:h.video.codec, stripes:h.video.stripes, media:[h.video.width,h.video.height],
        dpr:devicePixelRatio, wideGamut:window.matchMedia('(color-gamut: p3)').matches,
        imagePhysical:[box.left,box.top,box.width,box.height].map(value=>value*devicePixelRatio),
        stride:sink._stripeHeight, renderer:sink.stats.renderer, decoder:sink.stats.decoder,
        commits:sink.stats.commits, transport:sink._decoder?.transportStats,
        nativeGate:{runtimeOptIn:window.perchDeskNativePresentation===true, windowsViewer:!!r._mirraWindowsViewer,
            sinkAllows:!!sink._allowGpu, isTouchDevice, supportsCursorURIs, maxTouchPoints:navigator.maxTouchPoints}};
})"""


def matches_geometry(state):
    return (state and state['dpr'] == 1.5 and state['media'] == SHAPE and state['codec'] == 'hevc' and
            state['stripes'] == 4 and state['commits'] > 0 and
            all(abs(a-b) < .01 for a,b in zip(state['imagePhysical'], IMAGE)))


def guarded_fixture(fixture):
    geometry = fixture.geometry()
    return (geometry['onScreen'] == 1 and geometry['activeSpace'] == 1 and geometry['sessionLocked'] != 1)


def run(args, report):
    report.update(buildSha256=studio_release_hash(args.exe), requestedNativeGpu=args.native_gpu,
                  method=f'Windows Graphics Capture of the Studio HWND composition in {args.capture_format}',
                  settledSeconds=args.settle,
                  windowsSessionState=session_state(), physicalScanoutMeasured=False,
                  source='Virtual Mac seam fixture, four original sRGB columns plus a Display P3 magenta column, '
                         'white 9/11/13/15 pt Menlo glyphs on black. Both per-fixture identifier rows are checked in '
                         'the same composite window frame before the metric regions are read.',
                  systemPixelsSaved=False, clipboardEnabled=False)
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    with (viewer('highperf', 'auto', executable=args.exe, native_gpu=args.native_gpu, mute_audio=True,
                 codec='hevc') as (dev, pid), observe_session(dev, report)):
        hwnd = window_handle(pid).value
        win32gui.ShowWindow(hwnd, 3)
        def settled_geometry():
            state = dev.js(STATE)
            return state if matches_geometry(state) else None
        state = wait_for(settled_geometry, 30, 'The encrypted virtual display did not reach the baseline 3840×2100 shape')
        report['initial'] = state
        client = win32gui.GetClientRect(hwnd)
        if client != (0, 0, 3840, 2160):
            raise RuntimeError('The baseline client must be a 3840×2160 Studio window')
        if args.native_gpu and not state['renderer'].startswith('D3D11 I444'):
            raise RuntimeError(f"The opt-in D3D11 path did not remain active (renderer {state['renderer']})")
        display = fixture_display_id(dev)
        with mac_native_fixture(workload='seam-probe', lifetime=args.settle + 38, dev=dev,
                                passive_front=True, seam_wide=True) as fixture:
            report['isolationAudit'] = fixture.audit
            source = fixture.scale_screen()
            report['sourceDisplay'] = source
            if (fixture.audit['targetDisplay'] != display or source['backingScale'] != 2 or
                    [p*source['backingScale'] for p in source['logicalPoints']] != SHAPE):
                raise RuntimeError('The guarded Mac AppKit surface changed its baseline geometry')
            nonce, rectangle, raw = fixture.text_reference()
            reference = reference_crop(nonce, rectangle, raw)
            del raw
            if not guarded_fixture(fixture):
                raise RuntimeError('The verified passive test window was not visible on the Mac')
            time.sleep(args.settle)
            state = settled_geometry()
            if not state or not guarded_fixture(fixture):
                raise RuntimeError('The virtual test surface changed before capture')
            if args.native_gpu and not state['renderer'].startswith('D3D11 I444'):
                raise RuntimeError(f"The opt-in D3D11 path switched to {state['renderer']}")
            if type(state['stride']) is not int or not 525 <= state['stride'] <= 695:
                raise RuntimeError('The decoded stripe boundary was not available')
            report['settled'] = state
            if args.cover_webview:
                # An opaque, non-excluded DOM layer covers every browser canvas. Only a
                # separately composed native visual can still reproduce this run's nonce.
                covered = dev.js("""(async () => {
                    const cover = document.createElement('div');
                    cover.style.cssText='position:fixed;inset:0;z-index:2147483647;background:#415263;pointer-events:auto';
                    document.body.append(cover);
                    await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
                    return [[2,2],[innerWidth-3,2],[2,innerHeight-3],[innerWidth-3,innerHeight-3],
                        [innerWidth/2,innerHeight/2]].every(([x,y])=>document.elementFromPoint(x,y)===cover);
                })()""")
                if not covered:
                    raise RuntimeError('The opaque WebView test layer did not cover its viewport')
                report['browserCanvasesCovered'] = True
            result = subprocess.run([str(args.probe), str(hwnd), str(pid), str(state['stride']), nonce,
                                     args.capture_format],
                                    input=reference, capture_output=True, timeout=12)
            if result.returncode:
                raise RuntimeError(result.stderr.decode('utf-8', 'replace').strip() or 'The scoped WGC read failed')
            final = settled_geometry()
            if (not final or final['renderer'] != state['renderer'] or final['stride'] != state['stride'] or
                    fixture_display_id(dev) != display or not guarded_fixture(fixture)):
                raise RuntimeError('The guarded test window changed during sampling')
            report['final'] = final
            report['window'] = sampled = json.loads(result.stdout)
            if sampled['matchingNonceRows'] != 2 or any(edge['maxDecodedRailErrorPixels'] for edge in sampled['seams']):
                raise RuntimeError('The window readback did not match the exact synthetic geometry')
            if any(glyph['referenceStrokePixels'] == 0 for glyph in sampled['glyphs']):
                raise RuntimeError('The synthetic glyph reference had no strokes')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    route = parser.add_mutually_exclusive_group()
    route.add_argument('--native-gpu', action='store_true')
    route.add_argument('--auto-gpu', dest='native_gpu', action='store_const', const='auto')
    parser.add_argument('--probe', type=Path, default=Path('target/present-probe/release/hu-window-clarity.exe'))
    parser.add_argument('--capture-format', choices=['fp16','bgra8'], default='fp16')
    parser.add_argument('--settle', type=int, choices=range(0, 21), default=10)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--cover-webview', action='store_true',
                        help='Cover all browser canvases before the guarded native layer measurement')
    args = parser.parse_args()
    if not args.probe.is_file():
        parser.error('Build the hu-window-clarity bin in qa/present-probe first')
    report = {}
    try:
        run(args, report)
    except (RuntimeError, OSError, subprocess.TimeoutExpired, ValueError) as error:
        report['failure'] = str(error)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')
    print(report.get('failure') or {'renderer':report['settled']['renderer'], 'report':str(args.report)})
    return int('failure' in report)


if __name__ == '__main__':
    raise SystemExit(main())
