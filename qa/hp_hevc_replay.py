"""Play synthetic 4K60 HEVC 4:4:4 stripes through the packaged NVDEC bridge."""

import argparse
from base64 import b64encode
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from app_executable import app_executable
from hp_replay import SPARSE_COUNT, workbench
from process_resources import difference, snapshot


SOCKET_ONLY = """(() => {
    const Original = WebSocket;
    window.WebSocket = new Proxy(Original, {construct(Target, args) {
        const endpoint = new URL(args[0], location.href);
        if (endpoint.pathname.endsWith('/hevc') && endpoint.searchParams.get('shared') === '1') {
            endpoint.searchParams.delete('shared');
            return Reflect.construct(Target, [endpoint, ...args.slice(1)]);
        }
        return Reflect.construct(Target, args);
    }});
    return true;
})()"""


def measure_replay(dev, pid, expression, timeout, on_phase=None):
    # Capture two CDP binding markers instead of polling the live renderer.
    # The reading covers the timed dense workload and its short drain only.
    dev.call('Runtime.enable')
    dev.call('Runtime.addBinding', name='qaHevcResourcePhase')
    dev.seq += 1
    request = {'id': dev.seq, 'method': 'Runtime.evaluate', 'params': {
        'expression': expression, 'awaitPromise': True, 'returnByValue': True,
    }}
    dev.ws.send(json.dumps(request))
    samples = {}
    while True:
        event = json.loads(dev.ws.recv(timeout=timeout))
        if event.get('id') == request['id']:
            break
        params = event.get('params', {})
        if event.get('method') == 'Runtime.bindingCalled' and params.get('name') == 'qaHevcResourcePhase':
            phase = params.get('payload')
            if phase in ('begin', 'end'):
                samples[phase] = snapshot(pid)
            elif on_phase:
                on_phase(phase)
    response = event.get('result', {})
    if 'error' in event or 'exceptionDetails' in response:
        failure = response.get('exceptionDetails', {})
        message = (failure.get('exception', {}).get('description') or failure.get('text') or
                   event.get('error', {}).get('message') or 'unknown error')
        raise RuntimeError('HEVC replay failed in the packaged viewer: ' + message.splitlines()[0][:180])
    report = None
    if samples.keys() >= {'begin', 'end'}:
        report = difference(samples['begin'], samples['end'])
        if logical := os.cpu_count():
            report['cpuPercentOfMachine'] = round(report['cpuPercentOfOneLogicalProcessor'] / logical, 2)
    return response['result']['value'], report


def generate(path, seconds, fps):
    rate = fps * 4
    count = seconds * rate + SPARSE_COUNT
    filters = ['scale=3840:544:flags=neighbor', 'format=yuv444p',
               'drawbox=x=0:y=20:w=432:h=42:color=black:t=fill']
    filters.extend(f"drawbox=x={12 + bit * 32}:y=30:w=24:h=24:color=white:t=fill:enable='bitand(n,{1 << bit})'"
                   for bit in range(13))
    comb = f"nullsrc=size=32x16:rate={rate},format=yuv444p,geq=lum=128:cb='64+128*mod(X,2)':cr='192-128*mod(X,2)'"
    graph = '[0:v]' + ','.join(filters) + '[base];[base][1:v]overlay=x=512:y=80:format=yuv444'
    args = ['ffmpeg', '-hide_banner', '-nostdin', '-loglevel', 'error', '-f', 'lavfi', '-i',
            f'testsrc2=size=960x136:rate={rate}', '-f', 'lavfi', '-i', comb, '-filter_complex_threads', '2',
            '-filter_complex', graph,
            '-frames:v', str(count), '-an', '-c:v', 'libx265', '-threads', '4', '-preset', 'ultrafast',
            '-tune', 'zerolatency', '-profile:v', 'main444-8', '-pix_fmt', 'yuv444p', '-crf', '22',
            '-color_range', 'pc', '-x265-params',
            f'pools=4:frame-threads=2:log-level=error:aud=1:repeat-headers=1:bframes=0:keyint={count + 1}:'
            'scenecut=0:level-idc=5.2:high-tier=1:colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709',
            '-f', 'hevc', str(path)]
    result = subprocess.run(args, capture_output=True, timeout=150)
    if result.returncode:
        raise RuntimeError(result.stderr.decode(errors='replace'))
    details = subprocess.check_output(['ffprobe', '-v', 'error', '-show_entries',
                                      'stream=profile,pix_fmt,color_space,color_transfer,color_primaries,color_range,level:'
                                      'packet=pos,size,flags', '-show_packets', '-of', 'json', str(path)], timeout=25)
    data = json.loads(details)
    packets = [[int(packet['pos']), int(packet['size']), 'K' in packet['flags']] for packet in data['packets']]
    assert len(packets) == count and packets[0][2]
    assert data['streams'][0]['pix_fmt'] == 'yuv444p' and data['streams'][0]['profile'] == 'Rext', data['streams']
    return packets, data['streams'][0]


def run(exe, seconds, fps, readback_ms, warmup, require_shared=False, socket_only=False, require_webgl=False,
        readback_start_ms=0, prepare_offer=False, burst_captures=0):
    with tempfile.TemporaryDirectory(prefix='hu-hevc-4k-replay-', ignore_cleanup_errors=True) as directory:
        scratch = Path(directory)
        clip = scratch / 'synthetic.hevc'
        packets, stream = generate(clip, seconds, fps)
        size = clip.stat().st_size
        with clip.open('rb') as file:
            fixture = hashlib.file_digest(file, 'sha256').hexdigest()
        program = Path(__file__).with_name('hp_replay.js').read_text(encoding='utf-8')
        with workbench(exe, scratch / 'profile', with_pid=True) as (dev, pid):
            if socket_only:
                dev.js(SOCKET_ONLY)
            dev.js('window.qaReplayBytes=[]; true')
            with clip.open('rb') as video:
                while part := video.read(512 * 1024):
                    encoded = json.dumps(b64encode(part).decode('ascii'))
                    dev.js(f'window.qaReplayBytes.push(Uint8Array.from(atob({encoded}),ch=>ch.charCodeAt(0))); true')
            inputs = {'codec': 'hevc', 'packets': packets, 'seconds': seconds, 'sparseCount': SPARSE_COUNT,
                      'denseReadbackPeriodMs': readback_ms, 'denseReadbackStartMs': readback_start_ms,
                      'warmFirstCapture': warmup, 'prepareOffer': prepare_offer,
                      'burstCaptures': burst_captures, 'fps': fps}
            outcome, resources = measure_replay(dev, pid, f'({program})({json.dumps(inputs)})', timeout=seconds + 18)
    with exe.open('rb') as file:
        release = hashlib.file_digest(file, 'sha256').hexdigest()
    dense = outcome['dense']
    stripes = seconds * fps * 4
    color = dense.get('firstColorSpace')
    chroma = dense.get('nativeChroma')
    rgb_comb = dense.get('canvasChromaComb')
    using_webgl = dense['renderer'] == 'WebGL2 I444'
    native_comb_preserved = chroma and all(
        min(abs(a - b) for a, b in zip(row, row[1:])) > 70 for row in (chroma['Cb'], chroma['Cr']))
    comb_preserved = (using_webgl or native_comb_preserved) and rgb_comb and all(
        min(max(abs(a - b) for a, b in zip(left, right)) for left, right in zip(row, row[1:])) > 100
        for row in rgb_comb)
    transport = dense.get('transport') or {}
    shared_frames = transport.get('sharedFrames', 0)
    socket_frames = transport.get('socketFrames', 0)
    reference_only = dense['referenceOnlyFrames']
    pixel_frames = dense['decodedPixelFrames']
    shared_fraction = shared_frames / pixel_frames if pixel_frames else 0
    verified_shared = bool(shared_frames and transport.get('sharedSlots') and
                           shared_frames + socket_frames == pixel_frames)
    expected_format = 'I444 GPU' if using_webgl else 'I444'
    accounted_for_all_inputs = bool(dense['submitted'] == dense['decoded'] == stripes and not dense['dropped'] and
                                    dense['backlogAfterDrain'] == 0 and
                                    reference_only == transport.get('referenceOnlyFrames', 0) and
                                    pixel_frames + reference_only == stripes)
    verified_output = bool(not outcome['errors'] and dense['decoder'] == 'NVDEC' and dense['decodedFormats'] == [expected_format] and
              color == {'primaries': 'smpte432', 'transfer': 'iec61966-2-1', 'matrix': 'bt709', 'fullRange': True} and
              comb_preserved and accounted_for_all_inputs and dense['totalCanvasCommits'] == dense['fullCanvasCommits'] and
              dense['rafReadbackMixedCaptureStates'] == 0 and dense['lastDenseSample'] == list(range(stripes - 4, stripes)) and
              dense['rafReadbackMatchedCompleteCaptures'] > 0 and outcome['sparseAllConfirmed'] and outcome['interleaved']['passed'])
    verified_paced_output = verified_output and not reference_only and dense['fullCanvasCommits'] == seconds * fps
    burst = dense.get('injectedBurst') or {}
    recovery_ms = burst.get('releaseToResumedSourceCommitMs')
    verified_burst_recovery = bool(
        burst_captures and verified_output and reference_only and dense['catchUps'] and
        burst.get('submitted') == burst_captures * 4 and recovery_ms is not None and 0 <= recovery_ms <= 420 and
        burst.get('laterCommits', 0) > 0 and burst['laterCommits'] == burst['laterExpectedCommits'])
    passed = ((verified_burst_recovery if burst_captures else verified_paced_output) and
              (not require_webgl or using_webgl) and
              (not require_shared or (verified_shared and shared_fraction >= .95)) and
              (not prepare_offer or dense.get('prepareOfferMs') is not None) and
              (not socket_only or not shared_frames))
    return {'buildSha256': release, 'syntheticHevcSha256': fixture, 'syntheticHevcBytes': size,
            'stream': stream, 'denseReadbackPeriodMs': readback_ms, 'denseReadbackStartMs': readback_start_ms,
            'passed': passed, 'result': outcome,
            'denseResources': resources, 'verifiedSharedBuffer': verified_shared,
            'allDecodeInputsAccountedFor': accounted_for_all_inputs, 'verifiedPacedOutput': verified_paced_output,
            'verifiedBurstRecovery': verified_burst_recovery, 'requestedSocketOnly': socket_only,
            'sharedFrameFraction': round(shared_fraction, 4),
            'scope': 'Windows loopback, packaged native NVDEC socket, I444 frames and synthetic overlay pixels. '
                     'The rAF samples are browser-window proxies and do not measure scanout.'}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, choices=range(3, 13), default=8, metavar='3–12')
    parser.add_argument('--fps', type=int, choices=(30, 60), default=60)
    parser.add_argument('--dense-read-ms', type=int, choices=range(0, 1001), default=250, metavar='0–1000')
    parser.add_argument('--dense-read-start-ms', type=int, choices=range(0, 2001), default=0, metavar='0–2000')
    parser.add_argument('--warmup', action='store_true', help='Decode the first full picture before starting the timed schedule')
    parser.add_argument('--prepare-offer', action='store_true',
                        help='Prepare the native HEVC connection without decoding pictures before the timed schedule')
    parser.add_argument('--burst-captures', type=int, choices=range(2, 21), default=0, metavar='2–20',
                        help='Hold this many captures from two seconds and release them together in source order')
    transport = parser.add_mutually_exclusive_group()
    transport.add_argument('--require-shared', action='store_true', help='Require at least 95%% of the dense frames in the shared ring')
    transport.add_argument('--socket-only', action='store_true', help='Use the existing socket fallback for a same-build control')
    parser.add_argument('--require-webgl', action='store_true', help='Require staged I444 and WebGL2 canvas readback')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    evidence = run(app_executable(args.exe), args.seconds, args.fps, args.dense_read_ms, args.warmup,
                   args.require_shared, args.socket_only, args.require_webgl, args.dense_read_start_ms,
                   args.prepare_offer, args.burst_captures)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(evidence, indent=2) + '\n', encoding='utf-8')
    dense = evidence['result']['dense']
    print(json.dumps({key: dense[key] for key in (
        'renderer', 'submitted', 'decoded', 'decodedPixelFrames', 'referenceOnlyFrames',
        'fullCanvasCommits', 'unpresentedSourceCaptures', 'measuredFullCommitFps', 'maxBrowserDecodeQueue',
        'decodeLatencyP95Ms', 'transport', 'injectedBurst',
    )}, indent=2))
    for error in evidence['result']['errors']:
        print(error)
    return 0 if evidence['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
