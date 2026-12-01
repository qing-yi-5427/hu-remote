"""Compare native YUV seam samples after decoding the same H.264 capture chain twice."""

import argparse
from base64 import b64decode, b64encode
import json
from pathlib import Path
import re
import subprocess
import time

import win32gui

from hp_reference_loss import readback
from hp_seams import INSTALL, NATIVE_YUV
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from studio_display import snapshot, studio_release_hash, viewer, window_handle


COMPARE = Path(__file__).with_suffix('.js').read_text(encoding='utf-8').replace('__NATIVE_YUV__', NATIVE_YUV)

TAP = """(async (expected, expectedPhase) => {
    const compare = __COMPARE__;
    const {default:ui} = await import('./noVNC/app/ui.js');
    const rfb = ui.rfb, session = rfb._ardHp, initial = session._sink;
    const configure = VideoDecoder.prototype.configure, decode = VideoDecoder.prototype.decode;
    const {width, height, stripes} = session.video;
    const stride = initial._stripeHeight;
    const configs = new WeakMap(), chunks = [];
    let chosen, config, bytes = 0, invalidScope = false;
    const captured = new Map();

    function scope() {
        if (ui.rfb !== rfb || rfb._ardHp !== session || !ui.connected || !rfb._ardEncryptionEnabled ||
            !rfb.viewOnly || !rfb.ardOnVirtualDisplay?.() ||
            new URLSearchParams(location.search).get('deskClipboard') !== '0') return false;
        const displays = rfb._ardDisplays?.map(display => display.id) ?? [];
        const selected = rfb._ardSelectedDisplay ?? (displays.length === 1 ? displays[0] : null);
        return selected === expected && displays.filter(id => id === selected).length === 1 &&
            session.video?.width === width && session.video.height === height && session.video.stripes === stripes;
    }
    const restore = () => {
        if (VideoDecoder.prototype.configure === spyConfigure) VideoDecoder.prototype.configure = configure;
        if (VideoDecoder.prototype.decode === spyDecode) VideoDecoder.prototype.decode = decode;
    };
    const clear = () => { restore(); chunks.length = 0; captured.clear(); };
    const failScope = () => { invalidScope = true; clear(); };
    const status = () => ({ capturedChunks: chunks.length, invalidScope, decoder: session._sink?.stats.decoder ?? null,
        completeGroups: [...captured.values()].filter(group => group.size === stripes).length });
    function spyConfigure(value) {
        if (scope() && session._sink !== initial) configs.set(this, { ...value });
        return configure.call(this, value);
    }
    function spyDecode(chunk) {
        const sink = session._sink;
        if (sink?._decoder === this && sink !== initial && configs.has(this)) {
            if (!scope()) failScope();
            else if (!invalidScope) {
                const stripe = sink._stripeOf.get(chunk.timestamp);
                const captureId = sink._sourceOf.get(chunk.timestamp);
                if (!chosen && chunk.type === 'key' && /^avc1\\./i.test(configs.get(this).codec)) {
                    chosen = this;
                    config = configs.get(this);
                }
                if (chosen === this && Number.isSafeInteger(captureId) && Number.isInteger(stripe) &&
                    stripe >= 0 && stripe < stripes) {
                    if (chunks.length >= 32 || bytes + chunk.byteLength > 16 * 1024 * 1024) restore();
                    else {
                        const data = new Uint8Array(chunk.byteLength);
                        chunk.copyTo(data);
                        chunks.push({ data, type: chunk.type, timestamp: chunk.timestamp,
                            duration: chunk.duration ?? undefined, stripe, captureId });
                        bytes += chunk.byteLength;
                        if (!captured.has(captureId)) captured.set(captureId, new Set());
                        captured.get(captureId).add(stripe);
                    }
                }
            }
        }
        return decode.call(this, chunk);
    }

    if (!scope() || qaSeams.phase() !== expectedPhase || !(initial._decoder instanceof VideoDecoder) ||
        !Number.isInteger(stride) || stripes !== 4 || width < 1240 ||
        height - stride * (stripes - 1) < 80) throw Error('The audited four-stripe WebCodecs fixture was not active');
    const marker = Object.assign(document.createElement('canvas'), { width: 1, height: 33 });
    const markerCtx = marker.getContext('2d', { willReadFrequently: true, colorSpace: 'srgb' });
    function matchesPhase(image) {
        if (!qaSeams.fixtureMarker(image)) return false;
        markerCtx.drawImage(image, 452, 124, 1, 33, 0, 0, 1, 33);
        const pixels = markerCtx.getImageData(0, 0, 1, 33).data;
        const gray = i => (pixels[i] + pixels[i + 1] + pixels[i + 2]) / 3;
        const top = gray(0), bottom = gray(32 * 4);
        return expectedPhase === 'moving' ? top > 200 && bottom < 55 : top < 55 && bottom > 200;
    }
    const visible = () => {
        const canvas = session._sink?._canvas;
        return scope() && session.state === 'streaming' && canvas?.isConnected &&
            getComputedStyle(canvas).visibility === 'visible' && matchesPhase(canvas);
    };
    window.qaDecoderMatch = { status, clear, finish: async () => {
        restore();
        try {
            if (invalidScope || !visible()) return { state: 'fixture-scope-lost', ...status() };
            if (!config) return { state: 'no-independent-avc-key-chain', ...status() };
            const report = await compare({ config, chunks, media: { width, height, stride, stripes },
                verifyMarker: matchesPhase, sourceIsVisible: visible });
            return visible() ? report : { state: 'fixture-scope-lost' };
        } finally { clear(); }
    }};
    VideoDecoder.prototype.configure = spyConfigure;
    VideoDecoder.prototype.decode = spyDecode;
})(__DISPLAY__, __PHASE__)""".replace('__COMPARE__', COMPARE)


def wait_capture(dev, seconds=4):
    end = time.monotonic() + seconds
    first_complete = None
    while time.monotonic() < end:
        state = dev.js('qaDecoderMatch.status()', timeout=2)
        if state['invalidScope'] or state['completeGroups'] >= 5:
            return
        if state['completeGroups'] and first_complete is None:
            first_complete = time.monotonic()
        if first_complete is not None and time.monotonic() - first_complete >= .65:
            return
        time.sleep(.125)


def passive_geometry_matches(geometry, display):
    return (geometry['screenNumber'] == display and geometry['onScreen'] == 1 and
            geometry['sessionLocked'] in (-1, 0))


def ffmpeg_reference(comparison):
    # Raw payload and decoded desktop pixels never go into the JSON report.
    encoded = b''.join(b64decode(block, validate=True) for block in comparison.pop('encoded'))
    media = comparison['media']
    width, stride, height = (media[k] for k in ('width', 'stride', 'height'))
    frames = comparison['pictures']
    expected = width * stride * 3 // 2 * len(frames)
    if not (0 < expected <= 192 * 1024 * 1024 and width % 2 == stride % 2 == 0):
        raise RuntimeError('Unsupported reference raster')
    command = ['ffmpeg', '-hide_banner', '-nostdin', '-xerror', '-v', 'info', '-hwaccel', 'none',
               '-threads', '1', '-f', 'h264', '-i', 'pipe:0', '-vf', 'showinfo', '-fps_mode', 'passthrough',
               '-threads', '1', '-c:v', 'rawvideo', '-f', 'rawvideo', 'pipe:1']
    decoded = subprocess.run(command, input=encoded, capture_output=True, timeout=30)
    formats = re.findall(rb'fmt:(\w+)\s+.*?\bs:(\d+)x(\d+)', decoded.stderr)
    if (decoded.returncode or len(decoded.stdout) != expected or len(formats) != len(frames) or
            any(fmt not in (b'yuv420p', b'yuvj420p') or int(w) != width or int(h) != stride for fmt,w,h in formats)):
        raise RuntimeError('FFmpeg reference did not produce the expected 8-bit 4:2:0 pictures')
    raster = memoryview(decoded.stdout)
    plane = width * stride
    differences = []
    for index, frame in enumerate(frames):
        browser = frame.pop('samples')
        if browser is None:
            continue
        start = index * plane * 3 // 2
        rows = min(stride, height - frame['stripe'] * stride)
        reference = []
        for y in (0, rows - 1):
            for i in range(4):
                x = width - 609 + i * 62
                uv = start + plane + (y // 2) * (width // 2) + x // 2
                reference.append([raster[start + y * width + x], raster[uv], raster[uv + plane // 4]])
        differences.extend(abs(a-b) for sample, other in zip(browser, reference, strict=True)
                           for a,b in zip(sample, other, strict=True))
        frame.update(browserSwatches=browser, ffmpegSwatches=reference)
    comparison['reference'] = {'decoder': 'FFmpeg software H.264', 'comparedComponentCodes': len(differences),
                               'equalCodes': differences.count(0), 'maxDifference': max(differences)}


def live(exe, density, idle, motion, passive_front, headers_only=False, software_reference=False):
    phase = 'moving' if motion else 'static'
    with viewer('highperf', density, mute_audio=True, executable=exe, codec='h264') as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The isolated viewer did not stream')
        win32gui.ShowWindow(window_handle(pid).value, 3)
        time.sleep(2)
        display = fixture_display_id(dev)
        # This regression compares three physical stripe boundaries. The
        # production single-picture default has no such boundaries.
        changed = dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
            const r=ui.rfb, s=r?._ardHp;
            if (!s || !r.viewOnly || !r.ardOnVirtualDisplay() || !r._ardEncryptionEnabled)
                throw Error('Isolated H.264 session required');
            if(s.video?.stripes===4) return false;
            if(s.video?.codec!=='h264'||s.video?.stripes!==1||!('_requestedStripes' in s))
                throw Error('Four-stripe comparison unavailable');
            s._requestedStripes=4;
            s.reoffer();
            return true;
        })""")
        if changed:
            wait_for(lambda: dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
                const s=ui.rfb?._ardHp;
                return s?.state==='streaming' && s.video?.stripes===4 && s._sink?.stats?.decoded>0;
            })"""), 12, 'The four-stripe baseline did not stream')
            if fixture_display_id(dev) != display:
                raise RuntimeError('The virtual display changed before the comparison')
        with mac_native_fixture(lifetime=idle + 32, workload='seam-probe', dev=dev,
                                passive_front=passive_front) as fixture:
            if fixture.audit['targetDisplay'] != display:
                raise RuntimeError('The Mac fixture confirmed a different virtual display')
            state = dev.js(INSTALL)
            wait_for(lambda: dev.js('qaSeams.guard()'), 7, 'The synthetic decoder fixture did not appear')

            def verify_fixture():
                if not passive_geometry_matches(fixture.geometry(), display) or fixture_display_id(dev) != display:
                    raise RuntimeError('The audited passive fixture was no longer visible on the same virtual screen')

            verify_fixture()
            fixture.seam_motion(motion)
            wait_for(lambda: dev.js('qaSeams.phase()') == phase, 4, 'The requested fixture phase was not received')
            time.sleep(idle)
            verify_fixture()
            tap = TAP
            if headers_only or software_reference:
                headers = Path(__file__).with_name('hp_avc_frame_numbers.js').read_text(encoding='utf-8')
                compare = headers
                if software_reference:
                    compare = Path(__file__).with_name('hp_avc_reference.js').read_text(encoding='utf-8')
                    compare = compare.replace('__HEADERS__', headers)
                tap = tap.replace(COMPARE, compare)
            dev.js(tap.replace('__DISPLAY__', str(display)).replace('__PHASE__', json.dumps(phase)))
            try:
                dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb._ardHp.reoffer())")
                wait_capture(dev)
                verify_fixture()
                comparison = dev.js('qaDecoderMatch.finish()', timeout=28)
                verify_fixture()
                if software_reference and comparison['state'] == 'compared':
                    ffmpeg_reference(comparison)
            finally:
                dev.js('qaDecoderMatch.clear()', timeout=3)
    return {'loopbackOnly': False, 'viewer': state, 'comparison': comparison,
            'phase': phase, 'phaseSecondsBeforeKeyRequest': idle,
            'freshKeyAfterMediaReoffer': True, 'passiveFixture': True, 'isolatedDisplayVerified': True}


START = re.compile(rb'\x00\x00\x00?\x01')


def synthetic_media():
    width, stride, stripes = 1248, 192, 4
    height = stride * stripes - 8
    # Partial capture, wrong rail, valid capture, wrong phase.
    parts = [(3, i) for i in (0, 2, 3)] + [(capture, i) for capture in (4, 5, 6) for i in range(stripes)]
    raw = bytearray()
    pixels = width * stride
    for capture, stripe in parts:
        luma = bytearray([56 + stripe * 19 + capture]) * pixels
        for y in range(stride):
            encoded_row = y + (stripe + (capture == 4 and stripe == 1)) * stride
            gray = encoded_row ^ (encoded_row >> 1)
            for bit in range(12):
                x = width - 216 + bit * 16
                luma[y * width + x:y * width + x + 16] = bytes([228 if gray & (1 << bit) else 18]) * 16
            if stripe == 0 and (112 <= y < 136 or 144 <= y < 168):
                white = (y >= 144) != (capture == 6)
                head = y * width + 440
                luma[head:head + 24] = bytes([235 if white else 16]) * 24
        raw.extend(luma)
        raw.extend(bytes([94 + stripe * 11]) * (pixels // 4))
        raw.extend(bytes([170 - stripe * 9]) * (pixels // 4))

    stream = subprocess.run([
        'ffmpeg', '-hide_banner', '-loglevel', 'error', '-f', 'rawvideo', '-pixel_format', 'yuv420p',
        '-video_size', f'{width}x{stride}', '-i', 'pipe:0', '-frames:v', str(len(parts)),
        '-c:v', 'libx264', '-threads', '1', '-preset', 'veryfast', '-profile:v', 'main', '-qp', '6',
        '-x264-params', 'aud=1:bframes=0:scenecut=0:keyint=60:colorprim=bt709:transfer=bt709:colormatrix=bt709',
        '-f', 'h264', 'pipe:1',
    ], input=raw, capture_output=True, check=True, timeout=15).stdout
    start = [match.start() for match in START.finditer(stream) if stream[match.end()] & 31 == 9]
    if len(start) != len(parts) or start[0] != 0:
        raise RuntimeError('The synthetic Annex B access units could not be identified')
    chunks = [{'captureId': capture, 'stripe': stripe, 'timestamp': 71 + i * 2,
               'type': 'key' if i == 0 else 'delta',
               'encoded': b64encode(stream[pos:end]).decode('ascii')}
              for i, ((capture, stripe), pos, end) in enumerate(zip(parts, start, start[1:] + [len(stream)]))]
    sps = next(stream[match.end() + 1:match.end() + 4] for match in START.finditer(stream)
               if stream[match.end()] & 31 == 7)
    return {'config': {'codec': 'avc1.' + sps.hex(), 'optimizeForLatency': True}, 'chunks': chunks,
            'media': {'width': width, 'height': height, 'stride': stride, 'stripes': stripes}}


def synthetic(exe):
    args = synthetic_media()
    tap = TAP.replace("const {default:ui} = await import('./noVNC/app/ui.js');", 'const ui = fixtureUI;')
    tap = tap.replace('__DISPLAY__', '71').replace('__PHASE__', "'static'")
    tap = tap.replace('|| !window.ipc', '|| denyNativeBridge || !window.ipc')
    program = f"""async args => {{
        for (const chunk of args.chunks) {{
            chunk.data = Uint8Array.from(atob(chunk.encoded), c => c.charCodeAt(0));
            delete chunk.encoded;
        }}
        history.replaceState(null, '', '?deskClipboard=0');
        const mockDecoder = () => new VideoDecoder({{ output: frame => frame.close(), error: () => {{}} }});
        const original = {{ _decoder: mockDecoder(), _stripeHeight: args.media.stride }};
        const session = {{ _sink: original, video: args.media, state: 'streaming' }};
        const rfb = {{ _ardHp: session, _ardSelectedDisplay: 71, _ardDisplays: [{{id:71}}, {{id:72}}],
            viewOnly: true, _ardEncryptionEnabled: true, ardOnVirtualDisplay: () => true }};
        const fixtureUI = {{ connected: true, rfb }};
        window.qaSeams = {{ phase: () => 'static', fixtureMarker: () => true }};
        let denyNativeBridge = false;
        const attach = () => {tap};
        async function pass(changeDisplay, blockNative = false) {{
            denyNativeBridge = blockNative;
            session._sink = original;
            rfb._ardSelectedDisplay = 71;
            await attach();
            const decoder = mockDecoder();
            const canvas = Object.assign(document.createElement('canvas'), {{width: 480, height: 192}});
            const ctx = canvas.getContext('2d');
            ctx.fillRect(440, 112, 24, 24);
            ctx.fillStyle = '#fff';
            ctx.fillRect(440, 144, 24, 24);
            document.body.appendChild(canvas);
            const sink = session._sink = {{ _decoder: decoder, _canvas: canvas,
                _sourceOf: new Map(), _stripeOf: new Map(), stats: {{ decoder: 'WebCodecs' }} }};
            try {{
                decoder.configure(args.config);
                for (const [index, chunk] of args.chunks.entries()) {{
                    if (changeDisplay && index === 1) rfb._ardSelectedDisplay = 72;
                    sink._sourceOf.set(chunk.timestamp, chunk.captureId);
                    sink._stripeOf.set(chunk.timestamp, chunk.stripe);
                    decoder.decode(new EncodedVideoChunk(chunk));
                }}
                await decoder.flush();
                return await qaDecoderMatch.finish();
            }} finally {{
                qaDecoderMatch.clear();
                canvas.remove();
                if (decoder.state !== 'closed') decoder.close();
            }}
        }}
        try {{
            return {{ comparison: await pass(false), changedDisplay: await pass(true), noNative: await pass(false, true) }};
        }}
        finally {{ original._decoder.close(); delete window.qaSeams; delete window.qaDecoderMatch; }}
    }}"""
    result = readback(exe, args, False, program=program)
    return {'loopbackOnly': True, 'phase': 'synthetic', **result}


def assert_synthetic(result):
    comparison = result['comparison']
    assert result['changedDisplay']['state'] == 'fixture-scope-lost', result['changedDisplay']
    assert result['changedDisplay']['capturedChunks'] == 0, result['changedDisplay']
    unavailable = result['noNative']
    assert unavailable['state'] == 'compared', unavailable
    assert unavailable['decoders']['OpenH264']['error'] == 'LocalBridgeUnavailable', unavailable
    assert [len(pair['captures']) for pair in unavailable['comparisons']] == [1, 0, 0], unavailable
    assert comparison['state'] == 'compared', comparison
    assert comparison['completeInputCaptures'] == [4, 5, 6], comparison
    assert all(decoder['railRejected'] == 2 and decoder['outputPictures'] == 15
               for decoder in comparison['decoders'].values()), comparison
    expected_rejections = [
        {'timestamp': 79, 'expectedStripe': 1, 'reason': 'row-encoding', 'alignedStripe': 2},
        {'timestamp': 93, 'expectedStripe': 0, 'reason': 'marker', 'alignedStripe': 0},
    ]
    assert all(decoder['rejections'] == expected_rejections
               for decoder in comparison['decoders'].values()), comparison
    assert comparison['decoders']['OpenH264']['skippedPictures'] == 0, comparison
    assert len(comparison['comparisons']) == 3, comparison
    for pair in comparison['comparisons']:
        assert [capture['captureId'] for capture in pair['captures']] == [5], pair
        edges = pair['captures'][0]['edges']
        assert [edge['row'] for edge in edges] == [192, 384, 576], edges
        for edge in edges:
            for swatch in edge['swatches'].values():
                assert all(abs(delta - expected) <= 2 for delta, expected in zip(swatch['firstDelta'], (19, 11, -9))), swatch
                assert swatch['secondMinusFirstDelta'] == [0, 0, 0], swatch
                assert swatch['maxSampleDifferenceBefore'] == swatch['maxSampleDifferenceAfter'] == [0, 0, 0], swatch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--synthetic', action='store_true', help='Run the Windows loopback-only self-test')
    mode.add_argument('--live-mac', action='store_true', help='Require explicit authorization for a passive virtual-screen run')
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--sha256')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--density', choices=['auto', 'physical', '4k'], default='auto')
    parser.add_argument('--idle-seconds', type=int, choices=range(31), default=10, metavar='0..30')
    parser.add_argument('--motion', action='store_true')
    comparison = parser.add_mutually_exclusive_group()
    comparison.add_argument('--headers-only', action='store_true', help='Inspect four-stripe AVC picture numbering on the isolated fixture')
    comparison.add_argument('--ffmpeg-reference', action='store_true', help='Compare marked Mac AVC swatches with FFmpeg software output')
    parser.add_argument('--passive-front', action='store_true', help='Only on an audited nonactivating virtual-screen panel')
    args = parser.parse_args()
    digest = studio_release_hash(args.exe)
    if args.sha256 and args.sha256.lower() != digest:
        parser.error('Executable SHA-256 did not match')
    if args.synthetic:
        result = synthetic(args.exe)
    else:
        result = live(args.exe, args.density, args.idle_seconds, args.motion, args.passive_front,
                      args.headers_only, args.ffmpeg_reference)
    result.update(buildSha256=digest, samplesPersisted=False, clipboardSync=False,
                  interpretation=('Slice headers in decoder input order. Only numerical metadata is retained.'
                                  if args.headers_only else '8-bit YCbCr comparisons on verified fixture stripes.'
                                  if args.ffmpeg_reference else
                                  'WebCodecs requests decode preferences. Formats are observed, hardware use is not proven.'))
    payload = json.dumps(result, indent=2) + '\n'
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(payload, encoding='utf-8')
    if args.synthetic:
        assert_synthetic(result)
    print(f"{result['comparison']['state']}: {args.report}")
    return 0 if result['comparison']['state'] == 'compared' else 2


if __name__ == '__main__':
    raise SystemExit(main())
