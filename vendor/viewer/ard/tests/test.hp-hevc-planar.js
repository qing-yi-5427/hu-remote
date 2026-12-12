import { deepStrictEqual, strictEqual, ok } from 'node:assert';
import { it } from 'node:test';
import { HevcPlanarRenderer, planarHevcColor } from '../hp/hevc-planar.js';

const P3 = { primaries: 'smpte432', transfer: 'iec61966-2-1', matrix: 'bt709', fullRange: true };
const LIMITED = { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false };

function rgbBeforeTransfer(transform, bytes) {
    return [0, 1, 2].map(row => transform.yuv[row] * (bytes[0] / 255 - transform.offset[0]) +
        transform.yuv[row + 3] * (bytes[1] / 255 - transform.offset[1]) +
        transform.yuv[row + 6] * (bytes[2] / 255 - transform.offset[2]));
}

it('maps the verified full-range P3 profile and defers other tags to VideoFrame', () => {
    const native = planarHevcColor(P3, 'display-p3');
    strictEqual(native.convertGamut, false);
    deepStrictEqual(rgbBeforeTransfer(native, [128, 192, 64]).map(rgb => Math.round(rgb * 255)), [27, 146, 247]);
    const converted = planarHevcColor(P3, 'srgb');
    strictEqual(converted.convertGamut, true);
    ok(converted.gamut[0] > 1 && converted.gamut[3] < 0);
    for (const c of [null, LIMITED, { ...P3, fullRange: false }, { ...P3, fullRange: undefined },
                     { ...P3, matrix: 'bt2020-ncl' }, { ...P3, transfer: 'pq' }]) {
        strictEqual(planarHevcColor(c, 'srgb'), null);
    }
});

function graphics(maxLayers = 256) {
    const uploads = [], commits = [], textures = [], calls = [];
    let activeUnit, layerMap, rowLength = 0;
    const gl = {
        MAX_TEXTURE_SIZE: 1, MAX_ARRAY_TEXTURE_LAYERS: 2, TEXTURE0: 30, TEXTURE_2D_ARRAY: 31,
        NO_ERROR: 0, UNPACK_ROW_LENGTH: 3, UNPACK_ALIGNMENT: 4,
        drawingBufferColorSpace: 'srgb',
        getParameter(which) { return which === this.MAX_TEXTURE_SIZE ? 8192 : maxLayers; },
        getError() { calls.push('getError'); return 0; },
        createProgram: () => ({}), createShader: () => ({}), createTexture: () => ({}),
        shaderSource() {}, compileShader() {}, getShaderParameter: () => true, attachShader() {}, deleteShader() {},
        linkProgram() {}, getProgramParameter: () => true, deleteProgram() {}, deleteTexture() {},
        viewport() {}, disable() {}, useProgram() {}, texParameteri() {}, bindTexture() {},
        activeTexture(unit) { activeUnit = unit - this.TEXTURE0; },
        getUniformLocation: (_program, name) => name,
        uniform1i() {}, uniform3fv() {}, uniformMatrix3fv() {},
        uniform1iv(name, value) { if (name === 'layer[0]') layerMap = [...value]; },
        texStorage3D(_target, _levels, _format, width, height, count) { textures.push([width, height, count]); },
        pixelStorei(field, value) { if (field === this.UNPACK_ROW_LENGTH) rowLength = value; },
        texSubImage3D(_target, _level, _x, _y, layer, width, height, depth, _format, _type, bytes) {
            const pitch = rowLength || width;
            const rows = Array.from({ length: depth * height }, (_, i) => [...bytes.subarray(i * pitch, i * pitch + width)]);
            uploads.push({ unit: activeUnit, layer, width, height, depth, rowLength, bytes, rows });
        },
        drawArrays() { commits.push(layerMap); },
    };
    const canvas = {
        getContext(kind, options) { calls.push([kind, options.preserveDrawingBuffer]); return gl; },
        addEventListener() {}, removeEventListener() {},
    };
    return { canvas, uploads, commits, textures, calls };
}

function raw(timestamp, luma, { width = 4, height = 2, stride = width, colorSpace = P3, contiguous = true } = {}) {
    const pitch = stride * height;
    const byteOffset = 19; // A shared slot or WS message does not need to start at byte zero.
    const packed = new Uint8Array(byteOffset + 3 * pitch + 13);
    const planes = [luma, 109, 147].map((value, i) => {
        const start = byteOffset + i * pitch;
        const plane = contiguous ? packed.subarray(start, start + pitch) : new Uint8Array(pitch);
        return plane.fill(value);
    });
    return { timestamp, width, height, colorSpace, strides: [stride, stride, stride],
        planes };
}

it('isolates interleaved captures and keeps unchanged tiles resident across sparse commits', () => {
    const { canvas, uploads, commits, textures, calls } = graphics();
    const renderer = HevcPlanarRenderer.create(canvas, { width: 4, height: 7 });
    ok(renderer);
    deepStrictEqual(calls, [['webgl2', true], 'getError']);
    deepStrictEqual(textures, [[4, 7, 72]]);
    try {
        const firstTop = renderer.stage(raw(1, 60));
        const newerTop = renderer.stage(raw(5, 180));
        const firstLower = [renderer.stage(raw(2, 80)), renderer.stage(raw(3, 100)),
            renderer.stage(raw(4, 120, { height: 1 }))];
        strictEqual(commits.length, 0);
        strictEqual(renderer.render([{ stripe: 0, frame: firstTop }, ...firstLower.map((frame, i) => ({ stripe: i + 1, frame }))], 2), true);
        deepStrictEqual(commits, [[0, 2, 3, 4]]);
        for (const frame of [firstTop, ...firstLower]) frame.close();
        strictEqual(renderer.render([{ stripe: 0, frame: newerTop }], 2), true);
        newerTop.close();
        deepStrictEqual(commits, [[0, 2, 3, 4], [1, 2, 3, 4]]);
        deepStrictEqual(uploads.map(({ unit, layer, depth, rowLength }) => [unit, layer, depth, rowLength]),
                        [[0, 0, 3, 0], [0, 3, 3, 0], [0, 6, 3, 0], [0, 9, 3, 0], [0, 12, 3, 0]]);
        const duplicateClose = renderer.stage(raw(6, 200));
        duplicateClose.close();
        duplicateClose.close();
        strictEqual(renderer.render([{ stripe: 1, frame: duplicateClose }], 2), false);
        strictEqual(commits.length, 2);
        deepStrictEqual(calls, [['webgl2', true], 'getError']);
    } finally { renderer.close(); }
});

it('honors pitch and limits output to the negotiated width and visible bottom', () => {
    const { canvas, uploads, commits } = graphics();
    const renderer = HevcPlanarRenderer.create(canvas, { width: 4, height: 7, colorSpace: 'display-p3' });
    try {
        const source = raw(1, 90, { width: 6, height: 2, stride: 8 });
        for (const plane of source.planes) {
            plane.fill(0, 4, 8);
            plane[8]++;
            plane.fill(0, 12, 16);
        }
        source.planes[2] = source.planes[2].subarray(0, 14); // Optional padding at the very end.
        const tail = renderer.stage(source);
        deepStrictEqual(tail.visibleRect, { x: 0, y: 0, width: 6, height: 2 });
        strictEqual(uploads.length, 1);
        const [{ bytes, width, height, rowLength, rows }] = uploads;
        strictEqual(bytes.buffer, source.planes[0].buffer, 'the upload must reuse the decoder buffer');
        strictEqual(bytes.byteOffset, source.planes[0].byteOffset);
        strictEqual(bytes.byteLength, 46);
        deepStrictEqual([width, height, rowLength], [4, 2, 8]);
        deepStrictEqual(rows, [[90, 90, 90, 90], [91, 90, 90, 90], [109, 109, 109, 109], [110, 109, 109, 109],
                              [147, 147, 147, 147], [148, 147, 147, 147]]);
        strictEqual(renderer.render([{ stripe: 3, frame: tail }], 2), true);
        deepStrictEqual(commits, [[-1, -1, -1, 0]]);
        tail.close();
        const broken = raw(2, 80);
        broken.planes[0] = Uint8Array.of(1);
        strictEqual(renderer.stage(broken), null);
        strictEqual(renderer.stage(raw(3, 100, { colorSpace: { ...P3, matrix: 'rgb' } })), null);
        strictEqual(renderer.stage(raw(4, 100, { colorSpace: LIMITED })), null);
        strictEqual(uploads.length, 1);
        const next = renderer.stage(raw(5, 100));
        strictEqual(uploads[1].rowLength, 0);
        next.close();
    } finally { renderer.close(); }
});

it('uploads separated planes and different pitches to the same consecutive texture layers', () => {
    const { canvas, uploads } = graphics();
    const renderer = HevcPlanarRenderer.create(canvas, { width: 4, height: 7 });
    try {
        const picture = raw(1, 90, { contiguous: false });
        picture.strides = [4, 5, 6];
        picture.planes[1] = Uint8Array.from([9, 8, 7, 6, 0, 1, 2, 3, 4]);
        picture.planes[2] = Uint8Array.from([1, 2, 3, 4, 0, 0, 9, 8, 7, 6]);
        const staged = renderer.stage(picture);
        ok(staged);
        deepStrictEqual(uploads.map(({ layer, depth, rowLength }) => [layer, depth, rowLength]),
                        [[0, 1, 0], [1, 1, 5], [2, 1, 6]]);
        deepStrictEqual(uploads[1].rows, [[9, 8, 7, 6], [1, 2, 3, 4]]);
        deepStrictEqual(uploads[2].rows, [[1, 2, 3, 4], [9, 8, 7, 6]]);
        staged.close();
    } finally { renderer.close(); }
});

it('releases unused staging layers and returns null when the layer budget is exhausted', () => {
    const { canvas, textures } = graphics(25);
    const renderer = HevcPlanarRenderer.create(canvas, { width: 4, height: 7 });
    deepStrictEqual(textures, [[4, 7, 24]]);
    try {
        const frames = Array.from({ length: 8 }, (_, i) => renderer.stage(raw(i, 10)));
        ok(frames.every(Boolean));
        strictEqual(renderer.stage(raw(9, 10)), null);
        frames[0].close();
        ok(renderer.stage(raw(10, 10)));
    } finally { renderer.close(); }
    strictEqual(renderer.stage(raw(11, 10)), null);
});

it('rejects a texture budget too small for two captures', () => {
    strictEqual(HevcPlanarRenderer.create(graphics(23).canvas, { width: 4, height: 7 }), null);
    strictEqual(HevcPlanarRenderer.create(graphics().canvas, { width: 8192, height: 8192 }), null);
    const { canvas, textures } = graphics();
    const renderer = HevcPlanarRenderer.create(canvas, { width: 3840, height: 2160 });
    try {
        deepStrictEqual(textures, [[3840, 576, 60]]);
    } finally { renderer.close(); }
});
