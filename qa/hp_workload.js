(async () => {
    const { default: UI } = await import('./noVNC/app/ui.js');
    const rfb = UI.rfb;
    const session = rfb?._ardHp;
    const source = document.querySelector('canvas.noVNC_ard_hp_overlay');
    if (!source || !session?.video || getComputedStyle(source).visibility !== 'visible') {
        return { state: 'no-active-high-performance-overlay' };
    }
    const resolution = [source.width, source.height];
    const box = source.getBoundingClientRect();
    const viewport = { css: [box.width, box.height], devicePixelRatio };
    const media = () => ({
        codec: session.video.codec,
        stripes: session.video.stripes,
        counts: structuredClone(session.stats),
        decoder: structuredClone(session._sink?.stats ?? {}),
        stripeHeight: session._sink?._stripeHeight,
        nativeSrtp: !!session._nativeMedia,
        assemblerPacketsPerStripe: window.packetsPerStripe?.slice(),
        decoderFramesPerStripe: window.decodedPerStripe?.slice(),
        selectedDisplay: rfb._ardSelectedDisplay,
        displays: rfb._ardDisplays?.map(({id, x, y, w, h, scale, main}) => ({id, x, y, w, h, scale, main})),
    });
    const preview = document.createElement('canvas');
    preview.width = Math.ceil(source.width / 8);
    preview.height = Math.ceil(source.height / 8);
    const small = preview.getContext('2d', { willReadFrequently: true });
    small.imageSmoothingEnabled = false;
    small.drawImage(source, 0, 0, preview.width, preview.height);
    const { data } = small.getImageData(0, 0, preview.width, preview.height);
    const pixel = (x, y) => Array.from(data.subarray(4 * (y * preview.width + x), 4 * (y * preview.width + x) + 3));
    const pink = ([r,g,b]) => r > 185 && b > 100 && r - g > 70 && b - g > 48;
    const xLast = preview.width - 2, yLast = preview.height - 2;
    const rowMatches = [];
    let location = null;
    let longest = 0;
    for (let y = 0; y < preview.height; y++) {
        let runStart = null;
        let matches = 0;
        for (let x = 0; x <= preview.width; x++) {
            if (x < preview.width && pink(pixel(x, y))) {
                runStart ??= x;
                matches++;
            }
            else if (runStart !== null) {
                if (x - runStart > longest) {
                    longest = x - runStart;
                    location = [runStart * 8, y * 8];
                }
                runStart = null;
            }
        }
        rowMatches.push([y * 8, Math.round(matches / preview.width * 100)]);
    }
    const diagnostics = () => ({
        firstGuardRowsMatchPercent: rowMatches.slice(0, 10),
        strongestGuardRowsMatchPercent: rowMatches.sort((a,b) => b[1] - a[1]).slice(0, 6),
        cornerRgb: [[1,1], [xLast,1], [1,yLast], [xLast,yLast]].map(([x,y]) => pixel(x, y)),
        longestGuardRun: longest * 8,
    });
    const requiredWidth = 375;
    if (window.arpHpAppKit && (longest * 8 < source.width * .9 || location[0] > 24 || location[1] > 40)) {
        return { state: 'full-width-fixture-not-detected', resolution, viewport, media: media(), ...diagnostics() };
    }
    if (!location || longest * 8 < requiredWidth || location[0] + requiredWidth > source.width || location[1] + 285 >= source.height) {
        return { state: 'fixture-not-detected', resolution, viewport, media: media(), ...diagnostics() };
    }
    const stimulus = window.arpHpAppKit ? { left: 0, top: 0, width: source.width }
                                      : { left: location[0], top: location[1], width: longest * 8 };
    if (window.arpHpOnlyLocate) return { state: 'fixture-located', resolution, viewport, stimulus, media: media() };

    const { left, top } = stimulus;
    const measureEncodedRows = () => {
        if (!window.arpHpAppKit) return undefined;
        const rail = document.createElement('canvas');
        const locations = [64, 100, 530, 535, 538, 539, 540, 541, 542, 543, 544, 545, 549, 1078, 1079, 1080, 1083, 1087, 1088, 1089, 1619, 1620, 1624, 1631, 1632, 1633, 2158, 2159];
        rail.width = 192;
        rail.height = locations.length;
        const context = rail.getContext('2d', { willReadFrequently: true });
        for (let i = 0; i < locations.length; i++) {
            context.drawImage(source, source.width - 216, locations[i], 192, 1, 0, i, 192, 1);
        }
        const { data } = context.getImageData(0, 0, 192, locations.length);
        return locations.map((line, i) => {
            let gray = 0;
            for (let bit = 0; bit < 12; bit++) {
                const offset = (i * 192 + bit * 16 + 7) * 4;
                if (data[offset] + data[offset + 1] + data[offset + 2] > 440) gray |= 1 << bit;
            }
            let decoded = 0;
            for (; gray > 0; gray >>= 1) decoded ^= gray;
            return [line, decoded];
        });
    };
    const clarityCanvas = document.createElement('canvas');
    clarityCanvas.width = 524;
    clarityCanvas.height = 1;
    const clarity = clarityCanvas.getContext('2d', { willReadFrequently: true });
    clarity.drawImage(source, left, top + 106, clarityCanvas.width, 1, 0, 0, clarityCanvas.width, 1);
    const contrastData = clarity.getImageData(0, 0, clarityCanvas.width, 1).data;
    const contrast = [0, 1, 2, 3].map(band => {
        const luma = [];
        for (let slot = 50 + band * 128; slot < 114 + band * 128; slot++) {
            const i = slot * 4;
            luma.push((contrastData[i] + contrastData[i + 1] + contrastData[i + 2]) / 3);
        }
        luma.sort((a,b) => a-b);
        return Math.round(luma[57] - luma[6]);
    });
    const strip = document.createElement('canvas');
    strip.width = requiredWidth;
    const regions = window.arpHpAppKit ? 4 : 1;
    strip.height = 2 * regions;
    const read = strip.getContext('2d', { willReadFrequently: true });
    const readState = () => {
        const stride = session._sink?._stripeHeight ?? 540;
        for (let region = 0; region < regions; region++) {
            read.drawImage(source, left, top + 246 + region * stride, requiredWidth, 1, 0, 2 * region, requiredWidth, 1);
            read.drawImage(source, left, top + 284 + region * stride, requiredWidth, 1, 0, 2 * region + 1, requiredWidth, 1);
        }
        const { data } = read.getImageData(0, 0, requiredWidth, 2 * regions);
        const value = offset => {
            let number = 0;
            for (let bit = 0; bit < 16; bit++) {
                const at = (offset + 40 + bit * 21) * 4;
                if (data[at] + data[at + 1] + data[at + 2] > 440) number |= 1 << bit;
            }
            return number;
        };
        return Array.from({ length: regions }, (_, region) => [value(2 * region * requiredWidth), value((2 * region + 1) * requiredWidth)]);
    };
    const samples = Array.from({length: regions}, () => []);
    const fullMatches = [];
    const previous = Array(regions).fill(0);
    let lastFullMatch = 0, polls = 0;
    const milliseconds = window.arpHpBenchMs ?? 15000;
    const sourceTick = window.arpHpInitialTick ?? 0;
    const initial = media();
    const start = performance.now();
    window.arpHpSnapshot = () => ({
        elapsedMs: Math.round(performance.now() - start),
        streaming: session === UI.rfb?._ardHp && session.state === 'streaming',
        encrypted: !!UI.rfb?._ardEncryptionEnabled,
        sessionState: session.state,
        failure: session.failure ?? null,
        pictureAgeMs: session._lastPictureAt == null ? null : Math.round(performance.now() - session._lastPictureAt),
        mediaAgeMs: session._lastMediaAt == null ? null : Math.round(performance.now() - session._lastMediaAt),
        ...media(),
    });
    window.arpCaptureRtp?.();
    while (performance.now() - start < milliseconds + 1000 && UI.rfb === rfb && session === rfb._ardHp) {
        const states = readState();
        const elapsed = Math.round((performance.now() - start) * 10) / 10;
        polls++;
        if (elapsed >= 1000) {
            for (let region = 0; region < regions; region++) {
                const [tick, drawn] = states[region];
                if (drawn > previous[region] && tick >= drawn && tick - drawn < 1200 && tick <= sourceTick + milliseconds * .06 + 360) {
                    samples[region].push([elapsed, tick, drawn]);
                    previous[region] = drawn;
                }
            }
            const [tick, drawn] = states[0];
            if (drawn > lastFullMatch && tick >= drawn && states.every(state => state[0] === tick && state[1] === drawn)) {
                fullMatches.push([elapsed, tick, drawn]);
                lastFullMatch = drawn;
            }
        }
        await new Promise(resolve => setTimeout(resolve, 4));
    }
    return { state: samples.some(region => region.length > 1) ? 'measured' : 'visual-counter-stalled', resolution, viewport, stimulus,
             stripeLumaContrast: contrast, destinationToFixtureRow: measureEncodedRows(),
             horizonMs: Math.round(performance.now() - start), polls, initial, final: media(), samples, fullMatches };
})()
