// Capture small numeric records on the already connected Windows viewer.
export function traceOfficeSink(sink, isCurrent, extendSeq, {durationMs = 35_000, wireTiming = false, session} = {}) {
    const maxRows = 24_000;
    const maxPageRows = 2_000;
    const stripes = sink._stripes;
    if (!Number.isInteger(durationMs) || durationMs < 1 || durationMs > 75_000 ||
        !Number.isInteger(stripes) || stripes < 1 || stripes > 4 || !isCurrent()) {
        throw new Error('The office stage trace requires a current native sink and a bounded duration');
    }
    const lease = Symbol.for('hu.qa.office-stage-trace');
    const baseSsrc = wireTiming ? session?.video?.ssrc : null;
    if (wireTiming && (!Number.isInteger(baseSsrc) || baseSsrc !== (baseSsrc >>> 0) || session._sink !== sink ||
        typeof session._onPlainRtp !== 'function' || typeof session._sendRtcp !== 'function')) {
        throw new Error('The office wire trace requires the current media session');
    }
    const stillCurrent = () => (!wireTiming || session._sink === sink) && isCurrent();
    const targets = wireTiming ? [sink, session] : [sink];
    if (targets.some(target => Reflect.has(target, lease))) throw new Error('The office stage trace is already active');

    const keys = ['push', '_paint', '_picturePresented'];
    const originals = Object.fromEntries(keys.map(key => [key, sink[key]]));
    if (keys.some(key => typeof originals[key] !== 'function')) {
        throw new Error('The native sink has no stage trace entry points');
    }
    const createLog = () => ({numbers:new Float64Array(maxRows * 4), count:0, invalid:0, truncated:false});
    const logs = {input:createLog(), decoded:createLog(), presented:createLog()};
    const wire = wireTiming ? {rtp:createLog(), rtcp:createLog()} : null;
    const recentRtp = wire && Array.from({length:stripes}, () => ({frame:-1, timestamp:-1, seen:new Map()}));
    const startedAtMs = performance.now();
    const deadlineMs = startedAtMs + durationMs;
    const owner = {};
    const hooks = [];
    let endedAtMs, stopReason, timer, snapshot;

    function hook(target, key, wrapper) {
        const descriptor = Object.getOwnPropertyDescriptor(target, key);
        Object.defineProperty(target, key, {value:wrapper, configurable:true, writable:true,
            enumerable:descriptor?.enumerable ?? false});
        hooks.push({target, key, wrapper, descriptor});
    }
    function restore() {
        for (const {target, key, wrapper, descriptor} of hooks) {
            if (target[key] !== wrapper) continue;
            if (descriptor) Object.defineProperty(target, key, descriptor);
            else Reflect.deleteProperty(target, key);
        }
        for (const target of targets) {
            if (target[lease] === owner) Reflect.deleteProperty(target, lease);
        }
        recentRtp?.forEach(({seen}) => seen.clear());
    }
    function stop(reason, time) {
        if (stopReason) return;
        stopReason = reason;
        endedAtMs = Math.min(time, deadlineMs);
        clearTimeout(timer);
        restore();
    }
    function activeTime(receiver, expected = sink) {
        if (stopReason || receiver !== expected) return null;
        const now = performance.now();
        if (now >= deadlineMs) stop('deadline', now);
        else if (!stillCurrent()) stop('session-changed', now);
        return stopReason ? null : now;
    }
    function validStripe(stripe) {
        return Number.isInteger(stripe) && stripe >= 0 && stripe < stripes;
    }
    function record(log, source, stripe, don, time, stopAtCapacity = true) {
        if (log.count === maxRows) {
            log.truncated = true;
            return false;
        }
        const offset = log.count * 4;
        log.numbers[offset] = source;
        log.numbers[offset + 1] = stripe;
        log.numbers[offset + 2] = don;
        log.numbers[offset + 3] = time;
        if (++log.count === maxRows && stopAtCapacity) stop('capacity', time);
        return true;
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
        for (const target of targets) Object.defineProperty(target, lease, {value:owner, configurable:true});
        for (const key of keys) hook(sink, key, wrappers[key]);
        if (wire) {
            const receive = session._onPlainRtp, send = session._sendRtcp;
            hook(session, '_onPlainRtp', function (channel, packet) {
                observeRtp(this, channel, packet);
                return Reflect.apply(receive, this, arguments);
            });
            hook(session, '_sendRtcp', function (channel, packet) {
                observeRtcp(this, channel, packet);
                return Reflect.apply(send, this, arguments);
            });
        }
        timer = setTimeout(() => stop('deadline', performance.now()), durationMs);
    } catch (error) {
        restore();
        throw error;
    }

    function observeRtp(receiver, channel, packet) {
        // This event runs on the authenticated, decoded RTP header path.
        // Leave the packet payload and SSRC out of the trace.
        if (stopReason || receiver !== session || channel !== 1 || packet?.payloadType !== 100 || wire.rtp.truncated) return;
        if (session._sink !== sink) {
            stop('session-changed', performance.now());
            return;
        }
        const stripe = (packet.ssrc - baseSsrc) >>> 0;
        if (!validStripe(stripe)) return;
        const {extension, timestamp} = packet;
        if (!(extension instanceof Uint8Array) || extension.length !== 8 ||
            !Number.isInteger(timestamp) || timestamp !== (timestamp >>> 0)) {
            if (activeTime(receiver, session) !== null) wire.rtp.invalid++;
            return;
        }
        const frame = (extension[6] << 8) | extension[7];
        const recent = recentRtp[stripe];
        // Fast path for runs of fragments in the same AU.
        if (recent.frame === frame && recent.timestamp === timestamp) return;
        const source = extendSeq(sink._latestSource ?? frame, frame);
        const previous = recent.seen.get(source);
        recent.frame = frame;
        recent.timestamp = timestamp;
        if (previous === timestamp || (previous instanceof Set && previous.has(timestamp))) return;
        const time = activeTime(receiver, session);
        if (time === null || !record(wire.rtp, source, stripe, timestamp, time, false)) return;
        if (previous === undefined) recent.seen.set(source, timestamp);
        else if (previous instanceof Set) previous.add(timestamp);
        else recent.seen.set(source, new Set([previous, timestamp]));
    }

    function observeRtcp(receiver, channel, packet) {
        if (wire.rtcp.truncated) return;
        const time = activeTime(receiver, session);
        if (time === null) return;
        const type = packet?.[1];
        if ((channel !== 0 && channel !== 1) || !(packet instanceof Uint8Array) ||
            packet.length < 4 || packet[0] >>> 6 !== 2 || type < 192 || type > 223 ||
            (type === 204 && packet.length < 12)) {
            wire.rtcp.invalid++;
            return;
        }
        let app = 0;
        if (type === 204) {
            const name = (packet[8] << 24 | packet[9] << 16 | packet[10] << 8 | packet[11]) >>> 0;
            if (name === 5 || name === 0x5243544c) app = name;
        }
        record(wire.rtcp, channel, type, app, time, false);
    }

    function read(log, format, start = 0, count = log.count) {
        return Array.from({length:count}, (_, row) => {
            const i = (start + row) * 4, values = log.numbers;
            return format(values[i], values[i + 1], values[i + 2], values[i + 3]);
        });
    }
    return {
        finish() {
            const now = performance.now();
            stop(now >= deadlineMs ? 'deadline' : stillCurrent() ? 'finished' : 'session-changed', now);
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
                if (wire) snapshot.wireTiming = {rtpRows:wire.rtp.count, rtcpRows:wire.rtcp.count,
                    maxPageRows, maxRowsPerKind:maxRows,
                    invalid:{rtp:wire.rtp.invalid, rtcp:wire.rtcp.invalid},
                    truncated:{rtp:wire.rtp.truncated, rtcp:wire.rtcp.truncated}};
            }
            return snapshot;
        },
        wirePage(kind, offset, count) {
            const log = kind === 'rtp' ? wire?.rtp : kind === 'rtcp' ? wire?.rtcp : null;
            if (!stopReason || !log || !Number.isInteger(offset) || offset < 0 || !Number.isInteger(count) ||
                count < 1 || count > maxPageRows || offset + count > log.count) {
                throw new Error('Invalid office wire trace page');
            }
            return read(log, (a, b, c, d) => [a, b, c, d], offset, count);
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
    return traceOfficeSink(sink, isCurrent, extendSeq, {...options, session});
}
