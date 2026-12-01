"""Compare packed NVDEC bridge planes with an independent software HEVC decode."""

import argparse
from base64 import b64encode
import hashlib
import json
from pathlib import Path
import tempfile

from hevc444_probe import encode, run, split_access_units
from hp_reference_loss import readback


WIDTH, HEIGHT, COUNT = 3840, 544, 8
REFERENCES = [1, 3]
PROGRAM = r"""async fixtures => {
    const { NativeHevc } = await import('./ard/hp/native-hevc.js');
    const result = {};
    const hex = value => Array.from(new Uint8Array(value),
        byte => byte.toString(16).padStart(2, '0')).join('');
    const OriginalSocket = WebSocket;
    for (const [name, { units, references }] of Object.entries(fixtures)) {
        result[name] = {};
        for (const transport of ['raw', 'shared']) {
            if (transport === 'raw') {
                window.WebSocket = new Proxy(OriginalSocket, { construct(Target, [url, ...args]) {
                    const endpoint = new URL(url, location.href);
                    endpoint.searchParams.delete('shared');
                    return Reflect.construct(Target, [endpoint, ...args]);
                } });
            }
            let decoder;
            const digests = [], skipped = [], omitted = [];
            let failure = null;
            try {
                decoder = new NativeHevc(frame => frame.close(), stamp => skipped.push(stamp),
                    reason => { failure = reason; }, ({ timestamp, width, height, planes }) => {
                        // Own these exact bytes before the decoder ACK lets
                        // NVDEC reuse the slot. No VideoFrame conversion.
                        const pixels = new Uint8Array(planes[0].buffer, planes[0].byteOffset,
                            3 * width * height).slice();
                        digests.push(crypto.subtle.digest('SHA-256', pixels).then(hash =>
                            [timestamp, width, height, hex(hash)]));
                        return { timestamp, close() {} };
                    }, undefined, stamp => omitted.push(stamp));
                for (const [don, bytes] of units.entries()) {
                    decoder.submit({ don, data: Uint8Array.from(atob(bytes), ch => ch.charCodeAt(0)) });
                }
                const marked = [...decoder.omitDisplay(references)];
                await decoder.drain();
                result[name][transport] = {
                    digests: await Promise.all(digests), skipped, marked, omitted,
                    stats: decoder.transportStats,
                };
            } catch (error) {
                throw Error(name + '/' + transport + ': ' + (failure ?? error.message));
            } finally {
                decoder?.close();
                window.WebSocket = OriginalSocket;
            }
        }
    }
    return result;
}"""


def sha(data):
    return hashlib.sha256(data).hexdigest()


def fixture(path):
    info = json.loads(run(['ffprobe', '-v', 'error', '-show_entries',
                           'stream=width,height,coded_width,coded_height,pix_fmt',
                           '-of', 'json', str(path)]).stdout)['streams'][0]
    assert info['pix_fmt'] == 'yuv444p' and info['coded_width'] == WIDTH and info['coded_height'] == HEIGHT, info
    width, height = info['width'], info['height']
    pixels = run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-xerror', '-hwaccel', 'none',
                  '-apply_cropping', '1', '-i', str(path), '-frames:v', str(COUNT),
                  '-fps_mode', 'passthrough', '-pix_fmt', 'yuv444p', '-f', 'rawvideo', 'pipe:1']).stdout
    size = 3 * width * height
    assert len(pixels) == COUNT * size, (len(pixels), info)
    units = split_access_units(path.read_bytes())
    assert len(units) == COUNT
    expected = [[index, width, height, sha(pixels[index * size:(index + 1) * size])]
                for index in range(COUNT) if index not in REFERENCES]
    return {'references': REFERENCES, 'units': [b64encode(au).decode('ascii') for au in units]}, expected, info


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='hu-nvdec-copy-') as work:
        directory = Path(work)
        source = directory / 'uncropped.hevc'
        encode(source, WIDTH, HEIGHT, COUNT, '444')
        fixtures, expected, metadata = {}, {}, {}
        crops = {'uncropped': None, 'horizontal': (32, 4, 0, 0), 'vertical': (32, 4, 2, 4)}
        for name, crop in crops.items():
            target = source if crop is None else directory / f'{name}.hevc'
            if crop:
                options = ':'.join(f'crop_{key}={value}'
                                   for key, value in zip(('left', 'right', 'top', 'bottom'), crop))
                run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-i', str(source),
                     '-map', '0:v:0', '-c:v', 'copy', '-bsf:v', 'hevc_metadata=' + options, str(target)])
            fixtures[name], expected[name], metadata[name] = fixture(target)
        results = readback(args.exe.resolve(), fixtures, False, program=PROGRAM)

    for name, transports in results.items():
        for mode, result in transports.items():
            assert result['marked'] == sorted(result['omitted']) == REFERENCES, (name, mode, result)
            assert result['skipped'] == [] and sorted(result['digests']) == expected[name], (name, mode, result)
            stats = result['stats']
            assert stats['referenceOnlyFrames'] == len(REFERENCES)
            assert stats['sharedFrames'] + stats['socketFrames'] == len(expected[name])
            assert (stats['sharedFrames'] > 0) == (mode == 'shared'), (name, mode, stats)
    with args.exe.open('rb') as data:
        digest = hashlib.file_digest(data, 'sha256').hexdigest()
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps({'exeSha256': digest, 'loopbackOnly': True, 'macConnected': False,
                                       'softwareTruth': metadata, 'results': results}, indent=2) + '\n', encoding='utf8')
    print(f'{len(results) * 2} bridge cases match FFmpeg and preserve both marked references')


if __name__ == '__main__':
    main()
