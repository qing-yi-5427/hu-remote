"""Compare synthetic 4K60 through the packaged shared and DirectComposition HEVC paths."""

import argparse
from base64 import b64encode
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
from time import perf_counter_ns

from app_executable import app_executable
from hevc_color_reference import compare_colors
from hp_hevc_replay import generate, measure_replay
from hp_replay import workbench
from legacy_session import wait_for
from studio_display import window_handle


def evaluate(dev, phase, expression, timeout=15):
    result = dev.call('Runtime.evaluate', timeout=timeout, expression=expression, awaitPromise=True, returnByValue=True)
    if failure := result.get('exceptionDetails'):
        message = failure.get('exception', {}).get('description') or failure.get('text') or 'no details'
        raise RuntimeError(f'{phase} failed in the viewer: {message.splitlines()[0][:180]}')
    return result['result'].get('value')


def window_summary(capture):
    frames = capture['visibleCaptures']
    ids = [row[2] for row in frames]
    intervals = [(after[1] - before[1]) / 10_000 for before, after in zip(frames, frames[1:])]
    seconds = sum(intervals) / 1000
    return {'sampledCompleteFrames': len(frames), 'updatesPerSecond': round(len(intervals) / seconds, 2) if seconds else 0,
            'largestGapMs': max(intervals, default=None), 'reversedIds': sum(a >= b for a, b in zip(ids, ids[1:])),
            'timestampErrors': sum(interval <= 0 for interval in intervals),
            'firstFrame': ids[0] if ids else None, 'lastFrame': ids[-1] if ids else None}


def heartbeat_summary(dense, capture, phase_ticks):
    phases = dense['heartbeatPhases']
    if not phases:
        return []
    # Windows.Graphics.Capture and Python's Windows perf counter use QPC.
    # Ignore a margin at the CDP-observed phase boundaries to avoid counting
    # process startup and queuing jitter against adjacent frequencies.
    events = (capture or {}).get('observedWindowEvents', [])
    authenticated = (capture or {}).get('visibleCaptures', [])
    summary = []
    for index, phase in enumerate(phases):
        if index not in phase_ticks or index + 1 not in phase_ticks:
            continue
        start = phase_ticks[index] + 5_000_000
        end = phase_ticks[index+1] - 1_500_000
        duration = (end-start) / 10_000_000
        if duration <= 0:
            continue
        callbacks = sum(start <= tick < end for tick in events)
        source_ids = [row[2] for row in authenticated if start <= row[1] < end]
        after = phase['startMs'] + 500
        before = phase['endMs'] - 150
        changes = sum(after <= tick < before for tick in phase['changesMs'])
        whole_commits = sum(after <= commit['timeMs'] < before and len(commit['stripes']) == 4
                            for commit in dense['commits'])
        summary.append({'requestedHeartbeatHz':phase['rateHz'], 'qualifiedSeconds':round(duration,3),
                        'cssChanges':changes, 'measuredCssHz':round(changes/duration,2),
                        'wgcCallbacks':callbacks, 'wgcCallbacksPerSecond':round(callbacks/duration,2),
                        'validatedWholeSourceIds':len(source_ids),
                        'validatedSourceIdsPerSecond':round(len(source_ids)/duration,2),
                        'firstSourceId':source_ids[0] if source_ids else None,
                        'lastSourceId':source_ids[-1] if source_ids else None,
                        'nativeCompleteCommitAcks':whole_commits,
                        'nativeCompleteCommitsPerSecond':round(whole_commits/duration,2)})
    return summary


def run_case(exe, probe, profile, clip, packets, seconds, native_gpu, prepare_native, capture_format, heartbeat_rates=()):
    with workbench(exe, profile, with_pid=True, native_gpu=native_gpu) as (dev, pid):
        dev.js("window.ipc.postMessage('fullscreen')")
        wait_for(lambda: dev.js('[innerWidth,innerHeight].map(v=>Math.round(v*devicePixelRatio)).join()===\'3840,2160\''),
                 8, 'The isolated viewer did not open at physical fullscreen 4K')
        dev.js('window.qaReplayBytes=[]; true')
        with clip.open('rb') as video:
            while part := video.read(512 * 1024):
                chunk = json.dumps(b64encode(part).decode('ascii'))
                dev.js(f'window.qaReplayBytes.push(Uint8Array.from(atob({chunk}),ch=>ch.charCodeAt(0))); true')
        program = Path(__file__).with_suffix('.js').read_text(encoding='utf-8')
        marker = 'return {viewport,dpr:devicePixelRatio,wide,prepareMs,'
        if program.count(marker) != 1:
            raise RuntimeError('Could not install the synthetic drawing-buffer diagnostic')
        program = program.replace(marker, """const gl=sink._planar?._gl;
            const webglTarget=gl?{colorSpace:gl.drawingBufferColorSpace,
                rgbBits:[gl.RED_BITS,gl.GREEN_BITS,gl.BLUE_BITS].map(kind=>gl.getParameter(kind))}:null;
            return {viewport,dpr:devicePixelRatio,wide,prepareMs,webglTarget,""")
        captures = seconds * 60
        options = {'packets': packets, 'captures': captures, 'nativeGpu': native_gpu, 'prepareNative': prepare_native,
                   'heartbeatRates': heartbeat_rates}
        layout = evaluate(dev, 'fixture setup', f'({program})({json.dumps(options)})', timeout=12)
        # The target handle must belong to this newly launched isolated process.
        # The helper can only capture its own WGC window and copies fixed synthetic ROIs.
        fp16 = capture_format == 'fp16' or capture_format == 'auto' and layout['wide']
        sampling = 'window-synthetic-fp16' if fp16 else 'window-synthetic'
        command = [str(probe), str(window_handle(pid).value), str(seconds), sampling, str(captures)]
        worker = None
        phase_ticks = {}

        def attach_after_first_picture(phase):
            nonlocal worker
            if phase.startswith('heartbeat:'):
                phase_ticks[int(phase.split(':')[1])] = perf_counter_ns() // 100
            if phase == 'first-picture' and worker is None:
                worker = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                          creationflags=subprocess.CREATE_NO_WINDOW)

        try:
            dense, resources = measure_replay(dev, pid, 'qaNativeReplay.dense()', timeout=seconds + 12,
                                             on_phase=attach_after_first_picture)
            if worker is None:
                out, err = '', 'No first visible picture to arm the named-window probe'
            else:
                out, err = worker.communicate(timeout=seconds + 12)
        finally:
            if worker is not None and worker.poll() is None:
                worker.terminate()
                worker.wait(timeout=5)
        capture_attempt = json.loads(out) if out.strip() else None
        capture = capture_attempt if worker is not None and worker.returncode == 0 else None
        sparse = evaluate(dev, 'sparse updates', 'qaNativeReplay.sparse()', timeout=12) if not dense['errors'] else None
        controls = evaluate(dev, 'toolbar exclusion', 'qaNativeReplay.placeControls()') if not dense['errors'] else None
        if controls and controls['confirmed']:
            x, y = controls['position']
            for kind, buttons in [('mousePressed', 1), ('mouseReleased', 0)]:
                dev.call('Input.dispatchMouseEvent', type=kind, x=x, y=y, button='left', buttons=buttons, clickCount=1)
            controls['clicks'] = dev.js('qaNativeReplay.controlClicks()')
            controls.update(evaluate(dev, 'modal masking', 'qaNativeReplay.maskTest()'))
        dev.js('qaNativeReplay.close()')
    summary = window_summary(capture) if capture else None
    window_valid = (summary is not None and summary['sampledCompleteFrames'] >= 2 and
                    not summary['reversedIds'] and not summary['timestampErrors'] and
                    not capture['mixedStripeSamples'] and not capture['outOfRangeSamples'])
    decoded = dense['stats']['decoded']
    renderer = 'D3D11 I444' if native_gpu else 'WebGL2 I444'
    correct_pipeline = bool(dense['renderer'] == renderer and not dense['errors'] and not dense['backlog'] and
                            dense['stats']['submitted'] == decoded == captures * 4 and not dense['stats']['dropped'] and
                            sparse and sparse['passed'] and controls and controls['confirmed'] and controls.get('clicks') == 1 and
                            controls.get('hidden') and controls.get('restored'))
    if native_gpu:
        transport = dense['transport'] or {}
        correct_pipeline = (correct_pipeline and transport.get('gpuStages', 0) + transport.get('referenceOnlyFrames', 0) == decoded
                            and transport.get('gpuPresented') == dense['stats']['commits'] and transport.get('gpuPlaced', 0) > 0
                            and controls['cssCursor'] and not controls['softwareCursorAttached']
                            and not transport.get('socketFrames') and not transport.get('sharedFrames'))
    full_cadence = bool(dense['exactCompleteSourceOrder'] and not dense['stats'].get('referenceOnly'))
    return {'rendererAndControlsPassed': correct_pipeline, 'verifiedWindowPixels': window_valid,
            'captureFormat': 'FP16 scRGB' if fp16 else 'BGRA8',
            'allSourceCapturesCommitted': full_cadence, 'dense': dense, 'sparse': sparse, 'controls': controls,
            'resources': resources, 'window': capture, 'windowSummary': summary,
            'heartbeatSummary': heartbeat_summary(dense, capture_attempt, phase_ticks),
            'windowEventTelemetryAvailable': 'observedWindowEvents' in (capture_attempt or {}),
            'windowCaptureAttempt': capture_attempt if heartbeat_rates and not capture else None,
            'windowProbeError': err.strip()[:180] if not capture else None}


def file_hash(path):
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').hexdigest()


def analyze_capture(path, output, native_source):
    captured = json.loads(path.read_text(encoding='utf-8'))
    with tempfile.TemporaryDirectory(prefix='hu-native-hevc-ref-') as folder:
        clip = Path(folder) / 'synthetic.hevc'
        _, stream = generate(clip, captured['seconds'], 60)
        digest = file_hash(clip)
        if digest != captured['syntheticHevcSha256'] or stream != captured['stream']:
            raise RuntimeError('The regenerated synthetic HEVC input did not match the measured stream')
        result = compare_colors(captured['shared'], captured['native'], clip, stream, native_source)
    output.parent.mkdir(parents=True, exist_ok=True)
    result.update(buildSha256=captured['buildSha256'], syntheticHevcSha256=digest)
    output.write_text(json.dumps(result, indent=2)+'\n', encoding='utf-8')
    print(json.dumps(result))
    return int(result['status'] != 'measured')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--exe', type=Path)
    mode.add_argument('--analyze-capture', type=Path, help='Analyze an existing synthetic replay offline')
    parser.add_argument('--probe', type=Path, default=Path('target/present-probe/release/hu-present-probe.exe'))
    parser.add_argument('--seconds', type=int, default=8, choices=range(3, 13), metavar='3–12')
    parser.add_argument('--prepare-native', action='store_true', help='Use the packaged GPU route warmup with exact synthetic geometry')
    parser.add_argument('--capture-format', choices=['auto', 'fp16', 'bgra8'], default='auto')
    parser.add_argument('--native-source', choices=['extended','bounded'], default='extended',
                        help='Expected source RGB behavior of the tested native renderer')
    parser.add_argument('--heartbeat', action='store_true',
                        help='Measure 0, 4, 10 and 60 Hz WebView paint in one native window, three seconds per phase')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    if args.analyze_capture:
        return analyze_capture(args.analyze_capture, args.report, args.native_source)
    exe = app_executable(args.exe)
    probe = args.probe.resolve(strict=True)
    heartbeat_rates = (0, 4, 10, 60) if args.heartbeat else ()
    seconds = 3 * len(heartbeat_rates) if heartbeat_rates else args.seconds
    prepare_native = args.prepare_native or args.heartbeat
    with exe.open('rb') as binary:
        report = {'buildSha256': hashlib.file_digest(binary, 'sha256').hexdigest(), 'seconds': seconds,
                  'prepareNative': prepare_native,
                  'scope': 'Local HEVC fixture; WGC of validated window marker rows, not physical display scanout.'}
    if args.heartbeat:
        report['intervention'] = 'One native session and a continuously paced stream. A 2x2 physical pixel WebView paint under the native visual at 0, 4, 10 and 60 Hz; WGC callbacks and verified fixture IDs measured separately.'
    with tempfile.TemporaryDirectory(prefix='hu-native-hevc-', ignore_cleanup_errors=True) as folder:
        home = Path(folder)
        clip = home / 'synthetic.hevc'
        packets, report['stream'] = generate(clip, seconds, 60)
        with clip.open('rb') as video:
            report['syntheticHevcSha256'] = hashlib.file_digest(video, 'sha256').hexdigest()
        modes = [('native', True)] if args.heartbeat else [('shared', False), ('native', True)]
        for name, gpu in modes:
            try:
                report[name] = run_case(exe, probe, home / name, clip, packets, seconds,
                                        gpu, prepare_native, args.capture_format, heartbeat_rates)
            except (OSError, RuntimeError) as error:
                report[name] = {'failure': str(error)}
        if not args.heartbeat:
            print('Windows capture finished. Comparing the verified sample IDs to software HEVC.', flush=True)
            report['colorComparison'] = compare_colors(report['shared'], report['native'], clip, report['stream'],
                                                       args.native_source)
    cases = [report[name] for name, _ in modes]
    if args.heartbeat:
        report['passed'] = bool(report['native'].get('rendererAndControlsPassed') and report['native'].get('windowEventTelemetryAvailable') and
                                len(report['native'].get('heartbeatSummary', [])) == len(heartbeat_rates))
    else:
        colors = report['colorComparison']
        report['rendererChecksPassed'] = all(case.get('rendererAndControlsPassed') and case.get('verifiedWindowPixels') and
                                             case.get('allSourceCapturesCommitted') for case in cases)
        report['colorComparisonAvailable'] = colors['status'] == 'measured'
        report['passed'] = report['rendererChecksPassed'] and colors.get('acceptancePass', False)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    for (name, _), case in zip(modes, cases):
        print(name, {key: case.get(key) for key in ('rendererAndControlsPassed', 'verifiedWindowPixels', 'allSourceCapturesCommitted',
                                                   'windowSummary', 'windowProbeError', 'heartbeatSummary', 'failure')})
    if not args.heartbeat:
        print('colorComparison', colors)
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
