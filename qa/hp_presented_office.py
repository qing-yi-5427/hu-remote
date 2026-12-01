"""Observe coherent source frame IDs on the Windows desktop during an isolated Mac session."""
import argparse
import ctypes
import json
import math
from pathlib import Path
import subprocess
import time

from clipboard_preflight import session_state
from hp_readback_effect import INSTALL, measure, observe_session
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from studio_display import studio_release_hash, viewer, window_handle


STATE = """Promise.all([import('./noVNC/app/ui.js'),import('./noVNC/core/util/browser.js')]).then(([{default:ui},browser])=>{
    const r=ui.rfb,h=r?._ardHp,s=h?._sink,box=s?._canvas?.getBoundingClientRect();
    if (!r?.viewOnly || !ui.connected || !r._ardEncryptionEnabled || !r.ardOnVirtualDisplay?.() ||
        document.visibilityState!=='visible' || h?.state!=='streaming' || !box) return null;
    return {codec:h.video.codec, stripes:h.video.stripes, media:[h.video.width,h.video.height],
        wideGamut:window.matchMedia('(color-gamut: p3)').matches,
        nativeSelection:{requested:window.perchDeskNativePresentation===true, allowed:s._allowGpu,
            windowsViewer:!!r._mirraWindowsViewer, cursorUris:browser.supportsCursorURIs,
            touch:browser.isTouchDevice, maxTouchPoints:navigator.maxTouchPoints},
        physicalViewport:[box.left,box.top,box.width,box.height].map(v=>Math.round(v*devicePixelRatio)),
        renderer:s.stats.renderer, decoder:s.stats.decoder, commits:s.stats.commits,
        placement:s._gpuPlacementKey, nativePictureConfirmed:s._fullShown, nativeLayout:s.stats.nativeLayout,
        decoded:s.stats.decoded, dropped:s.stats.dropped, pictures:h.stats.pictures,
        authFailures:h.stats.authFailures, transport:s._decoder?.transportStats};
})"""


def validate(state, native_requested):
    if (not state or state['media'] != [3840, 2160] or state['physicalViewport'] != [0, 0, 3840, 2160]
            or state['codec'] != 'hevc' or state['stripes'] != 4):
        raise RuntimeError('Expected visible fullscreen 4K HEVC/4 on the encrypted virtual display')
    if native_requested and not str(state['renderer']).startswith('D3D11 I444'):
        raise RuntimeError(f"The native GPU presenter is inactive ({state['renderer']}, P3={state['wideGamut']})")
    return state


def summarize(capture, frequency):
    events = capture['visibleCaptures']
    if len(events) < 2:
        raise RuntimeError('Fewer than two distinct frame IDs reached the Windows display')
    gaps = [(end[1] - start[1]) * 1000 / frequency for start, end in zip(events, events[1:])]
    if min(gaps) <= 0:
        raise RuntimeError('Presentation timestamps did not advance')
    ordered = sorted(gaps)
    ids = [event[3] for event in events]
    deltas = [(end - start) % 65536 for start, end in zip(ids, ids[1:])]
    segments = [0] * math.floor(capture['seconds'] / 5)
    for elapsed_us, _, _, _ in events:
        segment = elapsed_us // 5_000_000
        if segment < len(segments):
            segments[segment] += 1
    return {
        'observedPictures': len(events),
        'fiveSecondRates': [count / 5 for count in segments],
        'updatesPerSecond': round((len(events) - 1) * frequency / (events[-1][1] - events[0][1]), 3),
        'gapMs': {label: round(ordered[math.ceil(len(ordered) * quantile) - 1], 3)
                  for label, quantile in [('p50', .5), ('p95', .95), ('p99', .99), ('max', 1)]},
        'missedSourceIds': sum(delta - 1 for delta in deltas if 0 < delta < 32768),
        'reversedSourceIds': sum(delta >= 32768 for delta in deltas),
        'firstSourceId': ids[0],
        'lastSourceId': ids[-1],
    }


def capture_markers(options, hwnd, fixture, result, seconds, frequency):
    result['sourceStart'] = fixture.sample_timing()
    command = [str(options.probe), str(hwnd), str(seconds), options.backend]
    if fixture.presentation_nonce is not None:
        command.append(fixture.presentation_nonce)
    measured = subprocess.run(command, capture_output=True, text=True, timeout=seconds + 15)
    result['sourceEnd'] = fixture.sample_timing()
    if measured.returncode:
        raise RuntimeError(measured.stderr.strip() or 'No screen measurement returned')
    result['physical'] = capture = json.loads(measured.stdout)
    if fixture.presentation_nonce is not None and capture.get('officeGuard') is None:
        raise RuntimeError('The probe did not check the nonce in all four office stripes')
    result['summary'] = summary = summarize(capture, frequency)
    if (capture['unverifiedAfterStart'] or capture['mixedStripeSamples'] or summary['reversedSourceIds'] or
            summary['lastSourceId'] > result['sourceEnd']['drawCalls']):
        result['captureFailure'] = 'The sampled output contained unverified, mixed or out-of-sequence frame IDs'


def recover_shared(dev, options, hwnd, fixture, result):
    display = fixture_display_id(dev)
    started_at = time.monotonic()
    dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
        const r=ui.rfb, session=r?._ardHp, gpu=session?._sink?._decoder;
        if (!r?.viewOnly || !r._ardEncryptionEnabled || !r.ardOnVirtualDisplay?.() ||
            session.video?.codec!=='hevc' || !gpu?.nativePresentation) throw Error('Native fixture is unavailable');
        window.qaSameSharedSession=()=>ui.rfb===r && r._ardHp===session &&
            session.state==='streaming' && session.video?.codec==='hevc' &&
            session._sink?._fullShown && session._sink?.stats?.renderer==='WebGL2 I444';
        gpu.socket.close(1000,'QA presenter loss');
    })""")
    wait_for(lambda: dev.js('qaSameSharedSession()'), 18, 'Loss of native presenter did not recover in shared HEVC')
    result['recoveredAfterMs'] = round((time.monotonic() - started_at) * 1000)
    if fixture_display_id(dev) != display:
        raise RuntimeError('Virtual display changed during native presenter recovery')
    result['recoveredWindow'] = {}
    capture_markers(options, hwnd, fixture, result['recoveredWindow'], 2, result['timestampFrequency'])
    result['recoveredState'] = validate(dev.js(STATE), False)


def run(options, result):
    frequency = ctypes.c_longlong()
    if not ctypes.windll.kernel32.QueryPerformanceFrequency(ctypes.byref(frequency)):
        raise RuntimeError('Windows performance counter unavailable')
    window_capture = options.backend.startswith('window')
    result.update(executableSha256=studio_release_hash(options.exe), requestedNativeGpu=options.native_gpu,
                  windowsSessionState=session_state(),
                  method=(f'Windows composite window ({options.backend}), fine rail and tall same-frame nonce guards'
                          if window_capture else 'DXGI desktop output, fine row and frame markers') + ', no stored pixels',
                  fixtureAnimation='disabled' if options.no_fixture_animation else 'system default',
                  timestampFrequency=10_000_000 if window_capture else frequency.value)
    with (viewer('highperf', '4k', executable=options.exe, native_gpu=options.native_gpu, mute_audio=True) as (dev, pid),
          observe_session(dev, result)):
        dev.js("window.ipc.postMessage('fullscreen')")
        wait_for(lambda: (state := dev.js(STATE)) and state['physicalViewport'] == [0, 0, 3840, 2160]
                 and state['commits'] > 0,
                 30, 'The default session did not present fullscreen 4K')
        display = fixture_display_id(dev)
        duration = options.seconds * 3 + 50 if options.endpoints else options.seconds + 38
        if options.recover_native:
            duration += 25
        with mac_native_fixture(lifetime=duration, workload='office', dev=dev, passive_front=True,
                                office_guard=window_capture, no_office_animation=options.no_fixture_animation) as fixture:
            result['isolationAudit'] = fixture.audit
            if fixture.audit['targetDisplay'] != display:
                raise RuntimeError('Test window placement changed')
            result['start'] = dev.js(STATE)
            validate(result['start'], options.native_gpu)
            dev.js(INSTALL)
            hwnd = window_handle(pid).value
            if options.endpoints:
                result['beforeCapture'] = {}
                capture_markers(options, hwnd, fixture, result['beforeCapture'], 2, result['timestampFrequency'])
                time.sleep(1)
                result['withoutCapture'] = []
                for _ in range(3):
                    interval = measure(dev, fixture, pid, options.seconds, False, False, 'timer')
                    result['withoutCapture'].append(interval)
                result['afterCapture'] = {}
                capture_markers(options, hwnd, fixture, result['afterCapture'], 2, result['timestampFrequency'])
            else:
                capture_markers(options, hwnd, fixture, result, options.seconds, result['timestampFrequency'])
            result['end'] = dev.js(STATE)
            validate(result['end'], options.native_gpu)
            if options.recover_native:
                recover_shared(dev, options, hwnd, fixture, result)
            for section in (result, *(result.get(k, {}) for k in ('beforeCapture', 'afterCapture', 'recoveredWindow'))):
                if 'captureFailure' in section:
                    raise RuntimeError(section['captureFailure'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--probe', type=Path, default=Path('target/present-probe/release/hu-present-probe.exe'))
    parser.add_argument('--seconds', type=int, default=20, choices=range(5, 61))
    route = parser.add_mutually_exclusive_group()
    route.add_argument('--native-gpu', action='store_true')
    route.add_argument('--auto-gpu', dest='native_gpu', action='store_const', const='auto',
                       help='Use the production launcher policy and require native output on this wide-gamut test PC')
    parser.add_argument('--recover-native', action='store_true',
                        help='Close the native presenter and verify same-session HEVC recovery in the composed window')
    parser.add_argument('--endpoints', action='store_true',
                        help='Check window pixels before and after three uninterrupted timed intervals')
    parser.add_argument('--backend', choices=['desktop', 'window', 'window-fp16'], default='window')
    parser.add_argument('--no-fixture-animation', action='store_true',
                        help='Disable only the disposable AppKit window show/hide animation for a paired test')
    args = parser.parse_args()
    if args.recover_native and not args.native_gpu:
        parser.error('--recover-native requires --native-gpu')
    if not args.probe.is_file():
        parser.error('Build qa/present-probe with --release --target-dir target/present-probe first')
    report = {}
    try:
        run(args, report)
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as error:
        report['failure'] = str(error)
    args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
    print(report.get('failure') or report.get('summary')
          or [s['counterRates']['paintedRefreshes'] for s in report.get('withoutCapture', [])])
    raise SystemExit(int('failure' in report))
