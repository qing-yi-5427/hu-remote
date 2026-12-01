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
    const r=ui.rfb,h=r?._ardHp,s=h?._sink;
    const output=s?.stats?.renderer==='Video compositor' ? s._videoPresenter?.video : s?._canvas;
    const box=output?.getBoundingClientRect();
    if (!r?.viewOnly || !ui.connected || !r._ardEncryptionEnabled || !r.ardOnVirtualDisplay?.() ||
        document.visibilityState!=='visible' || h?.state!=='streaming' || !box) return null;
    return {codec:h.video.codec, stripes:h.video.stripes, media:[h.video.width,h.video.height],
        wideGamut:window.matchMedia('(color-gamut: p3)').matches,
        nativeSelection:{requested:window.perchDeskNativePresentation===true, allowed:s._allowGpu,
            windowsViewer:!!r._mirraWindowsViewer, cursorUris:browser.supportsCursorURIs,
            touch:browser.isTouchDevice, maxTouchPoints:navigator.maxTouchPoints},
        physicalViewport:[box.left,box.top,box.width,box.height].map(v=>Math.round(v*devicePixelRatio)),
        renderer:s.stats.renderer ?? (h.video.codec === 'h264' && s._ctx ? 'Canvas 2D' : undefined),
        decoder:s.stats.decoder, commits:s.stats.commits,
        placement:s._gpuPlacementKey, nativePictureConfirmed:s._fullShown, nativeLayout:s.stats.nativeLayout,
        decoded:s.stats.decoded, dropped:s.stats.dropped, pictures:h.stats.pictures,
        autoCodecOffer:r._ardVideoCodecs, codecFallback:h.stats.codecFallback ?? null,
        mediaGeneration:h._reofferGen, recovering:h._recovering, pendingReoffer:h.reoffering(),
        sameAutomaticSession:window.qaAutomaticH264Session?.(r,h), sinkIdentity:window.qaOfficeSinkIdentity?.(s),
        authFailures:h.stats.authFailures, transport:s._decoder?.transportStats};
})"""


INSTALL_VIDEO_COUNTER = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const interval=window.qaReadbackInterval;
    const originalStart=interval.start, originalFinish=interval.finish;
    let observation;

    function startObservation(startMs) {
        const rfb=ui.rfb, session=rfb?._ardHp, sink=session?._sink;
        const generation=session?._reofferGen, video=sink?._videoPresenter?.video;
        if (sink?.stats?.renderer !== 'Video compositor') return {reason:'canvas-renderer'};
        if (!video?.isConnected || !video.srcObject || video.paused) return {reason:'active-video-unavailable'};
        if (typeof video.requestVideoFrameCallback !== 'function' || typeof video.cancelVideoFrameCallback !== 'function') {
            return {reason:'video-frame-callback-unavailable'};
        }
        const media = video.srcObject, width=session.video.width, height=session.video.height;
        const same = () => ui.connected && ui.rfb===rfb && rfb._ardHp===session && session._sink===sink &&
            session._reofferGen===generation && session.state==='streaming' && session.video.codec==='h264' &&
            session.video.width===width && session.video.height===height && sink.stats.renderer==='Video compositor' &&
            sink._videoPresenter?.video===video && video.isConnected && video.srcObject===media &&
            document.visibilityState==='visible';
        let first, last, observedMedia, callbacks=0, handle=null, reason;
        const cancel = () => {
            if (handle !== null) video.cancelVideoFrameCallback(handle);
            handle=null;
        };
        function frame(_now, metadata) {
            handle=null;
            if (!same()) { reason='media-generation-or-video-changed'; return; }
            const {presentedFrames, presentationTime}=metadata;
            if (!Number.isSafeInteger(presentedFrames) || presentedFrames < 1 || !Number.isFinite(presentationTime)) {
                reason='invalid-video-frame-metadata';
                return;
            }
            if (presentationTime >= startMs) {
                observedMedia=[metadata.width, metadata.height];
                if (metadata.width !== width || metadata.height !== height) { reason='video-media-size-mismatch'; return; }
                if (last && (presentedFrames <= last.frames || presentationTime < last.atMs)) {
                    reason='video-compositor-counter-reversed';
                    return;
                }
                ++callbacks;
                last={frames:presentedFrames,atMs:presentationTime};
                first ??= last;
            }
            handle=video.requestVideoFrameCallback(frame);
        }
        handle=video.requestVideoFrameCallback(frame);
        return {cancel, finish(endMs) {
            const failed=!same() ? 'media-generation-or-video-changed' : reason;
            const details={callbackCount:callbacks, first, last, media:observedMedia, mediaGeneration:generation};
            if (failed || callbacks < 2 || endMs <= startMs || last.atMs > endMs) {
                return {...details,status:'unavailable',reason:failed ?? 'insufficient-video-frame-callbacks'};
            }
            const delta=last.frames-first.frames;
            return {...details,status:'measured',presentedFramesDelta:delta,
                callbacksSkipped:delta-(callbacks-1), compositorSubmissionsPerSecond:delta*1000/(endMs-startMs)};
        }};
    }

    interval.start=function (...args) {
        const counters=originalStart.apply(this,args);
        observation=startObservation(counters.timeMs);
        return counters;
    };
    interval.finish=function (...args) {
        try {
            const counters=originalFinish.apply(this,args);
            counters.videoCompositor=observation.finish ? observation.finish(counters.timeMs) :
                {status:'unavailable',reason:observation.reason};
            return counters;
        } finally {
            observation?.cancel?.();
            observation=null;
        }
    };
})()"""


def validate(state, native_requested):
    if (not state or state['media'] != [3840, 2160] or state['physicalViewport'] != [0, 0, 3840, 2160]
            or state['codec'] != 'hevc' or state['stripes'] != 4):
        raise RuntimeError('Expected visible fullscreen 4K HEVC/4 on the encrypted virtual display')
    if native_requested and not str(state['renderer']).startswith('D3D11 I444'):
        raise RuntimeError(f"The native GPU presenter is inactive ({state['renderer']}, P3={state['wideGamut']})")
    return state


def validate_automatic_h264(state):
    if not state or state['codec'] != 'h264':
        codec = state['codec'] if state else 'unavailable'
        raise RuntimeError(f'Automatic video selected {codec}; natural H.264 selection was not observed')
    if state['media'] != [3840, 2160] or state['physicalViewport'] != [0, 0, 3840, 2160]:
        raise RuntimeError('Automatic H.264 did not retain visible fullscreen 3840×2160')
    if state.get('autoCodecOffer', [])[:1] != ['h264'] or state.get('codecFallback'):
        raise RuntimeError('The automatic capability policy did not initially offer H.264')
    if (state['stripes'] not in (1, 4) or not state['nativePictureConfirmed'] or
            not state.get('renderer') or not state.get('decoder') or state['authFailures'] != 0):
        raise RuntimeError('Automatic H.264 had no complete picture or had a media authentication failure')
    if state.get('sameAutomaticSession') is False:
        raise RuntimeError('The automatic H.264 session changed during capture')
    return state


def automatic_h264_summary(result):
    end = result['end']
    summary = {'renderer':end['renderer'], 'decoder':end['decoder'], 'stripes':end['stripes'],
               'media':end['media'], 'authenticationFailures':end['authFailures']}

    def describe_window(sample):
        return {'visibleFps':sample['summary']['updatesPerSecond'],
                'captureDevice':sample['physical'].get('captureDevice'),
                'mixedSamples':sample['physical']['mixedStripeSamples'],
                'reversedSourceIds':sample['summary']['reversedSourceIds']}

    if 'beforeCapture' in result:
        summary['windowEndpoints'] = {name:describe_window(result[key]) for name,key in
                                      (('before','beforeCapture'),('after','afterCapture'))}
        without_capture = summary['withoutCapture'] = []
        for span in result['withoutCapture']:
            start, end = span['startState'], span['endState']
            renderer = start['renderer'] if start['renderer'] == end['renderer'] else 'changed'
            counter = span['viewerEnd'].get('videoCompositor', {'status':'unavailable','reason':'not-installed'})
            if renderer == 'changed':
                counter = {'status':'unavailable','reason':'renderer-changed-within-interval'}
            without_capture.append({
                'seconds':span['viewerIntervalSeconds'], 'sourceDrawsPerSecond':span['sourceDrawsPerSecond'],
                'commitsPerSecond':span['counterRates']['commits'], 'rafRefreshesPerSecond':span['counterRates']['paintedRefreshes'],
                'canvasCommitsPerSecond':span['counterRates']['commits'] if renderer == 'Canvas 2D' else None,
                'commits':span['counterDeltas']['commits'], 'rafRefreshes':span['counterDeltas']['paintedRefreshes'],
                'renderer':renderer, 'videoCompositor':counter,
                'sinkIdentity':start['sinkIdentity'], 'mediaGeneration':start['mediaGeneration'],
            })
        summary['allVideoCompositorIntervalsMeasured'] = all(
            span['videoCompositor']['status'] == 'measured' for span in without_capture)
    else:
        summary.update(describe_window(result))
    return summary


def summarize(capture, frequency):
    events = capture['visibleCaptures']
    if len(events) < 2:
        raise RuntimeError('Fewer than two distinct frame IDs reached the Windows display')
    gaps = [(end[1] - start[1]) * 1000 / frequency for start, end in zip(events, events[1:])]
    if min(gaps) < 0 or max(gaps) <= 0:
        raise RuntimeError('Presentation timestamps reversed or did not advance throughout capture')
    # WGC may deliver two different authenticated startup surfaces stamped at
    # one compositor tick. Count both IDs, but just one timed update there.
    ordered = sorted(gap for gap in gaps if gap > 0)
    ids = [event[3] for event in events]
    deltas = [(end - start) % 65536 for start, end in zip(ids, ids[1:])]
    segments = [0] * math.floor(capture['seconds'] / 5)
    prior_stamp = None
    for elapsed_us, stamp, _, _ in events:
        if stamp == prior_stamp:
            continue
        prior_stamp = stamp
        segment = elapsed_us // 5_000_000
        if segment < len(segments):
            segments[segment] += 1
    return {
        'observedPictures': len(events),
        'picturesSharingCompositorTimestamp': len(gaps) - len(ordered),
        'fiveSecondRates': [count / 5 for count in segments],
        'updatesPerSecond': round(len(ordered) * frequency / (events[-1][1] - events[0][1]), 3),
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


def clock_bracket(read_ms, samples):
    # On Windows Python's perf counter is QPC, the same clock used by WGC.
    # The remote sample must lie between our send and receive times. Keep the
    # tightest bound, including link latency for the separate Mac clock.
    bounds = []
    for _ in range(samples):
        begin = time.perf_counter_ns() / 1e6
        stamp = read_ms()
        end = time.perf_counter_ns() / 1e6
        bounds.append((end - begin, begin - stamp, end - stamp))
    width, low, high = min(bounds)
    return {'offsetLowMs': low, 'offsetHighMs': high, 'roundTripMs': width}


def capture_stages(dev, options, hwnd, fixture, result, pid):
    from contextlib import nullcontext
    from hp_office_gaps import analyze_stages

    source = Path(__file__).with_name('hp_office_stage_trace.js').read_text(encoding='utf-8')
    source = source.replace('export ', '')

    def clocks():
        return {'pageTimeOrigin': dev.js('performance.timeOrigin'),
                'browser': clock_bracket(lambda: dev.js('performance.now()'), 10),
                'mac': clock_bracket(lambda: fixture.sample_timing()['elapsedMs'], 4)}

    result['clockBefore'] = clocks()
    if options.software_markers:
        from hp_office_au_probe import prepare, collect

        result['beforeSoftwareCapture'] = {}
        capture_markers(options, hwnd, fixture, result['beforeSoftwareCapture'], 2, result['timestampFrequency'])
        if 'captureFailure' in result['beforeSoftwareCapture']:
            raise RuntimeError('The office window did not pass pre-capture authentication')
        prepare(dev, fixture.presentation_nonce, fixture.audit['targetDisplay'], seconds=options.seconds + 4)
        validate(dev.js(STATE), options.native_gpu)
    duration_ms = (options.seconds + 15) * 1000
    trace_options = json.dumps(dict(durationMs=duration_ms, wireTiming=options.software_markers))
    dev.js(f'(async()=>{{{source}\nwindow.qaOfficeStageTrace=await installOfficeStageTrace({trace_options}); return true;}})()')
    capture_etw = nullcontext()
    if options.present_etw:
        if options.present_etw == 'dxgi':
            from hp_dxgi_etw import capture_dxgi_etw
            capture_etw = capture_dxgi_etw(pid)
        else:
            from hp_present_etw import capture_present_etw
            capture_etw = capture_present_etw(pid)
    try:
        with capture_etw as etw:
            capture_markers(options, hwnd, fixture, result, options.seconds, result['timestampFrequency'])
        if etw is not None:
            result['presentEtw'] = etw.result
    finally:
        # Transfer large traces in pages after observing the window. A 60 s
        # trace may exceed the DevTools client's per-message size limit.
        trace = dev.js("""(() => {
            const {input, decoded, presented, ...meta} = window.qaOfficeStageTrace.finish();
            window.qaOfficeRows = {input, decoded, presented};
            return meta;
        })()""")
        try:
            for stage in ('input', 'decoded', 'presented'):
                length = dev.js(f'qaOfficeRows.{stage}.length')
                trace[stage] = []
                for start in range(0, length, 2000):
                    trace[stage].extend(dev.js(f'qaOfficeRows.{stage}.slice({start},{start + 2000})'))
            wire = trace.get('wireTiming')
            if wire:
                for kind in ('rtp', 'rtcp'):
                    total = wire[kind + 'Rows']
                    page = wire['maxPageRows']
                    wire[kind] = []
                    for start in range(0, total, page):
                        count = min(total - start, page)
                        records = dev.js(f'qaOfficeStageTrace.wirePage("{kind}",{start},{count})')
                        if len(records) != count:
                            raise RuntimeError('The video timing trace was truncated during readback')
                        wire[kind].extend(records)
        finally:
            dev.js('delete window.qaOfficeRows; delete window.qaOfficeStageTrace')
        result['stageTrace'] = trace
    result['drawTiming'] = fixture.sample_timing(include_frames=True)
    result['clockAfter'] = clocks()
    if result['clockBefore']['pageTimeOrigin'] != result['clockAfter']['pageTimeOrigin']:
        raise RuntimeError('The viewer navigated during the timing measurement')
    result['stageAnalysis'] = analyze_stages(result)
    if options.software_markers:
        return collect(dev, fixture.presentation_nonce)


def run(options, result):
    frequency = ctypes.c_longlong()
    if not ctypes.windll.kernel32.QueryPerformanceFrequency(ctypes.byref(frequency)):
        raise RuntimeError('Windows performance counter unavailable')
    window_capture = options.backend.startswith('window')
    validate_state = validate_automatic_h264 if options.expect_h264_fallback else lambda state: validate(state, options.native_gpu)
    result.update(executableSha256=studio_release_hash(options.exe), requestedNativeGpu=options.native_gpu,
                  windowsSessionState=session_state(),
                  method=(f'Windows composite window ({options.backend}), fine rail and tall same-frame nonce guards'
                          if window_capture else 'DXGI desktop output, fine row and frame markers') + ', no stored pixels',
                  fixtureAnimation='disabled' if options.no_fixture_animation else 'system default',
                  timestampFrequency=10_000_000 if window_capture else frequency.value)
    with (viewer('highperf', '4k', executable=options.exe, native_gpu=options.native_gpu, mute_audio=True) as (dev, pid),
          observe_session(dev, result)):
        dev.js("window.ipc.postMessage('fullscreen')")
        initial = wait_for(lambda: (state := dev.js(STATE)) and state['physicalViewport'] == [0, 0, 3840, 2160]
                           and state['commits'] > 0 and state,
                           30, 'The default session did not present fullscreen 4K')
        if options.expect_h264_fallback:
            result['automaticSelection'] = initial
            result['expectedCodec'] = 'h264'
            validate_state(initial)
            dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
                const r=ui.rfb, session=r._ardHp;
                const sinks=new WeakMap();
                let nextIdentity=1;
                window.qaAutomaticH264Session=(currentRfb,currentSession)=>currentRfb===r && currentSession===session;
                window.qaOfficeSinkIdentity=sink=>{
                    if (!sinks.has(sink)) sinks.set(sink,nextIdentity++);
                    return sinks.get(sink);
                };
            })""")
        display = fixture_display_id(dev)
        duration = options.seconds * 3 + 50 if options.endpoints else options.seconds + 38
        if options.software_markers:
            duration += 80  # Allow for stream negotiation and loopback readback.
        if options.recover_native:
            duration += 25
        with mac_native_fixture(lifetime=duration, workload='office', dev=dev, passive_front=True,
                                office_guard=window_capture, no_office_animation=options.no_fixture_animation,
                                frame_timing=options.stage_trace, display_link=options.display_link) as fixture:
            result['isolationAudit'] = fixture.audit
            if fixture.audit['targetDisplay'] != display:
                raise RuntimeError('Test window placement changed')
            result['start'] = dev.js(STATE)
            validate_state(result['start'])
            dev.js(INSTALL)
            hwnd = window_handle(pid).value
            if options.endpoints:
                def capture_endpoint(key):
                    endpoint = result[key] = {}
                    if options.expect_h264_fallback:
                        endpoint['viewerBeforeWgc'] = validate_state(dev.js(STATE))
                    capture_markers(options, hwnd, fixture, endpoint, 2, result['timestampFrequency'])
                    if options.expect_h264_fallback:
                        endpoint['viewerAfterWgc'] = validate_state(dev.js(STATE))

                capture_endpoint('beforeCapture')
                time.sleep(1)
                result['withoutCapture'] = []
                scheduler = 'display-link' if options.display_link else 'timer'
                for _ in range(3):
                    interval = {}
                    result['withoutCapture'].append(interval)
                    if options.expect_h264_fallback:
                        interval['startState'] = validate_state(dev.js(STATE))
                        # Rebind at the phase boundary if WGC was followed by
                        # a media replacement. Never subtract across sinks.
                        dev.js(INSTALL)
                        dev.js(INSTALL_VIDEO_COUNTER)
                    try:
                        interval.update(measure(dev, fixture, pid, options.seconds, False, False, scheduler))
                    finally:
                        if options.expect_h264_fallback:
                            interval['endState'] = dev.js(STATE)
                    if options.expect_h264_fallback:
                        validate_state(interval['endState'])
                        if (interval['startState']['sinkIdentity'] != interval['endState']['sinkIdentity'] or
                                interval['startState']['mediaGeneration'] != interval['endState']['mediaGeneration'] or
                                interval['viewerStart']['authFailures'] or interval['viewerEnd']['authFailures']):
                            raise RuntimeError('H.264 media generation changed or authentication failed within a quiet interval')
                capture_endpoint('afterCapture')
            elif options.stage_trace:
                sample = capture_stages(dev, options, hwnd, fixture, result, pid)
            else:
                capture_markers(options, hwnd, fixture, result, options.seconds, result['timestampFrequency'])
            result['end'] = dev.js(STATE)
            validate_state(result['end'])
            if options.expect_h264_fallback:
                if (not result['end']['sameAutomaticSession'] or fixture_display_id(dev) != display or
                        window_handle(pid).value != hwnd):
                    raise RuntimeError('The automatic H.264 session, virtual display, or window changed during capture')
                result['automaticH264'] = automatic_h264_summary(result)
            if options.recover_native:
                recover_shared(dev, options, hwnd, fixture, result)
            for section in (result, *(result.get(k, {}) for k in ('beforeCapture', 'afterCapture', 'recoveredWindow'))):
                if 'captureFailure' in section:
                    raise RuntimeError(section['captureFailure'])
    if options.software_markers:
        from hp_office_au_probe import decode_collected
        from hp_office_gaps import compare_bitstream_draws
        result['softwareMarkers'] = decode_collected(sample, fixture.presentation_nonce)
        result['streamWindowComparison'] = compare_bitstream_draws(result)
    if options.present_etw:
        from hp_present_etw_join import analyze_present_etw
        result['presentComparison'] = analyze_present_etw(result)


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
    parser.add_argument('--expect-h264-fallback', action='store_true',
                        help='Require automatic capability selection of H.264, without forcing a codec or triggering failure')
    parser.add_argument('--recover-native', action='store_true',
                        help='Close the native presenter and verify same-session HEVC recovery in the composed window')
    parser.add_argument('--endpoints', action='store_true',
                        help='Check window pixels before and after three uninterrupted timed intervals')
    parser.add_argument('--backend', choices=['desktop', 'window', 'window-fp16'], default='window')
    parser.add_argument('--no-fixture-animation', action='store_true',
                        help='Disable only the disposable AppKit window show/hide animation for a paired test')
    parser.add_argument('--stage-trace', action='store_true',
                        help='Compare Mac draw IDs, media input, decode output, native ACK and authenticated WGC times')
    parser.add_argument('--present-etw', nargs='?', const='dxgi', choices=('dxgi', 'presentmon'),
                        help='Observe DXGI Present calls or PresentMon display events for the viewer process')
    parser.add_argument('--display-link', action='store_true',
                        help='Drive the office motion with the virtual screen display link on the Mac')
    parser.add_argument('--software-markers', action='store_true',
                        help='Independently decode the HEVC office markers for the timed window trace')
    args = parser.parse_args()
    if args.expect_h264_fallback:
        if args.native_gpu is True or args.recover_native or args.stage_trace or args.backend == 'desktop':
            parser.error('--expect-h264-fallback requires WGC window capture and the automatic GPU policy')
        args.native_gpu = 'auto'
    if args.recover_native and not args.native_gpu:
        parser.error('--recover-native requires --native-gpu')
    if args.stage_trace and (args.endpoints or not args.native_gpu or not args.backend.startswith('window')):
        parser.error('--stage-trace requires native GPU window capture in continuous mode')
    if args.software_markers and not args.stage_trace:
        parser.error('--software-markers requires --stage-trace')
    if args.present_etw and not args.stage_trace:
        parser.error('--present-etw requires --stage-trace')
    if not args.probe.is_file():
        parser.error('Build qa/present-probe with --release --target-dir target/present-probe first')
    report = {}
    try:
        run(args, report)
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as error:
        report['failure'] = str(error)
    args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
    print(report.get('failure') or report.get('automaticH264') or report.get('summary')
          or [s['counterRates']['paintedRefreshes'] for s in report.get('withoutCapture', [])])
    raise SystemExit(int('failure' in report))
