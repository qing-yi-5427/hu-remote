async inputs => {
    const { codecFromAnnexB, DEFAULT_CODEC, nalType, splitAnnexB } = await import('./ard/hp/hevc.js');
    const decode64 = value => Uint8Array.from(atob(value), c => c.charCodeAt(0));
    const preferences = ['no-preference', 'prefer-hardware', 'prefer-software'];
    const assets = {};

    function lengthPrefixed(annex, omitParameterSets) {
        const nals = splitAnnexB(annex).filter(nal => !omitParameterSets || ![32, 33, 34].includes(nalType(nal)));
        const sample = new Uint8Array(nals.reduce((size, nal) => size + 4 + nal.length, 0));
        const view = new DataView(sample.buffer);
        let offset = 0;
        for (const nal of nals) {
            view.setUint32(offset, nal.length);
            offset += 4;
            sample.set(nal, offset);
            offset += nal.length;
        }
        return sample;
    }

    async function chromaComb(frame) {
        if (frame.format !== 'I444') return null;
        const options = { rect: { x: 0, y: 8, width: 16, height: 4 } };
        const bytes = new Uint8Array(frame.allocationSize(options));
        const layout = await frame.copyTo(bytes, options);
        return { format: frame.format, firstChromaRow: layout.slice(1).map(({ offset }) =>
            Array.from(bytes.subarray(offset, offset + options.rect.width))) };
    }

    async function trial(label, config, units) {
        const info = { label, codec: config.codec, requested: config.hardwareAcceleration, supported: null,
            configureReturned: false, frames: 0, formats: [], firstFrameMs: null, elapsedMs: null,
            stripeFramesPerSecond: null, firstGeometry: null, comb: null, completion: null, error: null };
        try { info.supported = (await VideoDecoder.isConfigSupported(config)).supported; }
        catch (error) { info.supportProbeError = error.name; }
        const formats = new Set();
        const dumps = [];
        const began = performance.now();
        let timer;
        const decoder = new VideoDecoder({
            error: error => { info.error ??= error.name; },
            output: frame => {
                if (info.frames++ === 0) {
                    info.firstFrameMs = +(performance.now() - began).toFixed(2);
                    info.firstGeometry = { coded: [frame.codedWidth, frame.codedHeight],
                        display: [frame.displayWidth, frame.displayHeight] };
                    const copy = frame.clone();
                    dumps.push(chromaComb(copy).then(value => { info.comb = value; })
                        .catch(error => { info.copyError = error.name; }).finally(() => copy.close()));
                }
                formats.add(frame.format ?? null);
                frame.close();
            },
        });
        try {
            decoder.configure(config);
            info.configureReturned = true;
            for (const [index, data] of units.entries()) {
                decoder.decode(new EncodedVideoChunk({ data, type: index ? 'delta' : 'key',
                    timestamp: Math.round(index * 1e6 / 60) }));
            }
            await Promise.race([decoder.flush(), new Promise((_, reject) => {
                timer = setTimeout(() => reject(new DOMException('', 'TimeoutError')), 2600);
            })]);
            info.completion = info.frames === units.length ? 'complete' : 'partial';
        } catch (error) {
            info.error ??= error.name;
            info.completion = info.frames ? 'partial' : 'no-output';
        } finally {
            clearTimeout(timer);
            info.elapsedMs = +(performance.now() - began).toFixed(2);
            if (info.frames) info.stripeFramesPerSecond = +(info.frames * 1000 / info.elapsedMs).toFixed(1);
            if (decoder.state !== 'closed') decoder.close();
            await Promise.all(dumps);
        }
        info.formats = [...formats];
        return info;
    }

    for (const [label, asset] of Object.entries(inputs)) {
        const units = asset.units.map(decode64);
        const codec = codecFromAnnexB(units[0]);
        if (!codec || !codec.startsWith('hev1.')) throw Error('Fixture VPS could not name the HEVC profile');
        const hvc1 = 'hvc1.' + codec.slice(5);
        const desc = decode64(asset.description);
        const base = { codedWidth: asset.info.width, codedHeight: asset.info.height, optimizeForLatency: true };
        const layouts = [
            ['hev1 Annex B', { ...base, codec }, units],
            ['hev1 hvcC', { ...base, codec, description: desc }, units.map(au => lengthPrefixed(au, false))],
            ['hvc1 hvcC', { ...base, codec: hvc1, description: desc }, units.map(au => lengthPrefixed(au, true))],
        ];
        const trials = [];
        for (const [layout, config, samples] of layouts) {
            for (const hardwareAcceleration of preferences) {
                trials.push(await trial(layout, { ...config, hardwareAcceleration }, samples));
            }
        }
        assets[label] = { info: asset.info, codec, hvc1, frames: units.length,
            sourceBytes: asset.sourceBytes, sourceSha256: asset.sourceSha256, trials };
    }
    const productDefault = {};
    for (const hardwareAcceleration of preferences) {
        const support = await VideoDecoder.isConfigSupported({ codec: DEFAULT_CODEC, optimizeForLatency: true, hardwareAcceleration });
        productDefault[hardwareAcceleration] = support.supported;
    }
    return { userAgent: navigator.userAgent, productDefaultCodec: DEFAULT_CODEC, productDefault, assets };
}
