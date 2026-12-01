// Capture small numeric records on the already connected Windows viewer.
export function traceOfficeSink(sink, isCurrent, extendSeq, {durationMs = 35_000} = {}) {
    const maxRows = 24_000;
    const stripes = sink._stripes;
    if (!Number.isInteger(durationMs) || durationMs < 1 || durationMs > 75_000 ||
        !Number.isInteger(stripes) || stripes < 1 || stripes > 4 || !isCurrent()) {
        throw new Error('The office stage trace requires a current native sink and a bounded duration');
    }
    const lease = Symbol.for('hu.qa.office-stage-trace');
    if (Reflect.has(sink, lease)) throw new Error('The office stage trace is already active');

    const keys = ['push', '_paint', '_picturePresented'];
    const originals = Object.fromEntries(keys.map(key => [key, sink[key]]));
    const descriptors = Object.fromEntries(keys.map(key => [key, Object.getOwnPropertyDescriptor(sink, key)]));
    if (keys.some(key => typeof originals[key] !== 'function')) {
        throw new Error('The native sink has no stage trace entry points');
    }
    const logs = Object.fromEntries(['input', 'decoded', 'presented'].map(key => [key, {
        numbers: new Float64Array(maxRows * 4), count: 0, invalid: 0,
    }]));
    const startedAtMs = performance.now();
    const deadlineMs = startedAtMs + durationMs;
    const owner = {};
    let endedAtMs, stopReason, timer, snapshot;

    function restore() {
        for (const key of keys) {
            if (sink[key] !== wrappers[key]) continue;
            if (descriptors[key]) Object.defineProperty(sink, key, descriptors[key]);
            else Reflect.deleteProperty(sink, key);
        }
        if (sink[lease] === owner) Reflect.deleteProperty(sink, lease);
    }
    function stop(reason, time) {
        if (stopReason) return;
        stopReason = reason;
        endedAtMs = Math.min(time, deadlineMs);
        clearTimeout(timer);
        restore();
    }
    function activeTime(receiver) {
        if (stopReason || receiver !== sink) return null;
        const now = performance.now();
        if (now >= deadlineMs) stop('deadline', now);
        else if (!isCurrent()) stop('session-changed', now);
        return stopReason ? null : now;
    }
    function validStripe(stripe) {
        return Number.isInteger(stripe) && stripe >= 0 && stripe < stripes;
    }
    function record(log, source, stripe, don, time) {
        const offset = log.count * 4;
        log.numbers[offset] = source;
        log.numbers[offset + 1] = stripe;
        log.numbers[offset + 2] = don;
        log.numbers[offset + 3] = time;
        if (++log.count === maxRows) stop('capacity', time);
    }

    const wrappers = {
        push(picture) {
            const time = activeTime(this);
            if (time !== null) {
                const rawFrame = picture?.frame, stripe = picture?.stripe, don = picture?.don;
                if (Number.isInteger(rawFrame) && rawFrame >= 0 && rawFrame < 65536 &&
                    validStripe(stripe) && Number.isSafeInteger(don) && don >= 0) {
                    const source = extendSeq(sink._latestSource ?? rawFrame, rawFrame);
                    record(logs.input, source, stripe, don, time);
                } else logs.input.invalid++;
            }
            return Reflect.apply(originals.push, this, arguments);
        },
        _paint(frame) {
            const time = activeTime(this);
            if (time !== null) {
                const don = frame?.timestamp;
                const source = sink._sourceOf.get(don);
                const stripe = sink._stripeOf.get(don);
                if (Number.isSafeInteger(don) && Number.isSafeInteger(source) && validStripe(stripe)) {
                    record(logs.decoded, source, stripe, don, time);
                } else logs.decoded.invalid++;
            }
            return Reflect.apply(originals._paint, this, arguments);
        },
        _picturePresented(source, _initialFull, dirtyStripes) {
            const time = activeTime(this);
            if (time !== null) {
                let mask = 0;
                if (Array.isArray(dirtyStripes)) {
                    for (const stripe of dirtyStripes) {
                        if (!validStripe(stripe) || mask & (1 << stripe)) {
                            mask = 0;
                            break;
                        }
                        mask |= 1 << stripe;
                    }
                }
                if (Number.isSafeInteger(source) && mask) record(logs.presented, source, mask, 0, time);
                else logs.presented.invalid++;
            }
            return Reflect.apply(originals._picturePresented, this, arguments);
        },
    };
    try {
        Object.defineProperty(sink, lease, {value:owner, configurable:true});
        for (const key of keys) {
            Object.defineProperty(sink, key, {value:wrappers[key], configurable:true, writable:true,
                enumerable:descriptors[key]?.enumerable ?? false});
        }
        timer = setTimeout(() => stop('deadline', performance.now()), durationMs);
    } catch (error) {
        restore();
        throw error;
    }

    function read(log, format) {
        return Array.from({length:log.count}, (_, row) => {
            const i = row * 4, values = log.numbers;
            return format(values[i], values[i + 1], values[i + 2], values[i + 3]);
        });
    }
    return {
        finish() {
            const now = performance.now();
            stop(now >= deadlineMs ? 'deadline' : isCurrent() ? 'finished' : 'session-changed', now);
            if (!snapshot) {
                const packetRow = (source, stripe, don, time) => [source, stripe, don, time];
                const indexes = Array.from({length:stripes}, (_, stripe) => stripe);
                snapshot = {stripes, startedAtMs, endedAtMs, deadlineMs, timeOriginMs:performance.timeOrigin,
                    stopReason, maxRowsPerStage:maxRows,
                    input:read(logs.input, packetRow),
                    decoded:read(logs.decoded, packetRow),
                    presented:read(logs.presented, (source, mask, _, time) =>
                        [source, indexes.filter(stripe => mask & (1 << stripe)), time]),
                    invalid:Object.fromEntries(Object.entries(logs).map(([key, log]) => [key, log.invalid]))};
            }
            return snapshot;
        },
    };
}

export async function installOfficeStageTrace(options) {
    const [{default:ui}, {extendSeq}] = await Promise.all([
        import('./noVNC/app/ui.js'), import('./ard/hp/seq.js'),
    ]);
    const rfb = ui.rfb, session = rfb?._ardHp, sink = session?._sink, decoder = sink?._decoder;
    const stripes = session?.video?.stripes;
    const isCurrent = () => Boolean(
        sink && decoder?.nativePresentation && sink._fullShown && !sink._closed && !sink._holding &&
        ui.connected && ui.rfb === rfb && rfb.viewOnly && rfb._ardEncryptionEnabled && rfb.ardOnVirtualDisplay?.() &&
        rfb._ardHp === session && session.state === 'streaming' && session.video?.codec === 'hevc' &&
        session.video?.stripes === stripes && sink._stripes === stripes && session._sink === sink &&
        sink._decoder === decoder && document.visibilityState === 'visible'
    );
    if (!isCurrent()) throw new Error('The viewer is not on an encrypted read-only native HEVC virtual display');
    return traceOfficeSink(sink, isCurrent, extendSeq, options);
}
