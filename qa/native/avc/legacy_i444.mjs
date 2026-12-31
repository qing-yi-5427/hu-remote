// Appended to the unmodified v0.3.5 native-hevc.js module in an offline test.
// Probe the colorSpace(view) -> I444 VideoFrame -> Canvas 2D path with
// synthetic stripes. The first row is a grey ramp. Remaining rows exercise
// limited, saturated, and out-of-range channel values.
function readStripe(width, height, gamut, cases) {
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height === 544 ? 2160 : height;
    document.body.appendChild(canvas);
    const ctx = canvas.getContext('2d', {alpha:false, colorSpace:gamut});
    if (ctx.getContextAttributes().colorSpace !== gamut) throw Error('wrong canvas gamut');
    const size = width * height;
    const bytes = new Uint8Array(size * 3);
    const uv = [[128,128], [108,180], [160,112], [90,240], [240,110], [16,128], [128,16]];
    for (let row = 0; row < height; row++) {
        const [u,v] = uv[row % uv.length];
        for (let x = 0; x < width; x++) {
            const i = row * width + x;
            bytes[i] = x & 255;
            bytes[i + size] = u;
            bytes[i + size * 2] = v;
        }
    }
    const result = {};
    for (const tag of cases) {
        const view = new DataView(new ArrayBuffer(16));
        new Uint8Array(view.buffer, 12, 4).set(tag);
        const colors = colorSpace(view);
        const frame = new VideoFrame(bytes, {
            format:'I444', codedWidth:width, codedHeight:height, timestamp:0, colorSpace:colors,
        });
        try {
            ctx.drawImage(frame, 0, 0);
            const image = ctx.getImageData(0, 0, 256, uv.length, {colorSpace:gamut});
            if (image.colorSpace !== gamut) throw Error('wrong readback gamut');
            result[tag] = {color:frame.colorSpace.toJSON(), pixels:Array.from(image.data)};
        } finally {
            frame.close();
        }
    }
    canvas.remove();
    return result;
}

try {
    const results = {};
    for (const gamut of ['srgb','display-p3']) {
        for (const [w,h] of [[256,16],[3840,544]]) {
            results[gamut + '-' + w] = readStripe(w,h,gamut,[
                [2,2,1,0],[1,13,1,0],[1,1,1,0],[1,2,1,0],[2,13,1,0],
                [2,2,1,1],[1,13,1,1],[1,1,1,1],[2,2,2,0],[12,13,1,1],
                [1,13,6,0],[2,2,6,0],[2,2,2,1],[1,13,6,1],[2,2,6,1],
                [2,2,9,0],[1,13,9,0],[12,2,1,0],[12,13,1,0],
                [1,13,2,0],[1,13,2,1],[1,1,2,0],[12,13,2,1],[12,13,6,1],
            ]);
        }
    }
    chrome.webview.postMessage(JSON.stringify(results));
} catch (e) {
    chrome.webview.postMessage('ERROR: ' + e.stack);
}
