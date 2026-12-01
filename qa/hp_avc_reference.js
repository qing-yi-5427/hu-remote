// Run only in hp_decoder_match's audited synthetic Mac window. Retain coded
// pictures in memory until the independent Windows decoder has finished.
async args => {
    const headers = await (__HEADERS__)(args);
    const { config, chunks, media, verifyMarker, sourceIsVisible } = args;
    if (headers.pictures.length !== chunks.length || headers.pictures.some(p => p.kind === 'B'))
        throw Error('Reference comparison needs low-delay AVC pictures');
    const { width, stride, height } = media;
    const metadata = new Map(chunks.map(c => [c.timestamp, c]));
    const observed = new Map();
    const copies = [];
    let failure;
    async function sample(frame) {
        const c = metadata.get(frame.timestamp);
        try {
            const rows = Math.min(stride, height - c.stripe * stride);
            if (!['NV12', 'I420'].includes(frame.format) || frame.displayWidth !== width ||
                frame.visibleRect.x || frame.visibleRect.y || frame.displayHeight !== stride ||
                (c.stripe === 0 && !verifyMarker(frame))) return;
            const bytes = new Uint8Array(frame.allocationSize());
            const layout = await frame.copyTo(bytes);
            const pixel = (x, y) => {
                const at = (k, u, v) => bytes[layout[k].offset + v * layout[k].stride + u];
                const u = x >> 1, v = y >> 1, nv = frame.format === 'NV12';
                return [at(0, x, y), at(1, nv ? 2 * u : u, v), nv ? at(1, 2 * u + 1, v) : at(2, u, v)];
            };
            for (const y of [60, Math.floor(rows / 2), rows - 18]) {
                let code = 0;
                for (let bit = 0; bit < 12; bit++)
                    if (pixel(width - 216 + bit * 16 + 7, y)[0] > 147) code |= 1 << bit;
                let value = 0;
                for (; code; code >>= 1) value ^= code;
                if (value !== c.stripe * stride + y) return;
            }
            // Only four predetermined plain fixture swatches, on each face.
            const samples = [0, rows - 1].flatMap(y => [0, 1, 2, 3].map(i =>
                pixel(width - 609 + 62 * i, y)));
            observed.set(c.timestamp, samples);
        } finally { frame.close(); }
    }
    const decoder = new VideoDecoder({ output: f => copies.push(sample(f)), error: e => { failure = e; } });
    try {
        decoder.configure(config);
        for (const c of chunks) decoder.decode(new EncodedVideoChunk(c));
        await decoder.flush();
        await Promise.all(copies);
    } finally {
        if (decoder.state !== 'closed') decoder.close();
    }
    if (failure || !observed.size || !sourceIsVisible()) throw Error('No independently marked fixture output');
    return { state: 'compared', media, pictures: headers.pictures.map(p => ({
        ...p, samples: observed.get(p.don) ?? null,
    })), encoded: chunks.map(c => c.data.toBase64()) };
}
