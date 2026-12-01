"""Compare native AVC color metadata and synthetic swatches with WebCodecs on Windows."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import subprocess

from hp_reference_loss import readback


def encode_swatches(options):
    def plane(levels, width, height):
        return bytes(levels[x * 4 // width] for x in range(width)) * height

    yuv = (plane([32, 96, 172, 225], 96, 64) + plane([148, 92, 190, 125], 48, 32) +
           plane([140, 174, 122, 128], 48, 32))
    params = ['-x264-params', options] if options else []
    stream = subprocess.run([
        'ffmpeg', '-hide_banner', '-loglevel', 'error', '-f', 'rawvideo', '-pixel_format', 'yuv420p',
        '-video_size', '96x64', '-i', 'pipe:0', '-frames:v', '1', '-c:v', 'libx264', '-threads', '1',
        '-preset', 'ultrafast', '-qp', '1', *params, '-f', 'h264', 'pipe:1',
    ], input=yuv, capture_output=True, check=True, timeout=15)
    return base64.b64encode(stream.stdout).decode('ascii')


def sample(colorspace, full_range):
    options = f'colorprim={colorspace}:transfer={colorspace}:colormatrix={colorspace}:fullrange='
    return encode_swatches(options + ('on' if full_range else 'off'))


PROBE = """async media => {
    const {NativeAvc} = await import('./ard/hp/native-avc.js');
    const {avcCodecFromAnnexB} = await import('./ard/hp/h264.js');
    const result = {};
    for (const [label, encoded] of Object.entries(media)) {
        const data = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
        result[label] = {};
        for (const backend of ['web', 'native']) {
            let decoder;
            try {
                const frame = await new Promise((resolve, reject) => {
                    const timeout = setTimeout(() => reject(Error('No frame from ' + backend)), 3000);
                    const output = f => { clearTimeout(timeout); resolve(f); };
                    const fail = e => { clearTimeout(timeout); reject(e); };
                    if (backend === 'native') {
                        decoder = new NativeAvc(output, () => fail(Error('Buffered swatch')), fail);
                        decoder.submit({don: 1, data});
                    } else {
                        decoder = new VideoDecoder({output, error: fail});
                        decoder.configure({codec: avcCodecFromAnnexB(data), hardwareAcceleration: 'prefer-software'});
                        decoder.decode(new EncodedVideoChunk({data, type: 'key', timestamp: 1}));
                        decoder.flush().catch(fail);
                    }
                });
                const canvas = document.createElement('canvas');
                canvas.width = 96; canvas.height = 64;
                const ctx = canvas.getContext('2d', {colorSpace: 'srgb', willReadFrequently: true});
                ctx.drawImage(frame, 0, 0);
                const colors = [12,36,60,84].map(x => Array.from(ctx.getImageData(x,12,1,1).data).slice(0,3));
                result[label][backend] = {colorSpace: frame.colorSpace.toJSON(), format: frame.format, colors};
                frame.close();
            } finally { decoder?.close(); }
        }
    }
    return result;
}"""


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', required=True, type=Path)
    parser.add_argument('--sha256')
    parser.add_argument('--report', required=True, type=Path)
    parser.add_argument('--baseline', action='store_true', help='Require the original lost full-range flag.')
    args = parser.parse_args()
    with args.exe.open('rb') as binary:
        digest = hashlib.file_digest(binary, 'sha256').hexdigest()
    assert not args.sha256 or args.sha256.lower() == digest, digest
    media = {f'{space}-' + ('full' if full else 'limited'): sample(space, full)
             for space in ('bt709', 'smpte170m') for full in (True, False)}
    if not args.baseline:
        extra = {
            'untagged': '',
            'range-only-limited': 'videoformat=component:fullrange=off',
            'range-only-full': 'fullrange=on',
            'jpeg-full': 'colorprim=bt709:transfer=iec61966-2-1:colormatrix=smpte170m:fullrange=on',
            'bt2020-pq-full': 'colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:fullrange=on',
            'apple-display-p3-full': 'colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709:fullrange=on',
            'partial-matrix-full': 'colormatrix=smpte170m:fullrange=on',
            'complete-matrix-full': 'colorprim=bt709:transfer=bt709:colormatrix=smpte170m:fullrange=on',
        }
        media.update((label, encode_swatches(options)) for label, options in extra.items())
    result = readback(args.exe, media, True, program=PROBE)
    comparisons = {}
    for label, data in result.items():
        # Chromium's compressed decoder can discard partial tags altogether.
        # Compare the native partial stream with fully signaled expected defaults.
        reference = 'complete-matrix-full' if label == 'partial-matrix-full' else label
        web, native = result[reference]['web'], data['native']
        delta = max(abs(a - b) for x, y in zip(web['colors'], native['colors']) for a, b in zip(x, y))
        comparisons[label] = {'webReference': reference, 'maxRgbDifference': delta}
    report = {'sha256': digest, 'loopbackOnly': True, 'swatches': result, 'comparisons': comparisons}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    for label, data in result.items():
        comparison = comparisons[label]
        web = result[comparison['webReference']]['web']
        delta = comparison['maxRgbDifference']
        print(label, web['colorSpace'], data['native']['colorSpace'], 'maximum channel difference', delta)
        assert web['colorSpace']['fullRange'] == label.endswith('-full')
        if args.baseline:
            assert data['native']['colorSpace']['fullRange'] is False
            if label.endswith('-full'):
                assert delta > 4
        else:
            assert web['colorSpace'] == data['native']['colorSpace'], label
            assert delta <= 2, (label, delta)
