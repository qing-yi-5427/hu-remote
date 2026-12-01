"""Compare the packaged HEVC planar shader with Canvas2D in a real WebView2."""

import argparse
import hashlib
import json
from pathlib import Path
import tempfile

from app_executable import app_executable
from hp_replay import workbench


COLOR_TEST = r"""(async () => {
    const source = await (await fetch('./ard/hp/hevc-planar.js')).arrayBuffer();
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', source));
    const { HevcPlanarRenderer } = await import('./ard/hp/hevc-planar.js');
    const { VideoSink } = await import('./ard/hp/video-sink.js');
    const old = [...document.body.childNodes];
    const host = document.createElement('div');
    document.body.replaceChildren(host);
    const width = 64, encodedWidth = 68, height = 31, stride = 8, stripes = 4;
    let timestamp = 0;
    const result = [], fallback = [];
    const full = { primaries: 'smpte432', transfer: 'iec61966-2-1', matrix: 'bt709', fullRange: true };
    const limited = { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false };
    const palette = [[32,128,128],[64,128,128],[126,128,128],[208,128,128],
                     [85,150,100],[120,105,150],[165,150,142],[128,192,64]];
    const animation = () => new Promise(resolve => requestAnimationFrame(resolve));
    const afterPresentation = async () => { await animation(); await animation(); };
    const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

    function canvas() {
        const node = Object.assign(document.createElement('canvas'), { width, height });
        host.append(node);
        return node;
    }

    function frame(which, colorSpace, update = false) {
        const pixels = encodedWidth * stride;
        const bytes = new Uint8Array(new ArrayBuffer(19 + pixels * 3), 19);
        const planes = [0, 1, 2].map(p => bytes.subarray(p * pixels, (p + 1) * pixels));
        for (let y = 0; y < stride; y++) {
            for (let x = 0; x < encodedWidth; x++) {
                const rgb = palette[(Math.floor(x / 8) + which + (y > 3 ? 1 : 0) + (update ? 3 : 0)) % palette.length];
                for (let p = 0; p < 3; p++) planes[p][y * encodedWidth + x] = rgb[p];
            }
        }
        // Distinct values in coded padding, which must never reach the canvas.
        for (const plane of planes) {
            for (let y = 0; y < stride; y++) plane.fill(0, y * encodedWidth + width, (y + 1) * encodedWidth);
            if (which === stripes - 1) plane.fill(0, encodedWidth * (stride - 1));
        }
        return { timestamp: timestamp++, width: encodedWidth, height: stride, colorSpace, planes, bytes };
    }

    function copyPixels(node, space) {
        const read = Object.assign(document.createElement('canvas'), { width, height });
        const context = read.getContext('2d', { colorSpace: space, willReadFrequently: true, alpha: false });
        if (context.getContextAttributes().colorSpace !== space) throw Error('Canvas color space unavailable');
        context.drawImage(node, 0, 0);
        return context.getImageData(0, 0, width, height, { colorSpace: space }).data;
    }

    function compare(a, b, rows = [0, height]) {
        const gaps = [];
        for (let y = rows[0]; y < rows[1]; y++) {
            for (let x = 0; x < width; x++) {
                const i = 4 * (y * width + x);
                for (let c = 0; c < 3; c++) gaps.push(Math.abs(a[i + c] - b[i + c]));
            }
        }
        gaps.sort((a, b) => a - b);
        return { max: gaps.at(-1), p95: gaps[Math.ceil(gaps.length * .95) - 1], different: gaps.filter(Boolean).length };
    }

    try {
        for (const [name, tag, space] of [
            ['appleP3ToP3', full, 'display-p3'], ['appleP3ToSrgb', full, 'srgb'],
        ]) {
            const rg = canvas(), reference = canvas();
            const ctx = reference.getContext('2d', { colorSpace: space, alpha: false });
            const renderer = HevcPlanarRenderer.create(rg, { width, height, stripes, colorSpace: space });
            if (!renderer) throw Error('Unable to initialize packaged shader for ' + name);
            const gl = rg.getContext('webgl2');
            const upload = gl.texSubImage3D.bind(gl);
            const uploadDepths = [];
            gl.texSubImage3D = (...args) => {
                uploadDepths.push(args[7]);
                return upload(...args);
            };
            function drawReference(sample, stripe) {
                const media = new VideoFrame(sample.bytes, { format: 'I444', codedWidth: encodedWidth, codedHeight: stride,
                    timestamp: sample.timestamp, colorSpace: tag });
                try {
                    const top = stripe * stride, length = Math.min(stride, height - top);
                    ctx.drawImage(media, 0, 0, width, length, 0, top, width, length);
                } finally { media.close(); }
            }
            try {
                const first = Array.from({ length: stripes }, (_, stripe) => frame(stripe, tag));
                const pending = frame(0, tag, true);
                const firstTop = renderer.stage(first[0]);
                const pendingTop = renderer.stage(pending);
                const entries = first.map((s, stripe) => ({ stripe, frame: stripe === 0 ? firstTop : renderer.stage(s) }));
                if (!renderer.render(entries, stride)) throw Error('Initial complete draw failed');
                for (const entry of entries) entry.frame.close();
                first.forEach(drawReference);
                await afterPresentation();
                const initial = copyPixels(rg, space);
                const cross = compare(initial, copyPixels(reference, space));
                await delay(150);
                await afterPresentation();
                const staticRead = compare(copyPixels(rg, space), initial);
                if (!renderer.render([{ stripe: 0, frame: pendingTop }], stride)) throw Error('Sparse draw failed');
                pendingTop.close();
                drawReference(pending, 0);
                await afterPresentation();
                const sparse = copyPixels(rg, space);
                const sparseCross = compare(sparse, copyPixels(reference, space));
                const glError = gl.getError();
                result.push({ name, input: tag, output: space, initial: cross, staticRead,
                    sparse: sparseCross, untouched: compare(initial, sparse, [stride,height]),
                    dirty: compare(initial, sparse, [0,stride]), uploadDepths, glError,
                    afterAnimationFrames: true, windowFocused: document.hasFocus(), visible: document.visibilityState });
            } finally { renderer.close(); rg.remove(); reference.remove(); }
        }
        for (const [name, tag] of [
            ['limited709', limited], ['unmarkedRange', {...full, fullRange:undefined}],
            ['hdrPq', {...full, transfer:'pq'}],
        ]) {
            const target = canvas();
            const sink = new VideoSink({ target, width, height, stripes });
            try {
                const prepared = sink._stageHevc(frame(0, tag));
                prepared?.close();
                fallback.push({ name, keptVideoFramePath: prepared === null && sink.stats.renderer === 'Canvas 2D' });
            } finally { sink.close(); target.remove(); }
        }
        return { shaderSha256: [...digest].map(x=>x.toString(16).padStart(2,'0')).join(''), result, fallback };
    } finally { document.body.replaceChildren(...old); }
})()"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--expect-single-upload', action='store_true', help='Require one depth-3 texture upload per staged stripe')
    args = parser.parse_args()
    exe = app_executable(args.exe)
    with exe.open('rb') as binary:
        sha = hashlib.file_digest(binary, 'sha256').hexdigest()
    with tempfile.TemporaryDirectory(prefix='hu-hevc-planar-color-', ignore_cleanup_errors=True) as folder:
        with workbench(exe, Path(folder) / 'profile') as dev:
            data = dev.js(COLOR_TEST, timeout=22)
    data['buildSha256'] = sha
    data['scope'] = 'Packaged WebView2, synthetic I444 planes, loopback, no remote desktop or scanout sampling'
    data['passed'] = all(item['keptVideoFramePath'] for item in data['fallback']) and all(
                         case['visible'] == 'visible' and case['dirty']['max'] > 30 and case['glError'] == 0 and
                         (not args.expect_single_upload or case['uploadDepths'] == [3] * 5) and
                         case['untouched']['max'] == case['staticRead']['max'] == 0 and
                         max(case['initial']['max'], case['sparse']['max']) <= 4 for case in data['result'])
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(data, indent=2) + '\n', encoding='utf-8')
    print(json.dumps({case['name']: (case['initial'], case['sparse']) for case in data['result']}, indent=2))
    print(json.dumps({item['name']: item['keptVideoFramePath'] for item in data['fallback']}, indent=2))
    return 0 if data['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
