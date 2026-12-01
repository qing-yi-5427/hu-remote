"""Read guarded synthetic seam, glyph and tail-frame pixels from the Studio window."""

import argparse
from contextlib import contextmanager
import ctypes
import json
import math
from pathlib import Path
import subprocess
import time

import win32gui
from websockets.exceptions import ConnectionClosed

from clipboard_preflight import session_state
from hp_readback_effect import observe_session
from launcher_live import launcher_viewer
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from small_text import reference_crop
from studio_display import studio_release_hash, viewer, window_handle


SHAPE = [3840, 2100]
IMAGE = [0, 2, *SHAPE]
REFERENCE_HEVC_STRIDE = 528
VIDEO_RENDERER = 'Video compositor'
# The four full-height sRGB colors in VisualFixture.palette, left to right.
FIXTURE_SRGB = ((.89, .14, .40), (.14, .82, .48), (.97, .70, .13), (.35, .17, .88))
SWATCH_CENTERS = (3231, 3293, 3355, 3417)
TEXT_POINTS = (9, 11, 13, 15)
STATE = """Promise.all([import('./noVNC/app/ui.js'),import('./noVNC/core/util/browser.js')])
    .then(([{default:ui},{isTouchDevice,supportsCursorURIs}])=>{
    const r=ui.rfb, h=r?._ardHp, sink=h?._sink, renderer=sink?.stats.renderer;
    const video=TRACK_VIDEO && renderer==='Video compositor' ? sink?._videoPresenter?.video : null;
    const box=(video ?? sink?._canvas)?.getBoundingClientRect();
    if (!r?.viewOnly || !ui.connected || !r._ardEncryptionEnabled || !r.ardOnVirtualDisplay?.() ||
        document.visibilityState!=='visible' || h?.state!=='streaming' || !box ||
        new URLSearchParams(location.search).get('deskClipboard')!=='0') return null;
    let videoState;
    if (video instanceof HTMLVideoElement) {
        let tracker=window.qaClarityVideo;
        if (tracker?.video!==video) {
            tracker={video, generation:(tracker?.generation ?? 0)+1, presentedFrames:0};
            window.qaClarityVideo=tracker;
            const onFrame=(_, metadata)=>{
                if (window.qaClarityVideo!==tracker || !video.isConnected) return;
                tracker.presentedFrames=metadata.presentedFrames;
                video.requestVideoFrameCallback(onFrame);
            };
            video.requestVideoFrameCallback?.(onFrame);
        }
        const css=getComputedStyle(video);
        videoState={generation:tracker.generation, presentedFrames:tracker.presentedFrames,
            size:[video.videoWidth,video.videoHeight], readyState:video.readyState,
            visible:video.isConnected && css.display!=='none' && css.visibility==='visible' && Number(css.opacity)>0};
    }
    return {codec:h.video.codec, stripes:h.video.stripes, media:[h.video.width,h.video.height],
        dpr:devicePixelRatio, wideGamut:window.matchMedia('(color-gamut: p3)').matches,
        imagePhysical:[box.left,box.top,box.width,box.height].map(value=>value*devicePixelRatio),
        stride:sink._stripeHeight, renderer, decoder:sink.stats.decoder, video:videoState,
        commits:sink.stats.commits, mediaGeneration:h._reofferGen, transport:sink._decoder?.transportStats,
        nativeGate:{runtimeOptIn:window.perchDeskNativePresentation===true, windowsViewer:!!r._mirraWindowsViewer,
            sinkAllows:!!sink._allowGpu, isTouchDevice, supportsCursorURIs, maxTouchPoints:navigator.maxTouchPoints}};
})"""


def matches_geometry(state, *, h264_video=False):
    codec, stripes = ('h264', 1) if h264_video else ('hevc', 4)
    return (state and state['dpr'] == 1.5 and state['media'] == SHAPE and state['codec'] == codec and
            state['stripes'] == stripes and state['commits'] > 0 and
            len(state['imagePhysical']) == len(IMAGE) and
            all(abs(a-b) < .01 for a,b in zip(state['imagePhysical'], IMAGE)))


def active_video(state):
    video = state.get('video') if state else None
    return (video and state['renderer'] == VIDEO_RENDERER and video['visible'] and
            video['readyState'] >= 2 and video['size'] == SHAPE and video['presentedFrames'] > 0)


def guarded_fixture(fixture):
    geometry = fixture.geometry()
    return (geometry['onScreen'] == 1 and geometry['activeSpace'] == 1 and geometry['sessionLocked'] != 1)


@contextmanager
def open_viewer(args, report):
    if args.h264_video:
        with launcher_viewer(args.exe, require_single=True, mute_audio=True) as (dev, pid, entry):
            report['launcher'] = {**entry, 'requestedCodec':'auto', 'requestedGpu':'auto'}
            if not entry['autoHighPerformance']:
                raise RuntimeError('The launcher did not use Auto video codec, density and GPU')
            yield dev, pid
    else:
        with viewer('highperf', 'auto', executable=args.exe, native_gpu=args.native_gpu, mute_audio=True,
                    codec='hevc') as connection:
            yield connection


def capture_window(args, hwnd, pid, stride, nonce, reference, phase=None):
    command = [str(args.probe), str(hwnd), str(pid), str(stride), nonce, args.capture_format]
    if phase:
        command.append(phase)
    result = subprocess.run(command, input=reference, capture_output=True, timeout=12)
    if result.returncode:
        raise RuntimeError(result.stderr.decode('utf-8', 'replace').strip() or 'The scoped WGC read failed')
    return json.loads(result.stdout)


def srgb8(code):
    return math.floor(max(0, min(1, code)) * 255 + .5)


def relative_linear_to_srgb8(linear):
    linear = max(0, min(1, linear))
    return srgb8(12.92 * linear if linear <= .0031308 else 1.055 * linear ** (1 / 2.4) - .055)


def swatch_phase(sample):
    edges = sample['seams']
    rows = [edge['backingRow'] for edge in edges]
    if (sample['matchingNonceRows'] != 2 or sample['physicalImage'] != IMAGE or
            sample['clientPixels'] != [3840, 2160] or sample['dpr'] != 1.5 or
            not sample['wideGamutMeasurable'] or rows != [REFERENCE_HEVC_STRIDE * n for n in (1, 2, 3)]):
        raise RuntimeError('The FP16 sample did not confirm the fixture geometry or nonce')
    if any([(patch['centerX'], patch['fixtureColor']) for patch in edge['patches'][:4]] !=
           [(x, 'sRGB solid') for x in SWATCH_CENTERS] for edge in edges):
        raise RuntimeError('The window did not report the four expected sRGB fixture columns')
    glyphs = sample['glyphs']
    if [glyph['macLogicalPoints'] for glyph in glyphs] != list(TEXT_POINTS) or any(
            glyph['referenceStrokePixels'] < 1 for glyph in glyphs):
        raise RuntimeError('The synthetic reference did not include the four expected sizes')
    black, white = sample['referenceBlackLuma'], sample['referenceWhiteLuma']
    if not math.isfinite(black) or not math.isfinite(white) or white <= black:
        raise RuntimeError('The same-window FP16 black and white reference is invalid')
    swatches = []
    for index, nominal in enumerate(FIXTURE_SRGB):
        expected = [srgb8(code) for code in nominal]
        measured = [[relative_linear_to_srgb8(channel) for channel in edge['patches'][index][side]]
                    for edge in edges for side in ('before', 'after')]
        error = [[measured_code - target_code for measured_code, target_code in zip(rgb, expected)]
                 for rgb in measured]
        swatches.append({'centerX':SWATCH_CENTERS[index], 'referenceSrgb8':expected, 'windowSrgb8':measured,
                         'signedError8bit':error, 'maxAbsError8bit':max(abs(v) for values in error for v in values)})
    return {'fixturePhase':sample['fixturePhase'], 'clientPixels':sample['clientPixels'],
            'physicalImage':sample['physicalImage'], 'dpr':sample['dpr'], 'matchingNonceRows':sample['matchingNonceRows'],
            'captureAdapter':sample['captureAdapter'], 'referenceBlackScRgbLuma':black, 'fullWhiteScRgbLuma':white,
            'maxRailErrorPixelsByRow':[edge['maxDecodedRailErrorPixels'] for edge in edges], 'glyphs':glyphs,
            'swatches':swatches, 'maxAbsError8bit':max(row['maxAbsError8bit'] for row in swatches)}


def swatch_difference(first, last):
    by_color = []
    for before, after in zip(first['swatches'], last['swatches']):
        steps = [[new - old for old, new in zip(before_rgb, after_rgb)]
                 for before_rgb,after_rgb in zip(before['windowSrgb8'], after['windowSrgb8'])]
        by_color.append({'centerX':before['centerX'], 'signedDelta8bit':steps,
                         'maxAbsDelta8bit':max(abs(v) for rgb in steps for v in rgb)})
    return {'swatches':by_color, 'maxAbsSwatchDelta8bit':max(sample['maxAbsDelta8bit'] for sample in by_color),
            'fullWhiteScRgbLumaDelta':round(last['fullWhiteScRgbLuma'] - first['fullWhiteScRgbLuma'], 5),
            'glyphDeltas':[{'points':before['macLogicalPoints'], 'strokeF1Delta':round(after['strokeF1'] - before['strokeF1'], 5),
                            'contrastDelta8bit':round(after['windowContrast8bit'] - before['windowContrast8bit'], 5)}
                           for before,after in zip(first['glyphs'], last['glyphs'])]}


def run(args, report):
    report.update(buildSha256=studio_release_hash(args.exe), requestedNativeGpu=args.native_gpu,
                  method=f'Windows Graphics Capture of the Studio HWND composition in {args.capture_format}',
                  settledSeconds=args.settle,
                  windowsSessionState=session_state(), physicalScanoutMeasured=False,
                  source='Virtual Mac seam fixture, four original sRGB columns plus a Display P3 magenta column, '
                         'white 9/11/13/15 pt Menlo glyphs on black. Both per-fixture identifier rows are checked in '
                         'the same composite window frame before the metric regions are read.',
                  systemPixelsSaved=False, clipboardEnabled=False)
    if args.h264_video:
        report.update(requestedNativeGpu='auto', referenceSeamRows=[REFERENCE_HEVC_STRIDE*n for n in (1, 2, 3)],
                      referenceSeamMeaning='Historic HEVC boundaries sampled within an unstriped H.264 picture')
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    with open_viewer(args, report) as (dev, pid), observe_session(dev, report):
        hwnd = window_handle(pid).value
        win32gui.ShowWindow(hwnd, 3)
        state_expression = STATE.replace('TRACK_VIDEO', 'true' if args.h264_video else 'false')

        def settled_geometry():
            state = dev.js(state_expression)
            if state:
                report['lastViewportState'] = state
            return state if matches_geometry(state, h264_video=args.h264_video) else None

        expected_route = 'H.264/1' if args.h264_video else 'HEVC/4'
        state = wait_for(settled_geometry, 30,
                         f'The encrypted virtual display did not reach 3840×2100 with {expected_route}')
        report['initial'] = state
        client = win32gui.GetClientRect(hwnd)
        if client != (0, 0, 3840, 2160):
            raise RuntimeError('The baseline client must be a 3840×2160 Studio window')
        if args.native_gpu and not state['renderer'].startswith('D3D11 I444'):
            raise RuntimeError(f"The opt-in D3D11 path did not remain active (renderer {state['renderer']})")
        display = fixture_display_id(dev)
        with mac_native_fixture(workload='seam-probe', lifetime=args.settle + (62 if args.h264_video else 38), dev=dev,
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
            if args.h264_video:
                fixture.seam_motion(True)

                def moving_video():
                    state = settled_geometry()
                    return state if active_video(state) else None

                report['moving'] = wait_for(moving_video, 20, 'The real H.264 video compositor never became visible')
                report['movingWindow'] = capture_window(args, hwnd, pid, REFERENCE_HEVC_STRIDE,
                                                        nonce, reference, 'moving')
                before_stop = moving_video()
                if not before_stop or not guarded_fixture(fixture) or fixture_display_id(dev) != display:
                    raise RuntimeError('The guarded video route changed while the moving marker was sampled')
                report['beforeStop'] = before_stop
                fixture.seam_motion(False)
                if args.srgb_swatches:
                    report['immediateStaticWindow'] = capture_window(args, hwnd, pid, REFERENCE_HEVC_STRIDE,
                                                                    nonce, reference, 'static')
                    hold_started = time.monotonic()
                    state = settled_geometry()
                    if (not active_video(state) or state['video']['generation'] != before_stop['video']['generation'] or
                            state['mediaGeneration'] != before_stop['mediaGeneration'] or not guarded_fixture(fixture) or
                            fixture_display_id(dev) != display):
                        raise RuntimeError('The H.264 video changed while sampling the first static surface')

            time.sleep(args.settle)
            state = settled_geometry()
            if not state or not guarded_fixture(fixture):
                raise RuntimeError('The virtual test surface changed before capture')
            if args.native_gpu and not state['renderer'].startswith('D3D11 I444'):
                raise RuntimeError(f"The opt-in D3D11 path switched to {state['renderer']}")
            if args.h264_video:
                if not active_video(state) or state['video']['generation'] != before_stop['video']['generation']:
                    raise RuntimeError('The real H.264 video surface was replaced or hidden before the tail sample')
                measurement_stride = REFERENCE_HEVC_STRIDE
            elif type(state['stride']) is not int or not 525 <= state['stride'] <= 695:
                raise RuntimeError('The decoded stripe boundary was not available')
            else:
                measurement_stride = state['stride']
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
            if args.srgb_swatches:
                report['observedStaticHoldSeconds'] = round(time.monotonic() - hold_started, 3)
            report['window'] = sampled = capture_window(
                args, hwnd, pid, measurement_stride, nonce, reference, 'static' if args.h264_video else None)
            final = settled_geometry()
            if (not final or final['renderer'] != state['renderer'] or final.get('stride') != state.get('stride') or
                    fixture_display_id(dev) != display or not guarded_fixture(fixture)):
                raise RuntimeError('The guarded test window changed during sampling')
            report['final'] = final
            if args.h264_video:
                if (not active_video(final) or final['video']['generation'] != before_stop['video']['generation'] or
                        final['video']['presentedFrames'] <= before_stop['video']['presentedFrames'] or
                        report['movingWindow']['fixturePhase'] != 'moving' or sampled['fixturePhase'] != 'static' or
                        report['movingWindow']['matchingNonceRows'] != 2 or sampled['matchingNonceRows'] != 2):
                    raise RuntimeError('No later authenticated static picture reached the original H.264 video surface')
                if [edge['backingRow'] for edge in sampled['seams']] != report['referenceSeamRows']:
                    raise RuntimeError('The H.264 readback omitted a historical HEVC seam row')
                report['verifiedMotionToStatic'] = True
            if sampled['matchingNonceRows'] != 2 or any(edge['maxDecodedRailErrorPixels'] for edge in sampled['seams']):
                raise RuntimeError('The window readback did not match the exact synthetic geometry')
            if any(glyph['referenceStrokePixels'] == 0 for glyph in sampled['glyphs']):
                raise RuntimeError('The synthetic glyph reference had no strokes')
            if args.srgb_swatches:
                if (final['mediaGeneration'] != before_stop['mediaGeneration'] or
                        report['moving']['mediaGeneration'] != before_stop['mediaGeneration'] or
                        report['moving']['video']['generation'] != before_stop['video']['generation'] or
                        report['immediateStaticWindow']['fixturePhase'] != 'static'):
                    raise RuntimeError('The verified moving and held windows did not use one H.264 media generation')
                moving, first_static, held = (swatch_phase(report[key]) for key in
                                              ('movingWindow', 'immediateStaticWindow', 'window'))
                report['srgbSwatches'] = {
                    'conversion':('FP16 linear scRGB, normalized with each sample’s measured fixture black and full white. '
                                  'Clip relative channels to [0,1], apply the sRGB transfer function, then round 255×value to nearest code.'),
                    'colorReference':'Nominal AppKit sRGB fixture colors in source coordinates.',
                    'sampleOrder':[{'backingRow':row, 'side':side} for row in report['referenceSeamRows']
                                   for side in ('above','below')],
                    'moving':moving, 'firstStatic':first_static, 'heldStatic':held,
                    'movingToHeldDelta':swatch_difference(moving, held), 'holdDelta':swatch_difference(first_static, held),
                }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    route = parser.add_mutually_exclusive_group()
    route.add_argument('--native-gpu', action='store_true')
    route.add_argument('--auto-gpu', dest='native_gpu', action='store_const', const='auto')
    route.add_argument('--h264-video', action='store_true',
                       help='Use the saved-profile launcher with Auto codec/GPU; require the real H.264 video path')
    parser.add_argument('--probe', type=Path, default=Path('target/present-probe/release/hu-window-clarity.exe'))
    parser.add_argument('--capture-format', choices=['fp16','bgra8'], default='fp16')
    parser.add_argument('--settle', type=int, choices=range(0, 21))
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--cover-webview', action='store_true',
                        help='Cover all browser canvases before the guarded native layer measurement')
    parser.add_argument('--srgb-swatches', action='store_true',
                        help='Compare guarded moving and held H.264 swatches with the four AppKit sRGB references')
    args = parser.parse_args()
    if args.h264_video and args.cover_webview:
        parser.error('The H.264 video measurement requires the browser surface to stay visible')
    if args.srgb_swatches and (not args.h264_video or args.capture_format != 'fp16'):
        parser.error('--srgb-swatches requires --h264-video and --capture-format fp16')
    if args.settle is None:
        args.settle = 2 if args.h264_video and not args.srgb_swatches else 10
    if not args.probe.is_file():
        parser.error('Build the hu-window-clarity bin in qa/present-probe first')
    report = {}
    try:
        run(args, report)
    except (ConnectionClosed, RuntimeError, OSError, subprocess.TimeoutExpired, ValueError, win32gui.error) as error:
        report['failure'] = str(error)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')
    print(report.get('failure') or {'renderer':report['settled']['renderer'], 'report':str(args.report)})
    return int('failure' in report)


if __name__ == '__main__':
    raise SystemExit(main())
