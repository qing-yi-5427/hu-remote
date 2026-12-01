"""Measure where the local 4K I444 decode and presentation pipeline spends time."""

import argparse
import asyncio
from base64 import b64encode
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import time
from urllib.parse import urlsplit, urlunsplit

from websockets.asyncio.client import connect

from app_executable import app_executable
from hp_hevc_replay import generate
from hp_replay import workbench
from legacy_session import wait_for


WIDTH, STRIPE_HEIGHT, STRIPES, HEADER = 3840, 544, 4, 16
RAW_BYTES = WIDTH * STRIPE_HEIGHT * 3
STAGES = ('externalSocket', 'windowSocket', 'windowFrame', 'windowCanvas', 'windowReadback')


def metrics(first, begin, end, latency, count, total_bytes):
    elapsed = end - begin
    ordered = sorted(latency)
    return {'firstStripeMs': round(first, 2), 'timedSeconds': round(elapsed / 1000, 4),
            'decodedStripes': count, 'stripesPerSecond': round(count * 1000 / elapsed, 2),
            'fourStripeEquivalentFps': round(count * 1000 / elapsed / STRIPES, 2),
            'latencyP95Ms': round(ordered[(95 * len(ordered) - 1) // 100], 2),
            'rawVideoMiBPerSecond': round(total_bytes / 2**20 * 1000 / elapsed, 2)}


def endpoints(launch_url):
    url = urlsplit(launch_url)
    if url.scheme != 'http' or url.hostname != '127.0.0.1' or not url.path.endswith('/start.html'):
        raise RuntimeError('Expected an isolated loopback workbench')
    return (urlunsplit(('ws', url.netloc, url.path.removesuffix('start.html') + 'hevc', '', '')),
            urlunsplit(('http', url.netloc, '', '', '')))


async def raw_socket(launch_url, clip, packets, credit):
    socket_url, origin = endpoints(launch_url)
    clock = lambda: time.perf_counter() * 1000
    warm = asyncio.Event()
    credits = asyncio.Semaphore(credit)
    sent_at, latency = {}, []
    seen = set()
    first = begin = end = 0
    acks = high_water = 0
    async with connect(socket_url, origin=origin, proxy=None, compression=None,
                       max_size=RAW_BYTES + HEADER, max_queue=4, open_timeout=6, close_timeout=2) as ws:
        if await asyncio.wait_for(ws.recv(), 6) != 'ready':
            raise RuntimeError('The packaged NVDEC relay is unavailable')

        async def submit():
            nonlocal high_water
            for don, (offset, size, _key) in enumerate(packets):
                if don == STRIPES:
                    await warm.wait()
                await credits.acquire()
                sent_at[don] = clock()
                high_water = max(high_water, len(sent_at))
                await ws.send(struct.pack('>d', don) + clip[offset:offset + size])
            await ws.send('drain')

        async def consume():
            nonlocal first, begin, end, acks
            async for data in ws:
                if data == 'drained':
                    return
                if not isinstance(data, bytes) or len(data) < 8:
                    raise RuntimeError('Unexpected NVDEC relay reply')
                don, = struct.unpack_from('>d', data)
                if don not in sent_at:
                    raise RuntimeError('Unknown or repeated NVDEC output timestamp')
                if len(data) == 9 and data[8] == 0:
                    acks += 1
                    continue
                expected = struct.unpack_from('>HH', data, 8) if len(data) >= HEADER else None
                if len(data) != HEADER + RAW_BYTES or expected != (WIDTH, STRIPE_HEIGHT):
                    raise RuntimeError('Incorrect NVDEC raw geometry, length or skipped output')
                received = clock()
                started = sent_at.pop(don)
                seen.add(don)
                credits.release()
                if len(seen) == 1:
                    first = received - started
                if len(seen) == STRIPES:
                    begin = received
                    warm.set()
                if don >= STRIPES:
                    latency.append(received - started)
                    end = received
            raise RuntimeError('The NVDEC relay closed without draining')

        await asyncio.wait_for(asyncio.gather(submit(), consume()), timeout=40)
    if len(seen) != len(packets) or sent_at or not latency:
        raise RuntimeError('The external consumer did not receive all requested pictures')
    count = len(packets) - STRIPES
    return {**metrics(first, begin, end, latency, count, count * RAW_BYTES),
            'bufferedReplies': acks, 'creditHighWater': high_water}


def browser_run(dev, packets, stage, credit, force_canvas2d):
    inputs = {'packets': packets, 'mode': stage, 'credit': credit, 'forceCanvas2d': force_canvas2d}
    program = Path(__file__).with_suffix('.js').read_text(encoding='utf-8')
    result = dev.js(f'({program})({json.dumps(inputs)})', timeout=55)
    if 'error' in result:
        raise RuntimeError(stage + ': ' + result['error'])
    return result


def gpu_sample():
    result = subprocess.run(['nvidia-smi', '--query-gpu=name,driver_version,utilization.gpu,utilization.decoder',
                             '--format=csv,noheader'], capture_output=True, text=True, timeout=5)
    if result.returncode:
        return None
    return [dict(zip(('device', 'driver', 'gpu', 'videoDecoder'), (field.strip() for field in line.split(','))))
            for line in result.stdout.splitlines()]


def run(exe, seconds, credit, rounds, force_canvas2d):
    with exe.open('rb') as binary:
        executable_hash = hashlib.file_digest(binary, 'sha256').hexdigest()
    with tempfile.TemporaryDirectory(prefix='hu-hevc-stages-', ignore_cleanup_errors=True) as folder:
        scratch = Path(folder)
        clip_file = scratch / 'synthetic.hevc'
        all_packets, stream = generate(clip_file, seconds, 60)
        packets = all_packets[:seconds * 60 * STRIPES]
        used = packets[-1][0] + packets[-1][1]
        clip = clip_file.read_bytes()[:used]
        report = {'scope': 'Windows loopback, one synthetic x265 I444 input across all stages',
                  'buildSha256': executable_hash,
                  'timedAccessUnits': len(packets) - STRIPES, 'warmAccessUnits': STRIPES,
                  'capturePixels': [WIDTH, 2160], 'encodedStripePixels': [WIDTH, STRIPE_HEIGHT],
                  'syntheticHevcSha256': hashlib.sha256(clip).hexdigest(), 'syntheticHevcBytes': used,
                  'stream': stream, 'maxOutstanding': credit, 'schedule': 'saturating bounded outstanding AUs',
                  'canvasMode': 'Canvas 2D via QA override' if force_canvas2d else 'packaged default',
                  'readback': 'Known 432-pixel test marker rows at most once per animation interval',
                  'displayCounter': 'rAF/commits, no physical scanout measurement', 'rounds': []}
        with workbench(exe, scratch / 'profile') as dev:
            launch = dev.js('location.href')
            endpoints(launch)
            old_width = dev.js('innerWidth')
            dev.js("window.ipc.postMessage('maximize'); true")
            wait_for(lambda: dev.js('document.visibilityState') == 'visible', 5, 'Visible workbench required')
            # Populate the WebView before timing, in bounded CDP messages.
            dev.js('window.qaHevcStageParts=[]; true')
            for offset in range(0, len(clip), 512 * 1024):
                data = b64encode(clip[offset:offset + 512 * 1024]).decode('ascii')
                dev.js(f'window.qaHevcStageParts.push(Uint8Array.from(atob({json.dumps(data)}),c=>c.charCodeAt(0))); true')
            report['window'] = dev.js(f'''({{
                beforeMaximizeCssWidth:{old_width}, viewportCss:[innerWidth,innerHeight],
                devicePixelRatio, focused:document.hasFocus(), visibility:document.visibilityState
            }})''')
            for take in range(rounds):
                row = {}
                report['rounds'].append(row)
                order = STAGES if take % 2 == 0 else STAGES[::-1]
                for stage in order:
                    try:
                        if stage == 'externalSocket':
                            data = asyncio.run(raw_socket(launch, clip, packets, credit))
                        else:
                            data = browser_run(dev, packets, stage, credit, force_canvas2d)
                        print(f'{stage}: {data["fourStripeEquivalentFps"]:.2f} four-stripe equivalent fps', flush=True)
                    except (RuntimeError, TimeoutError, OSError) as error:
                        data = {'error': str(error)}
                        print(f'{stage}: {error}', flush=True)
                    row[stage] = data
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, choices=range(2, 9), default=3)
    parser.add_argument('--credit', type=int, choices=(4, 8, 16, 32), default=16)
    parser.add_argument('--rounds', type=int, choices=(1, 2, 3), default=1)
    parser.add_argument('--force-canvas2d', action='store_true', help='Use the existing CPU VideoFrame path for a control run')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    before = gpu_sample()
    evidence = run(app_executable(args.exe), args.seconds, args.credit, args.rounds, args.force_canvas2d)
    evidence['gpuBefore'] = before
    evidence['gpuAfter'] = gpu_sample()
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(evidence, indent=2) + '\n', encoding='utf-8')
    return int(any('error' in stage for take in evidence['rounds'] for stage in take.values()))


if __name__ == '__main__':
    raise SystemExit(main())
