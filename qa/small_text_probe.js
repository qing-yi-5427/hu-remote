async () => {
    const {default: ui} = await import('./noVNC/app/ui.js');
    const luma = (rgba, index) => (54 * rgba[index] + 183 * rgba[index + 1] + 19 * rgba[index + 2] + 128) >> 8;
    const scratch = document.createElement('canvas');
    const context = scratch.getContext('2d', {willReadFrequently: true, colorSpace: 'srgb'});

    window.qaReadSmallText = ({nonce, region, capture, frameSize = [3840, 2160]}) => {
        const src = document.querySelector('.noVNC_ard_hp_overlay');
        const rfb = ui.rfb;
        if (!ui.connected || !rfb?._ardEncryptionEnabled || !rfb.ardOnVirtualDisplay() || !rfb.viewOnly ||
            new URLSearchParams(location.search).get('deskClipboard') !== '0' ||
            src?.width !== frameSize[0] || src.height !== frameSize[1]) return null;
        const [left, top, width, height] = region;
        if (width !== 592 || height !== 336) return null;

        function read(x, y, width, height) {
            scratch.width = width;
            scratch.height = height;
            context.drawImage(src, x, y, width, height, 0, 0, width, height);
            return context.getImageData(0, 0, width, height).data;
        }

        // These two narrow strips are the only reads until both random
        // identifiers match. The rest of the frame is never read back.
        const strips = [8, height - 16].map(y => read(left, top + y - 4, width, 16));
        const identity = BigInt('0x' + nonce);
        const stripe = [...Array(64).keys()].map(bit => Number((identity >> BigInt(63 - bit)) & 1n));
        const at = (row, x, y) => luma(strips[row], (y * width + x) * 4);
        const black = (row, x, y) => at(row, x, y) < 128;

        let best;
        for (let dy = -3; dy <= 3; dy++) {
            for (let dx = -3; dx <= 3; dx++) {
                let valid = true;
                for (let row = 0; row < 2 && valid; row++) {
                    valid = stripe.every((bit, i) => Number(black(row, 44 + 8 * i + dx, 8 + dy)) === (bit ^ row));
                }
                if (!valid) continue;
                // Align using the black/white marker edges, outside the text crop.
                let errors = 0;
                for (let row = 0; row < 2; row++) {
                    for (let y = 3; y < 13; y++) {
                        for (let x = 6; x < 556; x++) {
                            const expected = y >= 4 && y < 12 && ((x >= 8 && x < 16) ||
                                (x >= 40 && x < 552 && !!(stripe[(x - 40) >> 3] ^ row)));
                            if (black(row, x + dx, y + dy) !== expected) errors++;
                        }
                    }
                }
                if (!best || errors < best.errors ||
                    (errors === best.errors && Math.abs(dx) + Math.abs(dy) < Math.abs(best.dx) + Math.abs(best.dy))) {
                    best = {dx, dy, errors};
                }
            }
        }
        if (!best || best.errors > 110) return null;
        const {dx, dy} = best;
        const patchMedian = x => {
            const values = [];
            for (let y = 6; y < 10; y++) for (let col = x; col < x + 4; col++) values.push(at(0, col + dx, y + dy));
            values.sort((a, b) => a - b);
            return (values[7] + values[8]) / 2;
        };
        const blackPatch = patchMedian(10);
        const whitePatch = patchMedian(26);
        if (whitePatch - blackPatch < 160) return null;
        const result = {dx, dy, markerClassificationErrors: best.errors, blackPatch, whitePatch,
                        decodedFrames: rfb._ardHp?._sink?.stats?.decoded ?? 0};
        if (!capture) return result;

        const glyphRgba = read(left + dx + 12, top + dy + 24, 432, 288);
        const chunks = [];
        for (let start = 0; start < glyphRgba.length; start += 32768) {
            const end = Math.min(start + 32768, glyphRgba.length);
            const chunk = [];
            for (let i = start; i < end; i += 4) chunk.push(luma(glyphRgba, i));
            chunks.push(String.fromCharCode(...chunk));
        }
        result.grayPixels = btoa(chunks.join(''));
        return result;
    };
}
