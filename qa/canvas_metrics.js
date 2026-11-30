(async () => {
    const rfb = window.ardBenchUi.rfb;
    const source = rfb._canvas;
    const downsample = document.createElement('canvas');
    downsample.width = Math.ceil(source.width / 8);
    downsample.height = Math.ceil(source.height / 8);
    const small = downsample.getContext('2d', { willReadFrequently: true });
    small.imageSmoothingEnabled = false;
    small.drawImage(source, 0, 0, downsample.width, downsample.height);
    const distance = (a, b) => a.slice(0, 3).reduce((sum, value, i) => sum + Math.abs(value - b[i]), 0);
    const darkPurple = [107, 81, 146], teal = [143, 243, 217];
    const { data } = small.getImageData(0, 0, downsample.width, downsample.height);
    const colorAt = (x, y) => data.slice(4 * (y * downsample.width + x), 4 * (y * downsample.width + x + 1));
    let bar = [];
    for (let y = 0; y < downsample.height; y++) {
        let runStart = null;
        for (let x = 0; x <= downsample.width; x++) {
            if (x < downsample.width && distance(colorAt(x, y), teal) < 40) {
                runStart ??= x;
            } else if (runStart !== null) {
                if (x - runStart > (bar[0] ?? 0)) bar = [x - runStart, runStart, x, y];
                runStart = null;
            }
        }
    }
    if (!bar.length || bar[0] < downsample.width / 10) return { fixtureFound: false };
    const [, left, right, top] = bar;
    let low = top;
    for (let y = top; y < downsample.height; y++) {
        let purple = 0;
        for (let x = left + 2; x < right - 2; x++) {
            if (distance(colorAt(x, y), darkPurple) < 30) purple++;
        }
        if (purple > (right - left) * .70) low = y;
    }
    if (low - top < downsample.height / 10) return { fixtureFound: false };
    const xScale = source.width / downsample.width, yScale = source.height / downsample.height;
    const point = (x, y) => [Math.round(left * xScale + x), Math.round(top * yScale + y)];
    const marker = point(760, 264);
    const bits = Array.from({ length: 8 }, (_, bit) => point(67 + bit * 80, 448));
    const strip = document.createElement('canvas');
    strip.width = 9;
    strip.height = 1;
    const sampleCtx = strip.getContext('2d', { willReadFrequently: true });
    const sample = () => {
        [marker, ...bits].forEach(([x, y], index) => sampleCtx.drawImage(source, x, y, 1, 1, index, 0, 1, 1));
        return sampleCtx.getImageData(0, 0, 9, 1).data;
    };
    const send = identifier => rfb.sendKey(identifier.charCodeAt(0), `Key${identifier.toUpperCase()}`);
    const click = async () => {
        const [x, y] = marker.map(pixel => pixel * rfb._display._scale);
        rfb._sendMouse(x, y, 0);
        await delay(16);
        rfb._sendMouse(x, y, 1);
        await delay(16);
        rfb._sendMouse(x, y, 0);
    };
    const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
    const wait = async (condition, limit) => {
        const end = performance.now() + limit;
        while (performance.now() < end) {
            const answer = condition();
            if (answer) return answer;
            await delay(4);
        }
        return null;
    };
    const markerRgb = () => Array.from(sample().slice(0, 3));
    const timed = async (trigger, expected) => {
        const begin = performance.now();
        trigger();
        return await wait(() => {
            const after = markerRgb();
            return distance(expected, after) < 50 ? { ms: Math.round((performance.now() - begin) * 10) / 10 } : null;
        }, 2500);
    };

    if (['keys', 'mouse'].includes(window.ardBenchScenario)) {
        const isMouse = window.ardBenchScenario === 'mouse';
        const expected = [[197, 72, 106], [125, 200, 135], [228, 174, 85]];
        const samples = [];
        for (let index = 0; index < 12; index++) {
            const measurement = await timed(isMouse ? click : () => send(index % 2 ? 'b' : 'a'),
                                            expected[isMouse ? index % 2 === 0 ? 2 : 0 : index % 2]);
            samples.push(measurement);
            if (!measurement) break;
            await delay(75);
        }
        return { fixtureFound: true, samples };
    }

    if (window.ardBenchScenario === 'motion') {
        const seen = [];
        let last = -1;
        send('m');
        const started = performance.now();
        try {
            while (performance.now() - started < 8000) {
                const data = sample();
                let frame = 0;
                for (let bit = 0; bit < 8; bit++) {
                    const i = 4 * (bit + 1);
                    if (data[i] + data[i + 1] + data[i + 2] > 440) frame |= 1 << bit;
                }
                if (frame !== last) {
                    seen.push([performance.now() - started, frame]);
                    last = frame;
                }
                await delay(5);
            }
        } finally {
            send('m');
        }
        return { fixtureFound: true, motion: seen.filter(([time]) => time >= 1000) };
    }

    const fixtureX = left * xScale, fixtureY = top * yScale;
    const area = source.getContext('2d').getImageData(Math.round(fixtureX + 20), Math.round(fixtureY + 81), 530, 20);
    const contrast = [0, 1, 2, 3].map(index => {
        const luma = [];
        for (let x = 35 + index * 128; x < 99 + index * 128; x++) {
            const offset = 4 * (10 * area.width + x);
            luma.push((area.data[offset] + area.data[offset + 1] + area.data[offset + 2]) / 3);
        }
        luma.sort((a,b) => a-b);
        return [1, 2, 4, 8][index] > 0 ? Math.round(luma[57] - luma[6]) : 0;
    });
    return { fixtureFound: true, checkerStripeLumaContrast: contrast, rgbaAtCenter: markerRgb() };
})()
