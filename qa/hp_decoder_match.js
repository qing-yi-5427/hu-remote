async ({ config, chunks, media, verifyMarker, sourceIsVisible }) => {
    const nativeYuv = __NATIVE_YUV__;
    const { width, height, stride, stripes } = media;
    const groups = new Map();
    for (const chunk of chunks) {
        if (!groups.has(chunk.captureId)) groups.set(chunk.captureId, new Map());
        const group = groups.get(chunk.captureId);
        // A duplicate stripe leaves the capture ambiguous.
        group.set(chunk.stripe, group.has(chunk.stripe) ? null : chunk.timestamp);
    }
    const complete = [...groups].filter(([, group]) =>
        group.size === stripes && Array.from({ length: stripes }, (_, i) => group.get(i)).every(Number.isSafeInteger));
    if (!complete.length) return { state: 'no-complete-input-capture', chunkCount: chunks.length };
    const wanted = new Map();
    const candidates = complete.slice(0, 5);
    for (const [, group] of candidates) {
        for (const [stripe, timestamp] of group) wanted.set(timestamp, stripe);
    }
    const paths = ['prefer-hardware', 'prefer-software', 'OpenH264'];
    const reports = {};
    const columns = Object.entries(nativeYuv.columns(width));
    const x = Math.min(...columns.map(([, col]) => col));
    const span = Math.max(...columns.map(([, col]) => col)) - x + 1;

    function fixtureRejection(frame, rows, stripe, context) {
        if (frame.displayWidth !== width || frame.displayHeight < rows || rows < 80) {
            return { reason: 'decode-dimensions', display: [frame.displayWidth, frame.displayHeight],
                coded: [frame.codedWidth, frame.codedHeight], expected: [width, rows] };
        }
        // The rail is rendered by the disposable fixture. Interior row identities
        // avoid the menu bar and are checked anew for each candidate output.
        const grayThreshold = 147 * 3;
        let matchingStripes = Array.from({ length: stripes }, (_, index) => index);
        for (const y of [60, Math.floor(rows / 2), rows - 18]) {
            context.drawImage(frame, width - 216, y, 192, 1, 0, 0, 192, 1);
            const pixels = context.getImageData(0, 0, 192, 1).data;
            let code = 0, value = 0;
            for (let bit = 0; bit < 12; bit++) {
                const p = (bit * 16 + 7) * 4;
                if (pixels[p] + pixels[p + 1] + pixels[p + 2] > grayThreshold) code |= 1 << bit;
            }
            for (; code; code >>= 1) value ^= code;
            matchingStripes = matchingStripes.filter(candidate => value === candidate * stride + y);
        }
        const alignedStripe = matchingStripes[0] ?? null;
        if (alignedStripe !== stripe) return { reason: 'row-encoding', alignedStripe };
        if (stripe === 0 && verifyMarker && !verifyMarker(frame)) return { reason: 'marker', alignedStripe };
        return null;
    }

    function rgbFaces(frame, rows, stripe, context) {
        const sides = {};
        for (const [face, y] of [['top', 0], ['bottom', rows - 1]]) {
            if ((face === 'top' && stripe === 0) || (face === 'bottom' && stripe === stripes - 1)) continue;
            context.drawImage(frame, x, y, span, 1, 0, 0, span, 1);
            const pixels = context.getImageData(0, 0, span, 1).data;
            sides[face] = Object.fromEntries(columns.map(([label, col]) => {
                const at = (col - x) * 4;
                return [label, Array.from(pixels.subarray(at, at + 3))];
            }));
        }
        return sides;
    }

    function diagnosticsFor(path) {
        return reports[path] = { available: false, outputPictures: 0,
            skippedPictures: 0, formats: [], railRejected: 0, rejections: [], nativeUnavailable: {}, error: null };
    }

    async function replay(path) {
        const diagnostics = diagnosticsFor(path);
        const frames = new Map();
        const scratch = Object.assign(document.createElement('canvas'), { width: Math.max(192, span), height: 1 });
        const context = scratch.getContext('2d', { willReadFrequently: true, colorSpace: 'srgb' });
        const copies = [];
        const formats = new Set();
        const copying = new Set();
        const output = frame => {
            diagnostics.outputPictures++;
            formats.add(frame.format ?? 'unavailable');
            const stripe = wanted.get(frame.timestamp);
            if (stripe === undefined || frames.has(frame.timestamp)) {
                frame.close();
                return;
            }
            const start = stripe * stride, rows = Math.min(stride, height - start);
            let rgb, rejection;
            try {
                rejection = fixtureRejection(frame, rows, stripe, context);
                if (!rejection) rgb = rgbFaces(frame, rows, stripe, context);
            } catch (error) {
                diagnostics.error ??= error.name;
                rejection = { reason: 'fixture-read-failed' };
            }
            if (!rgb) {
                diagnostics.railRejected++;
                if (diagnostics.rejections.length < 16) {
                    diagnostics.rejections.push({ timestamp: frame.timestamp, expectedStripe: stripe, ...rejection });
                }
                frame.close();
                return;
            }
            const record = {};
            frames.set(frame.timestamp, record);
            copying.add(frame);
            copies.push(nativeYuv.sample(frame, width, start, rows).then(raw => {
                if (raw.state === 'measured') {
                    // Compare only interior seam faces, away from OS overlays.
                    if (stripe === 0) delete raw.bands.top;
                    if (stripe === stripes - 1) delete raw.bands.bottom;
                    record.raw = { ...raw, rgb };
                } else {
                    const counts = diagnostics.nativeUnavailable;
                    counts[raw.reason] = (counts[raw.reason] ?? 0) + 1;
                }
            }).finally(() => {
                copying.delete(frame);
                frame.close();
            }));
        };
        let timer;
        const limited = async promise => {
            try {
                await Promise.race([promise, new Promise((_, reject) => {
                    timer = setTimeout(() => reject(new DOMException('', 'TimeoutError')), 4000);
                })]);
            } finally { clearTimeout(timer); }
        };
        let decoder;
        try {
            if (path === 'OpenH264') {
                // NativeAvc sends AVC only to the running program's local bridge.
                if (location.protocol !== 'http:' || location.hostname !== '127.0.0.1' || !window.ipc) {
                    diagnostics.error = 'LocalBridgeUnavailable';
                    return frames;
                }
                const { NativeAvc } = await import('./ard/hp/native-avc.js');
                decoder = new NativeAvc(output, () => { diagnostics.skippedPictures++; }, () => {
                    diagnostics.error ??= 'NativeDecoderRejected';
                });
                diagnostics.available = true;
                for (const { timestamp, data } of chunks) decoder.submit({ don: timestamp, data });
                await limited(decoder.drain());
            } else {
                const result = await VideoDecoder.isConfigSupported({ ...config, hardwareAcceleration: path });
                diagnostics.available = result.supported;
                if (!result.supported) return frames;
                decoder = new VideoDecoder({ output, error: error => { diagnostics.error = error.name; } });
                decoder.configure(result.config);
                for (const chunk of chunks) decoder.decode(new EncodedVideoChunk(chunk));
                await limited(decoder.flush());
            }
        } catch (error) {
            diagnostics.error ??= error.name;
        } finally {
            if (decoder && decoder.state !== 'closed') decoder.close();
            try { await limited(Promise.all(copies)); }
            catch (error) { diagnostics.error ??= error.name; }
            finally { for (const frame of copying) frame.close(); }
        }
        diagnostics.formats = [...formats];
        return frames;
    }

    const decoded = new Map();
    for (const path of paths.slice(0, 2)) decoded.set(path, await replay(path));
    const verifiedCapture = [...decoded.values()].some(frames => candidates.some(([, group]) =>
        [...group.values()].every(timestamp => frames.get(timestamp)?.raw)));
    if (verifiedCapture && (!sourceIsVisible || sourceIsVisible())) {
        decoded.set(paths[2], await replay(paths[2]));
    } else {
        diagnosticsFor(paths[2]).error = 'NoVerifiedFixtureCapture';
        decoded.set(paths[2], new Map());
    }
    const delta = (from, to) => to.map((value, i) => value - from[i]);
    const equal = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    const comparable = (before, after) => equal(before.colorSpace, after.colorSpace);
    const colorLabels = columns.map(([label]) => label);
    const samples = (frame, face, label) => frame.bands[face].samples[label];
    const measureFace = (a, b) => {
        const maximum = [0, 0, 0];
        for (let row = 0; row < a.length; row++) {
            delta(a[row], b[row]).forEach((v, i) => { maximum[i] = Math.max(maximum[i], Math.abs(v)); });
        }
        return maximum;
    };
    function comparePair(left, right) {
        const captures = [];
        for (const [captureId, group] of candidates) {
            const dons = Array.from({ length: stripes }, (_, stripe) => group.get(stripe));
            const a = dons.map(don => left.get(don)?.raw);
            const b = dons.map(don => right.get(don)?.raw);
            if (a.some(raw => !raw) || b.some(raw => !raw)) continue;
            const edges = [];
            for (let lower = 1; lower < stripes; lower++) {
                const upper = lower - 1;
                const row = a[lower].bands.top.copiedSourceRows[0];
                const aligned = [a, b].every(f => f[upper].bands.bottom.copiedSourceRows[1] + 1 === row &&
                    f[lower].bands.top.copiedSourceRows[0] === row && comparable(f[upper], f[lower]));
                if (!aligned) continue;
                const swatches = {};
                for (const label of colorLabels) {
                    const aBefore = samples(a[upper], 'bottom', label), aAfter = samples(a[lower], 'top', label);
                    const bBefore = samples(b[upper], 'bottom', label), bAfter = samples(b[lower], 'top', label);
                    const aEdge = delta(aBefore.at(-1), aAfter[0]), bEdge = delta(bBefore.at(-1), bAfter[0]);
                    const aRgb = delta(a[upper].rgb.bottom[label], a[lower].rgb.top[label]);
                    const bRgb = delta(b[upper].rgb.bottom[label], b[lower].rgb.top[label]);
                    swatches[label] = { firstDelta: aEdge, secondDelta: bEdge, secondMinusFirstDelta: delta(aEdge, bEdge),
                        canvasSrgb: { firstDelta: aRgb, secondDelta: bRgb, secondMinusFirstDelta: delta(aRgb, bRgb) },
                        maxSampleDifferenceBefore: measureFace(aBefore, bBefore),
                        maxSampleDifferenceAfter: measureFace(aAfter, bAfter) };
                }
                edges.push({ row, stripes: [upper, lower], comparableColorTags: comparable(a[upper], b[upper]), swatches });
            }
            if (edges.length !== stripes - 1) continue;
            const meta = ({ state, bands, rgb, bottomMinusTopYCbCr, ...rest }) => rest;
            captures.push({ captureId, dons, first: a.map(meta), second: b.map(meta), edges });
        }
        return captures;
    }
    const comparisons = [[paths[0], paths[1]], [paths[0], paths[2]], [paths[1], paths[2]]]
        .map(pair => ({ paths: pair, captures: comparePair(...pair.map(path => decoded.get(path))) }));
    return { state: comparisons.some(({ captures }) => captures.length) ? 'compared' : 'no-comparable-native-capture',
        codec: config.codec, media, completeInputCaptures: complete.map(([id]) => id), chunkCount: chunks.length,
        units: '[Y, Cb, Cr] 8-bit native sample codes', decoders: reports, comparisons };
}
