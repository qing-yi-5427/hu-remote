async ({packets, mode, credit, forceCanvas2d = false}) => {
    const { NativeHevc } = await import('./ard/hp/native-hevc.js');
    const { VideoSink } = await import('./ard/hp/video-sink.js');
    const width = 3840, height = 2160, stripeHeight = 544, stripes = 4;
    const rawBytes = width * stripeHeight * 3;
    const bytes = new Uint8Array(window.qaHevcStageParts.reduce((sum, part) => sum + part.length, 0));
    let offset = 0;
    for (const part of window.qaHevcStageParts) {
        bytes.set(part, offset);
        offset += part.length;
    }
    const withCanvas = mode === 'windowCanvas' || mode === 'windowReadback';
    const readDuringRun = mode === 'windowReadback';
    const url = new URL('hevc', location.href);
    if (url.hostname !== '127.0.0.1' || url.protocol !== 'http:' || document.visibilityState !== 'visible') {
        throw Error('Visible isolated loopback workbench required');
    }
    url.protocol = 'ws:';
    let previous, target, sink, transport, raf, timeout, pumping = false, drainStarted = false;
    let send, drain, close;
    const sentAt = new Map(), seen = new Set();
    const latency = [], paintTime = [], readTime = [];
    let next = 0, highWater = 0, acks = 0;
    let firstTime, begin, end, lastCommit = 0, rafCommits = 0, timedCommits = 0, mixed = 0;
    let resultResolve, resultReject;
    const done = new Promise((resolve, reject) => {
        resultResolve = resolve;
        resultReject = reject;
    });
    const fail = reason => resultReject(new Error(reason));
    const percentile = values => Number(values.sort((a, b) => a - b)[Math.ceil(values.length * .95) - 1]?.toFixed(2) ?? 0);
    const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
    const strip = Object.assign(document.createElement('canvas'), { width: 432, height: 4 });
    const read = strip.getContext('2d', { willReadFrequently: true });

    function readRows() {
        for (let stripe = 0; stripe < stripes; ++stripe) {
            read.drawImage(sink._canvas, 0, stripeHeight * stripe + 42, 432, 1, 0, stripe, 432, 1);
        }
        const pixels = read.getImageData(0, 0, 432, 4).data;
        return Array.from({ length: stripes }, (_, stripe) => {
            let value = 0;
            for (let bit = 0; bit < 13; ++bit) {
                const i = (stripe * 432 + 20 + bit * 32) * 4;
                if (pixels[i] + pixels[i + 1] + pixels[i + 2] > 400) value |= 1 << bit;
            }
            return value;
        });
    }

    function observe() {
        if (sink.stats.commits !== lastCommit) {
            lastCommit = sink.stats.commits;
            if (begin !== undefined && !end) {
                rafCommits++;
                if (readDuringRun) {
                    const before = performance.now();
                    const rows = readRows();
                    readTime.push(performance.now() - before);
                    if (rows[0] % 4 || !rows.every((value, i) => value === rows[0] + i)) mixed++;
                }
            }
        }
        raf = requestAnimationFrame(observe);
    }

    function refill() {
        if (pumping) return;
        pumping = true;
        queueMicrotask(() => {
            pumping = false;
            try {
                const limit = begin === undefined ? stripes : packets.length;
                while (next < limit && sentAt.size < credit) {
                    const [offset, size, key] = packets[next];
                    const don = next++;
                    sentAt.set(don, performance.now());
                    highWater = Math.max(highWater, sentAt.size);
                    send({ don, frame: Math.floor(don / stripes), stripe: don % stripes, key,
                           data: bytes.subarray(offset, offset + size) });
                }
                if (next === packets.length && !drainStarted) {
                    drainStarted = true;
                    drain().then(resultResolve, resultReject);
                }
            } catch (error) { resultReject(error); }
        });
    }

    function completed(don) {
        const submitted = sentAt.get(don);
        if (submitted === undefined) throw Error('Unknown or repeated output timestamp');
        const at = performance.now();
        if (seen.size === 0) firstTime = at - submitted;
        sentAt.delete(don);
        seen.add(don);
        if (seen.size === stripes) {
            begin = at;
            if (sink) timedCommits = sink.stats.commits;
        }
        if (don >= stripes) latency.push(at - submitted);
        if (seen.size === packets.length) end = at;
        refill();
    }

    function raw() {
        const ws = new WebSocket(url);
        ws.binaryType = 'arraybuffer';
        let drained;
        const ready = new Promise((resolve, reject) => {
            ws.onclose = event => {
                const reason = `NVDEC relay closed (${event.code}) ${event.reason}`;
                reject(new Error(reason));
                fail(reason);
            };
            ws.onmessage = ({ data }) => {
                try {
                    if (data === 'ready') { resolve(); return; }
                    if (data === 'drained' && drained) { drained(); ws.onclose = null; return; }
                    if (!(data instanceof ArrayBuffer) || data.byteLength < 8) throw Error('Raw bridge reply');
                    const view = new DataView(data), don = view.getFloat64(0);
                    if (data.byteLength === 9 && view.getUint8(8) === 0 && sentAt.has(don)) { acks++; return; }
                    if (data.byteLength !== 16 + rawBytes || view.getUint16(8) !== width || view.getUint16(10) !== stripeHeight) {
                        throw Error('Unexpected raw I444 geometry or length');
                    }
                    completed(don);
                } catch (error) { reject(error); resultReject(error); }
            };
        });
        send = ({ don, data }) => {
            const message = new Uint8Array(8 + data.byteLength);
            new DataView(message.buffer).setFloat64(0, don);
            message.set(data, 8);
            ws.send(message);
        };
        drain = () => new Promise(resolve => { drained = resolve; ws.send('drain'); });
        close = () => { ws.onmessage = ws.onclose = null; ws.close(); };
        return ready;
    }

    try {
        timeout = setTimeout(() => fail('Stage did not drain within 40 seconds'), 40000);
        if (mode === 'windowSocket') {
            await Promise.race([raw(), done]);
        } else if (mode === 'windowFrame') {
            transport = new NativeHevc(frame => {
                const don = frame.timestamp;
                const valid = frame.format === 'I444' && frame.codedWidth === width && frame.codedHeight === stripeHeight;
                frame.close();
                if (!valid) { fail('Incorrect native VideoFrame format or geometry'); return; }
                completed(don);
            }, () => fail('Unexpected skipped picture'), fail);
            send = picture => transport.submit(picture);
            drain = () => transport.drain();
            close = () => transport.close();
        } else if (withCanvas) {
            if (!(await VideoSink.supportedCodecs()).includes('hevc')) throw Error('Packaged HEVC unavailable');
            const root = document.createElement('main');
            target = document.createElement('canvas');
            Object.assign(root.style, { position: 'fixed', inset: '0', margin: 'auto', width: 'min(100vw, 177.7778vh)', height: 'min(100vh, 56.25vw)' });
            Object.assign(target, { width, height });
            Object.assign(target.style, { width: '100%', height: '100%', display: 'block' });
            root.append(target);
            previous = [...document.body.childNodes];
            document.body.replaceChildren(root);
            sink = new VideoSink({ target, width, height, stripes, waitForFullPicture: true, onError: fail });
            if (forceCanvas2d && typeof sink._stageHevc === 'function') sink._stageHevc = () => null;
            const paint = sink._paint.bind(sink);
            sink._paint = frame => {
                const don = frame.timestamp;
                const before = performance.now();
                paint(frame);
                paintTime.push(performance.now() - before);
                completed(don);
            };
            send = picture => sink.push(picture);
            drain = () => sink._decoder.drain();
            close = () => sink.close();
            raf = requestAnimationFrame(observe);
        } else throw Error('Unsupported local benchmark stage');

        refill();
        await done;
        if (seen.size !== packets.length || sentAt.size || begin === undefined || end === undefined) throw Error('Missing decoded stripes');
        const timedSeconds = (end - begin) / 1000;
        const count = packets.length - stripes;
        const rate = count / timedSeconds;
        const result = {
            firstStripeMs: +firstTime.toFixed(2), timedSeconds: +timedSeconds.toFixed(4), decodedStripes: count,
            stripesPerSecond: +rate.toFixed(2), fourStripeEquivalentFps: +(rate / stripes).toFixed(2),
            latencyP95Ms: percentile(latency), rawVideoMiBPerSecond: +(rate * rawBytes / 2**20).toFixed(2), creditHighWater: highWater,
        };
        if (mode === 'windowSocket') result.bufferedReplies = acks;
        if (withCanvas) {
            const last = readRows(); // Correctness check outside the timed period in both modes.
            if (sink.stats.decoder !== 'NVDEC' || sink.stats.dropped || sink.stats.lateStripes ||
                sink.stats.commits !== packets.length / stripes ||
                !last.every((value, index) => value === packets.length - stripes + index) || mixed) {
                throw Error('Unexpected canvas result');
            }
            const box = sink._canvas.getBoundingClientRect();
            Object.assign(result, {
                canvasCss: [box.width, box.height], focused: document.hasFocus(), visible: document.visibilityState,
                renderer: sink.stats.renderer ?? 'Canvas 2D',
                timedCapturesCommitted: sink.stats.commits - timedCommits,
                canvasCommitsPerSecond: +((sink.stats.commits - timedCommits) / timedSeconds).toFixed(2),
                animationRefreshes: rafCommits, animationRefreshesPerSecond: +(rafCommits / timedSeconds).toFixed(2),
                paintCallP95Ms: percentile(paintTime.slice(stripes)),
                readbackSamples: readTime.length, readbackCallP95Ms: percentile(readTime), mixedCaptures: mixed, lastMarkers: last,
            });
        }
        return result;
    } catch (error) {
        return { error: String(error), submitted: next, decoded: seen.size, pending: sentAt.size };
    } finally {
        clearTimeout(timeout);
        if (raf !== undefined) cancelAnimationFrame(raf);
        close?.();
        if (previous) document.body.replaceChildren(...previous);
        // Give the old decoder's CUDA context time to release before the next phase.
        await delay(80);
    }
}
