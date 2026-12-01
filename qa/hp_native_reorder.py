"""Compare packaged OpenH264 output with FFmpeg on local synthetic H.264."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile

from hp_reference_loss import readback


WIDTH, HEIGHT, FRAMES = 128, 72, 24
PICTURE_BYTES = WIDTH * HEIGHT * 3 // 2
START_CODE = re.compile(rb'\x00\x00(?:\x00)?\x01')


def fixture(path, options, ffmpeg, ffprobe, profile='main'):
    subprocess.run([
        ffmpeg, '-hide_banner', '-loglevel', 'error', '-f', 'lavfi',
        '-i', f'testsrc2=size={WIDTH}x{HEIGHT}:rate=30', '-frames:v', str(FRAMES),
        '-an', '-c:v', 'libx264', '-threads', '1', '-preset', 'veryfast',
        '-qp', '22', '-profile:v', profile, '-x264-params', 'aud=1:scenecut=0:' + options, '-f', 'h264', path,
    ], check=True, timeout=12)

    def probe(kind, fields):
        data = subprocess.check_output([
            ffprobe, '-v', 'error', '-select_streams', 'v:0',
            '-show_' + kind + 's', '-show_entries', kind + '=' + fields, '-of', 'json', path,
        ], timeout=10)
        return json.loads(data)[kind + 's']

    decoded = subprocess.check_output([
        ffmpeg, '-hide_banner', '-loglevel', 'error', '-i', path, '-pix_fmt', 'yuv420p', '-f', 'rawvideo', 'pipe:1',
    ], timeout=10)
    stream = path.read_bytes()
    packets = probe('packet', 'pos,size')
    frames = probe('frame', 'pkt_pos,pict_type')
    assert len(packets) == len(frames) == FRAMES
    assert len(decoded) == FRAMES * PICTURE_BYTES
    by_offset = {packet['pos']: 400 + 2 * i for i, packet in enumerate(packets)}
    units = []
    for packet in packets:
        offset, size = int(packet['pos']), int(packet['size'])
        data = stream[offset:offset + size]
        units.append({
            'don': by_offset[packet['pos']],
            'data': base64.b64encode(data).decode('ascii'),
            'nalTypes': [nal[0] & 31 for nal in START_CODE.split(data)[1:]],
        })
    expected = [
        {'don': by_offset[frame['pkt_pos']], 'type': frame['pict_type'],
         'hash': hashlib.sha256(decoded[i * PICTURE_BYTES:(i + 1) * PICTURE_BYTES]).hexdigest()}
        for i, frame in enumerate(frames)
    ]
    return units, expected


def input_cases(folder, ffmpeg, ffprobe):
    cases, expected = {}, {}
    for name, profile, options in (
        ('ip', 'baseline', 'bframes=0:keyint=600'),
        ('mainIp', 'main', 'bframes=0:keyint=600'),
        ('b', 'main', 'bframes=2:b-adapt=0:b-pyramid=normal:keyint=600'),
    ):
        cases[name], expected[name] = fixture(folder / (name + '.h264'), options, ffmpeg, ffprobe, profile)
    assert all(frame['type'] in ('I', 'P') for mode in ('ip', 'mainIp') for frame in expected[mode])
    assert any(frame['type'] == 'B' for frame in expected['b'])
    decode_order = [unit['don'] for unit in cases['b']]
    assert [frame['don'] for frame in expected['b']] != decode_order
    assert len({frame['hash'] for frame in expected['b']}) > 12

    units, output = fixture(folder / 'open-gop.h264',
                            'bframes=2:b-adapt=0:b-pyramid=none:keyint=9:min-keyint=9:open-gop=1', ffmpeg, ffprobe)
    by_don = {u['don']: u for u in units}
    intra = next(f for f in output if f['type'] == 'I' and 5 not in by_don[f['don']]['nalTypes'])
    data = by_don[intra['don']]
    assert {7, 8, 1}.issubset(data['nalTypes'])
    cases['nonIdr'] = [data]
    expected['nonIdr'] = [intra]
    return cases, expected


PROBE = """async cases => {
    const {NativeAvc} = await import('./ard/hp/native-avc.js');
    const results = {};
    for (const [mode, units] of Object.entries(cases)) {
        const frames = [], copies = [], skips = [];
        let error;
        const decoder = new NativeAvc(frame => {
            const result = {don: frame.timestamp, width: frame.codedWidth, height: frame.codedHeight, format: frame.format};
            frames.push(result);
            const pixels = new Uint8Array(frame.allocationSize());
            copies.push(frame.copyTo(pixels).then(() => crypto.subtle.digest('SHA-256', pixels))
                .then(hash => {result.hash = Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, '0')).join('');})
                .catch(reason => {error = String(reason);})
                .finally(() => frame.close()));
        }, don => skips.push(don), reason => {error = String(reason);});
        const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
        const until = async (predicate, label) => {
            const end = performance.now() + 4000;
            while (!predicate() && !error && performance.now() < end) await pause(8);
            if (error || !predicate()) throw Error(mode + ' ' + label + ': ' + (error || 'timeout'));
        };
        try {
            for (const {don, data} of units) {
                decoder.submit({don, data: Uint8Array.from(atob(data), c => c.charCodeAt(0))});
                if (mode === 'ip' || mode === 'mainIp') {
                    await until(() => frames.at(-1)?.don === don, 'I/P picture ' + don);
                    if (decoder.decodeQueueSize) throw Error('I/P picture unexpectedly buffered');
                }
            }
            if (mode === 'b') {
                await until(() => decoder.processingQueueSize === 0 && frames.length >= units.length - 4,
                            'normal output and accepted B pictures before drain');
                // Ordinary inactivity must not flush or declare pending pictures lost.
                await pause(220);
            }
            const beforeDrain = {output: frames.length, skipped: skips.length, pending: decoder.decodeQueueSize,
                                 processing: decoder.processingQueueSize, reorder: decoder.reorderQueueSize};
            let drained = false;
            decoder.drain().then(() => {drained = true;}, reason => {error = String(reason);});
            await until(() => drained, 'explicit end of stream');
            await Promise.all(copies);
            if (error || decoder.decodeQueueSize) throw Error(mode + ': ' + (error || 'pictures still pending'));
            results[mode] = {beforeDrain, skips, frames, state: decoder.state};
        } finally {
            decoder.close();
        }
    }
    return results;
}"""


def validate(result, expected):
    for name, take in result.items():
        assert take['state'] == 'drained', name
        normal = name != 'nonIdr'
        if normal:
            assert not take['skips'], name
        elif take['skips']:
            assert not take['frames'] and take['skips'] == [expected[name][0]['don']], take
            continue
        assert all(frame['width'] == WIDTH and frame['height'] == HEIGHT and frame['format'] == 'I420'
                   for frame in take['frames']), name
        assert [frame['don'] for frame in take['frames']] == [frame['don'] for frame in expected[name]], name
        assert [frame['hash'] for frame in take['frames']] == [frame['hash'] for frame in expected[name]], name
    for name in ('ip', 'mainIp'):
        assert result[name]['beforeDrain'] == {
            'output': FRAMES, 'skipped': 0, 'pending': 0, 'processing': 0, 'reorder': 0,
        }, name
    buffered = result['b']['beforeDrain']
    assert buffered['skipped'] == buffered['processing'] == 0, buffered
    assert 0 < buffered['output'] < FRAMES and buffered['output'] + buffered['pending'] == FRAMES, buffered
    assert buffered['reorder'] == buffered['pending'], buffered


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--sha256')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--ffmpeg', default='ffmpeg')
    parser.add_argument('--ffprobe', default='ffprobe')
    args = parser.parse_args()
    with args.exe.open('rb') as executable:
        digest = hashlib.file_digest(executable, 'sha256').hexdigest()
    assert not args.sha256 or args.sha256.lower() == digest, digest
    with tempfile.TemporaryDirectory(prefix='hu-avc-reorder-') as folder:
        cases, reference = input_cases(Path(folder), args.ffmpeg, args.ffprobe)
    result = readback(args.exe, cases, True, program=PROBE)
    report = {'sha256': digest, 'loopbackOnly': True, 'windowsWebView2': True, 'macConnected': False,
              'geometry': [WIDTH, HEIGHT], 'frameCount': FRAMES, 'oracle': reference, 'result': result}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    validate(result, reference)
    for name, take in result.items():
        print(f'{name}: {len(take["frames"])} pixel-identical I420 frames, '
              f'{take["beforeDrain"]["output"]} output and {take["beforeDrain"]["pending"]} pending before drain, '
              f'{len(take["skips"])} skipped')


if __name__ == '__main__':
    main()
