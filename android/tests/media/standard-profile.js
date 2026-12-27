// Debug APK only. Time synchronous WebView submissions of the fixture's
// single moving tile. SurfaceFlinger measures presentation independently.
export function profile(rfb, variant, now = () => performance.now()) {
    const raw = rfb?._decoders?.[0], display = rfb?._display;
    const eligible = () => rfb?._rfbConnectionState === 'connected' &&
        rfb._rfbAppleARD && rfb._ardEncryptionEnabled && !rfb._ardRequireVirtual &&
        !rfb._ardHp && !rfb._ardHpAllowed && !rfb._ardHpCompact && !window.Hu?.nativeRaw &&
        rfb._fbWidth === 960 && rfb._fbHeight === 600 && rfb._fbDepth === 24;
    if (!['A', 'B'].includes(variant) || !eligible() ||
        typeof raw?.blitComplete !== 'function' || typeof display?.blitCompleteRaw !== 'function') {
        throw Error('Expected encrypted standard WebView fixture');
    }
    const restore = [];
    function replace(obj, key, value) {
        const own = Object.hasOwn(obj, key), original = obj[key];
        obj[key] = value;
        restore.push(() => {
            if (obj[key] !== value) return;
            if (own) obj[key] = original;
            else delete obj[key];
        });
    }
    function cleanup() {
        rfb.removeEventListener('disconnect', cleanup);
        while (restore.length) restore.pop()();
    }
    // Apply the variant before warmup. Both paths keep the same stripe size.
    if (variant === 'A') replace(raw, 'blitComplete', null);
    const timings = {beforeDecode:[], decode:[], blit:[], flip:[], submit:[], updateGap:[]};
    let begin, tile, ready, previous, direct = 0, overflow = false;
    const decode = raw.decodeRect, flip = display.flip;
    replace(raw, 'decodeRect', function (...args) {
        // Fragments returning false must not start a timer that includes
        // waiting for more bytes. Time just the invocation doing the work.
        // The fixed fixture uses the centre of this same 3 x 3 grid.
        const [x,y,w,h] = args;
        if (begin === undefined || rfb._FBU.totalRects !== 1 || w !== 256 || h !== 192 ||
            (x !== 32 && x !== 352 && x !== 672) || (y !== 4 && y !== 204 && y !== 404) ||
            display.pending()) {
            return decode.apply(this, args);
        }
        tile = {start:now()};
        try {
            const done = decode.apply(this, args);
            if (done && tile.written !== undefined) ready = tile;
            return done;
        } finally {
            tile = undefined;
        }
    });
    for (const name of ['blitImage', 'blitCompleteRaw']) {
        const write = display[name];
        replace(display, name, function (...args) {
            if (!tile) return write.apply(this, args);
            tile.writing = now();
            const result = write.apply(this, args);
            tile.written = now();
            tile.direct = name === 'blitCompleteRaw' && result === true;
            return result;
        });
    }
    replace(display, 'flip', function (...args) {
        if (!ready) return flip.apply(this, args);
        const {start, writing, written, direct:front} = ready;
        ready = undefined;
        const flipping = now();
        const result = flip.apply(this, args);
        const end = now();
        if (timings.submit.length >= 10000) {
            overflow = true;
            return result;
        }
        if (previous !== undefined) {
            timings.beforeDecode.push(start - previous);
            timings.updateGap.push(end - previous);
        }
        timings.decode.push(writing - start);
        timings.blit.push(written - writing);
        timings.flip.push(end - flipping);
        timings.submit.push(end - start);
        if (front) direct++;
        previous = end;
        return result;
    });
    rfb.addEventListener('disconnect', cleanup);
    return {
        start() {
            if (!restore.length || begin !== undefined || !eligible()) throw Error('Invalid warmup');
            begin = now();
            return true;
        },
        stop() {
            const valid = restore.length && begin !== undefined && eligible();
            cleanup();
            if (!valid) throw Error('Invalid sample');
            const report = {variant, ms:now() - begin, direct, overflow, frames:timings.submit.length};
            for (const [key, values] of Object.entries(timings)) {
                values.sort((a,b) => a - b);
                const rank = p => values[Math.ceil(values.length * p / 100) - 1] ?? null;
                report[key] = {n:values.length, p50:rank(50), p95:rank(95), p99:rank(99),
                    max:rank(100), ge25:values.filter(v => v >= 25).length,
                    over50:values.filter(v => v > 50).length};
            }
            return report;
        },
    };
}
