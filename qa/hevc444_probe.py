"""Exercise HEVC RExt 8-bit 4:4:4 in packaged WebView2 and NVIDIA NVDEC, locally."""

import argparse
from base64 import b64encode
import hashlib
import json
from pathlib import Path
import re
import statistics
import subprocess
import tempfile

from hp_reference_loss import readback


START = re.compile(rb'\x00\x00\x00?\x01')
PROBE = Path(__file__).with_suffix('.js').read_text(encoding='utf-8')


def run(command, seconds=60):
    return subprocess.run(command, capture_output=True, check=True, timeout=seconds)


def encode(path, width, height, count, chroma):
    pixel_format = 'yuv' + chroma + 'p'
    profile = 'main444-8' if chroma == '444' else 'main'
    # testsrc provides changing content; the 4:4:4 source adds an isoluminant
    # one-pixel chroma comb so full-resolution U and V can be verified.
    source = f'testsrc=size={width}x{height}:rate=60,format={pixel_format}'
    if chroma == '444':
        source += ",geq=lum='if(lt(Y,24),128,lum(X,Y))':cb='if(lt(Y,24),64+mod(X,2)*128,cb(X,Y))'"
        source += ":cr='if(lt(Y,24),192-mod(X,2)*128,cr(X,Y))'"
    run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-filter_threads', '2',
         '-f', 'lavfi', '-i', source, '-frames:v', str(count), '-c:v', 'libx265',
         '-preset', 'ultrafast', '-threads', '4', '-profile:v', profile, '-crf', '17',
         '-x265-params', 'pools=4:frame-threads=2:log-level=error:aud=1:repeat-headers=1:bframes=0:'
         'keyint=240:scenecut=0:level-idc=5.1:high-tier=1:colorprim=bt709:transfer=bt709:colormatrix=bt709',
         '-f', 'hevc', str(path)], seconds=150)
    info = run(['ffprobe', '-v', 'error', '-show_entries', 'stream=profile,pix_fmt,width,height,level',
                '-of', 'json', str(path)])
    info = json.loads(info.stdout)['streams'][0]
    assert info['pix_fmt'] == pixel_format and info['width'] == width and info['height'] == height, info
    assert info['profile'] == ('Rext' if chroma == '444' else 'Main'), info
    return info


def nal_units(data):
    marks = list(START.finditer(data))
    return [data[mark.end():end] for mark, end in zip(marks, [m.start() for m in marks[1:]] + [len(data)])]


def split_access_units(data):
    marks = [m.start() for m in START.finditer(data) if (data[m.end()] >> 1) & 63 == 35]
    assert marks[0] == 0
    return [data[start:end] for start, end in zip(marks, marks[1:] + [len(data)])]


def hvcc(source):
    mp4 = source.with_suffix('.mp4')
    run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-r', '60', '-i', str(source),
         '-c:v', 'copy', '-tag:v', 'hvc1', str(mp4)])
    data = mp4.read_bytes()
    at = data.rfind(b'hvcC')
    assert at >= 4 and data[at + 4] == 1
    end = at - 4 + int.from_bytes(data[at - 4:at], 'big')
    config = data[at + 4:end]
    assert config[21] & 3 == 3 and config[22] >= 3  # Length fields are 4 bytes.
    assert (config[16] & 3) in (1, 3) and config[17] & 7 == config[18] & 7 == 0
    return config


def browser_asset(path, info, count):
    data = path.read_bytes()
    units = split_access_units(data)
    assert len(units) == count
    return {'info': info, 'description': b64encode(hvcc(path)).decode(),
            'units': [b64encode(au).decode() for au in units],
            'sourceBytes': len(data), 'sourceSha256': hashlib.sha256(data).hexdigest()}


CUDA = ['-hwaccel', 'cuda', '-hwaccel_output_format', 'cuda', '-c:v', 'hevc']


def frame_hash(path, args, filters):
    result = run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-xerror', *args,
                  '-i', str(path), *filters, '-f', 'hash', '-hash', 'sha256', 'pipe:1'])
    return result.stdout.decode().strip().split('=', 1)[1]


def nvdec(path, count, loops):
    software = frame_hash(path, ['-c:v', 'hevc'], ['-pix_fmt', 'yuv444p'])
    gpu = frame_hash(path, CUDA, ['-vf', 'hwdownload,format=yuv444p'])
    assert gpu == software, (gpu, software)
    sample = run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-i', str(path), '-frames:v', '1',
                  '-vf', 'crop=16:4:0:8', '-pix_fmt', 'yuv444p', '-f', 'rawvideo', 'pipe:1']).stdout
    assert len(sample) == 3 * 16 * 4
    comb = [list(sample[plane * 64:plane * 64 + 16]) for plane in (1, 2)]
    assert min(abs(a - b) for row in comb for a, b in zip(row, row[1:])) > 96, comb
    # Raw HEVC cannot seek for FFmpeg's -stream_loop. Each copy starts with an
    # IDR plus its VPS/SPS/PPS, so concatenation preserves the exact bytes.
    repeated = path.with_name('repeated.hevc')
    repeated.write_bytes(path.read_bytes() * loops)
    runs = {}
    for mode, filters in (('deviceResident', []), ('downloadYuv444', ['-vf', 'hwdownload,format=yuv444p'])):
        times = []
        for _ in range(3):
            result = run(['ffmpeg', '-hide_banner', '-loglevel', 'verbose', '-xerror', '-benchmark',
                          *CUDA, '-i', str(repeated), *filters,
                          '-an', '-fps_mode', 'passthrough', '-f', 'null', '-'])
            details = result.stderr.decode(errors='replace')
            assert 'pixfmt:cuda' in details, 'CUDA decode did not reach the filter graph'
            frames = int(re.search(r'(\d+) frames decoded; 0 decode errors', details)[1])
            encoded = int(re.search(r'(\d+) frames encoded;', details)[1])
            assert frames == encoded == count * loops, (frames, encoded)
            seconds = float(re.search(r'rtime=([\d.]+)s', details)[1])
            times.append({'frames': frames, 'wallSeconds': seconds, 'stripeFramesPerSecond': round(frames / seconds, 1)})
        median = statistics.median(t['stripeFramesPerSecond'] for t in times)
        runs[mode] = {'runs': times, 'medianStripeFramesPerSecond': median,
                      'medianFourStripeEquivalentFps': round(median / 4, 2)}
    return {'codec': 'FFmpeg hevc with forced CUDA/NVDEC frame output', 'surfaceFormat': 'cuda',
            'downloadFormat': 'yuv444p', 'downloadSha256': gpu, 'softwareSha256': software,
            'matchedAllPlanes': gpu == software, 'firstFrameOnePixelChromaComb': {'Cb': comb[0], 'Cr': comb[1]},
            'throughput': runs}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', required=True, type=Path)
    parser.add_argument('--report', required=True, type=Path)
    args = parser.parse_args()
    with args.exe.open('rb') as exe:
        sha = hashlib.file_digest(exe, 'sha256').hexdigest()
    device = run(['nvidia-smi', '--query-gpu=name,driver_version', '--format=csv,noheader'], seconds=10)
    version = run(['ffmpeg', '-version'], seconds=10).stdout.decode().splitlines()[0]
    with tempfile.TemporaryDirectory(prefix='hu-hevc444-') as folder:
        jobs = {
            'smallRext444': (640, 384, 24, '444'),
            'smallMain420Control': (640, 384, 24, '420'),
            'wideRext444Stripe': (3840, 544, 96, '444'),
        }
        inputs = {}
        for name, (width, height, count, chroma) in jobs.items():
            path = Path(folder) / (name + '.hevc')
            meta = encode(path, width, height, count, chroma)
            inputs[name] = browser_asset(path, meta, count)
        reference = nvdec(path, count, loops=8)
        browser = readback(args.exe, inputs, False, program=PROBE)
    evidence = {'scope': 'Windows loopback and synthetic codec streams only', 'buildSha256': sha,
                'nvidia': device.stdout.decode().strip(), 'ffmpeg': version, 'nvdec': reference, 'webView2': browser}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(evidence, indent=2) + '\n', encoding='utf-8')
    for label, clip in browser['assets'].items():
        print(f"{label} {clip['codec']}: {sum(t['frames'] > 0 for t in clip['trials'])}/{len(clip['trials'])} trials output frames")
    for mode, entry in reference['throughput'].items():
        print(f"{mode}: {entry['medianStripeFramesPerSecond']} stripes/s, {entry['medianFourStripeEquivalentFps']} four-stripe equivalent fps")


if __name__ == '__main__':
    main()
