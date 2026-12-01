"""Play synthetic 4K60 HEVC 4:4:4 stripes through the packaged NVDEC bridge."""

import argparse
from base64 import b64encode
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from app_executable import app_executable
from hp_replay import SPARSE_COUNT, workbench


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


def run(exe, seconds, fps, readback_ms, warmup):
    with tempfile.TemporaryDirectory(prefix='hu-hevc-4k-replay-', ignore_cleanup_errors=True) as directory:
        scratch = Path(directory)
        clip = scratch / 'synthetic.hevc'
        packets, stream = generate(clip, seconds, fps)
        size = clip.stat().st_size
        with clip.open('rb') as file:
            fixture = hashlib.file_digest(file, 'sha256').hexdigest()
        program = Path(__file__).with_name('hp_replay.js').read_text(encoding='utf-8')
        with workbench(exe, scratch / 'profile') as dev:
            dev.js('window.qaReplayBytes=[]; true')
            with clip.open('rb') as video:
                while part := video.read(512 * 1024):
                    encoded = json.dumps(b64encode(part).decode('ascii'))
                    dev.js(f'window.qaReplayBytes.push(Uint8Array.from(atob({encoded}),ch=>ch.charCodeAt(0))); true')
            inputs = {'codec': 'hevc', 'packets': packets, 'seconds': seconds, 'sparseCount': SPARSE_COUNT,
                      'denseReadbackPeriodMs': readback_ms, 'warmFirstCapture': warmup, 'fps': fps}
            outcome = dev.js(f'({program})({json.dumps(inputs)})', timeout=seconds + 18)
    with exe.open('rb') as file:
        release = hashlib.file_digest(file, 'sha256').hexdigest()
    dense = outcome['dense']
    stripes = seconds * fps * 4
    color = dense.get('firstColorSpace')
    chroma = dense.get('nativeChroma')
    rgb_comb = dense.get('canvasChromaComb')
    comb_preserved = chroma and rgb_comb and all(
        min(abs(a - b) for a, b in zip(row, row[1:])) > 70 for row in (chroma['Cb'], chroma['Cr'])) and all(
        min(max(abs(a - b) for a, b in zip(left, right)) for left, right in zip(row, row[1:])) > 100
        for row in rgb_comb)
    passed = bool(not outcome['errors'] and dense['decoder'] == 'NVDEC' and dense['decodedFormats'] == ['I444'] and
              color == {'primaries': 'smpte432', 'transfer': 'iec61966-2-1', 'matrix': 'bt709', 'fullRange': True} and
              comb_preserved and
              dense['submitted'] == dense['decoded'] == stripes and not dense['dropped'] and
              dense['fullCanvasCommits'] == seconds * fps and dense['backlogAfterDrain'] == 0 and
              dense['rafReadbackMixedCaptureStates'] == 0 and dense['lastDenseSample'] == list(range(stripes - 4, stripes)) and
              outcome['sparseAllConfirmed'] and outcome['interleaved']['passed'])
    return {'buildSha256': release, 'syntheticHevcSha256': fixture, 'syntheticHevcBytes': size,
            'stream': stream, 'denseReadbackPeriodMs': readback_ms, 'passed': passed, 'result': outcome,
            'scope': 'Windows loopback, packaged native NVDEC socket, I444 frames and synthetic overlay pixels. '
                     'The rAF samples are browser-window proxies and do not measure scanout.'}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, choices=range(3, 13), default=8, metavar='3–12')
    parser.add_argument('--fps', type=int, choices=(30, 60), default=60)
    parser.add_argument('--dense-read-ms', type=int, choices=range(0, 1001), default=250, metavar='0–1000')
    parser.add_argument('--warmup', action='store_true', help='Decode the first full picture before starting the timed schedule')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    evidence = run(app_executable(args.exe), args.seconds, args.fps, args.dense_read_ms, args.warmup)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(evidence, indent=2) + '\n', encoding='utf-8')
    dense = evidence['result']['dense']
    print(json.dumps({key: dense[key] for key in ('submitted', 'decoded', 'fullCanvasCommits',
                                                'maxBrowserDecodeQueue', 'decodeLatencyP95Ms')}, indent=2))
    for error in evidence['result']['errors']:
        print(error)
    return 0 if evidence['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
