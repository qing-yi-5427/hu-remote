// Bounded memory-only sample from a replacement stream on the guarded office display.
export function independentHevc(data) {
    let types = 0, vcl = null;
    for (let i = 0; i + 4 < data.length; i++) {
        if (data[i] !== 0 || data[i + 1] !== 0) continue;
        const start = data[i + 2] === 1 ? i + 3 :
            data[i + 2] === 0 && data[i + 3] === 1 ? i + 4 : 0;
        if (!start || start + 1 >= data.length) continue;
        const type = (data[start] >>> 1) & 63;
        if (type <= 31) {
            if (vcl !== null && vcl !== type) return false;
            vcl = type;
        }
        if (type >= 32 && type <= 34) types |= 1 << (type - 32);
        i = start + 1;
    }
    return types === 7 && vcl >= 17 && vcl <= 20;
}

export async function installOfficeAuProbe({nonce, display, seconds, waitForAutomatic = false}) {
    const [{default:ui}, {VideoSink}, {extendSeq}] = await Promise.all([
        import('./noVNC/app/ui.js'), import('./ard/hp/video-sink.js'), import('./ard/hp/seq.js'),
    ]);
    if (!/^[0-9a-f]{8}$/.test(nonce) || !Number.isInteger(seconds) || seconds < 1 || seconds > 10 ||
        !Number.isInteger(display) || display <= 0 || display >= 0xffffffff) {
        throw new Error('Invalid disposable office sample parameters');
    }
    const rfb = ui.rfb, session = rfb?._ardHp, old = session?._sink;
    function guarded() {
        if (!ui.connected || ui.rfb !== rfb || rfb?._ardHp !== session || !rfb?.viewOnly ||
            !rfb._ardEncryptionEnabled || !rfb.ardOnVirtualDisplay?.() || session?.state !== 'streaming' ||
            document.visibilityState !== 'visible' ||
            new URLSearchParams(location.search).get('deskClipboard') !== '0') return false;
        const displays = rfb._ardDisplays ?? [];
        const selected = rfb._ardSelectedDisplay ?? (displays.length === 1 ? displays[0].id : null);
        return selected === display && displays.filter(item => item.id === display).length === 1;
    }
    function rightShape() {
        const video = session.video;
        return video?.codec === 'hevc' && video.stripes === 4 && video.width === 3840 && video.height === 2160;
    }
    if (!guarded() || !rightShape() || !old?._fullShown || !old._decoder?.nativePresentation || session.reoffering()) {
        throw new Error('The encrypted disposable 4K office display is not ready');
    }

    const proto = VideoSink.prototype;
    const saved = Object.getOwnPropertyDescriptor(proto, 'push');
    if (typeof saved?.value !== 'function' || window.qaOfficeAuProbe) {
        throw new Error('Cannot install the office HEVC observer');
    }
    const beginReoffer = session._beginReoffer;
    const savedReoffer = Object.getOwnPropertyDescriptor(session, '_beginReoffer');
    const storage = new Uint8Array(24 * 1024 * 1024), rows = [];
    let size = 0, sink, start, deadline, timer, stopped, previousDon, recoveryGeneration;

    function freeze(reason) {
        if (stopped) return;
        stopped = reason;
        clearTimeout(timer);
        if (proto.push === observe) Object.defineProperty(proto, 'push', saved);
        if (session._beginReoffer === observeReoffer) {
            if (savedReoffer) Object.defineProperty(session, '_beginReoffer', savedReoffer);
            else delete session._beginReoffer;
        }
    }
    function observeReoffer() {
        if (recoveryGeneration !== undefined || !session._recovering || !guarded()) {
            freeze('stream-changed');
        } else {
            recoveryGeneration = session._reofferGen + 1;
            clearTimeout(timer);
            timer = setTimeout(() => freeze('no-independent-picture'), 10_000);
        }
        return Reflect.apply(beginReoffer, this, arguments);
    }
    function observe(picture) {
        const approved = !waitForAutomatic || (recoveryGeneration !== undefined &&
            session._reofferGen === recoveryGeneration);
        if (!stopped && approved && this === session._sink && this !== old) {
            const now = performance.now();
            if (!guarded() || !rightShape() || (sink && this !== sink)) {
                freeze('stream-changed');
            } else if (deadline !== undefined && now >= deadline) {
                freeze('completed');
            } else {
                const {data, don, stripe, frame, key} = picture;
                if (data instanceof Uint8Array && data.byteLength && Number.isSafeInteger(don) && don >= 0 &&
                    Number.isInteger(stripe) && stripe >= 0 && stripe < 4 &&
                    Number.isInteger(frame) && frame >= 0 && frame < 65536 &&
                    (sink || (key && independentHevc(data)))) {
                    if (rows.length >= 3072 || size + data.byteLength > storage.byteLength) {
                        freeze('capacity');
                    } else if (previousDon !== undefined && don !== previousDon + 1) {
                        freeze('don-discontinuity');
                    } else {
                        if (!sink) {
                            sink = this;
                            start = now;
                            deadline = now + seconds * 1000;
                            clearTimeout(timer);
                            timer = setTimeout(() => freeze('completed'), seconds * 1000);
                        }
                        const frameId = extendSeq(this._latestSource ?? frame, frame);
                        storage.set(data, size);
                        rows.push([frameId, stripe, don, size, data.byteLength]);
                        size += data.byteLength;
                        previousDon = don;
                    }
                }
            }
        }
        return Reflect.apply(saved.value, this, arguments);
    }
    const handle = {
        state() {
            return {ready:Boolean(sink && sink._fullShown && sink._decoder?.nativePresentation),
                capturing:Boolean(sink), count:rows.length, stopReason:stopped ?? null};
        },
        finish(token) {
            if (nonce !== token) throw new Error('The fixture nonce changed');
            if (!guarded()) {
                freeze('stream-changed');
                return {rows:[], size:0, stopReason:'stream-changed'};
            }
            freeze('finished');
            return {rows, size, startMs:start ?? null, deadlineMs:deadline ?? null, stopReason:stopped};
        },
        chunk(offset, length) {
            if (!stopped || !Number.isInteger(offset) || !Number.isInteger(length) ||
                offset < 0 || length < 1 || length > 48 * 1024 || offset + length > size) {
                throw new Error('Invalid office sample range');
            }
            let code = '';
            for (let i = offset; i < offset + length; i++) code += String.fromCharCode(storage[i]);
            return btoa(code);
        },
        discard() {
            freeze('discarded');
            storage.fill(0, 0, size);
            size = 0;
            rows.length = 0;
            if (window.qaOfficeAuProbe === handle) delete window.qaOfficeAuProbe;
        },
    };
    Object.defineProperty(proto, 'push', {...saved, value:observe});
    window.qaOfficeAuProbe = handle;
    try {
        if (waitForAutomatic) {
            session._beginReoffer = observeReoffer;
            timer = setTimeout(() => freeze('no-automatic-reoffer'), 5_000);
        } else {
            timer = setTimeout(() => freeze('no-independent-picture'), 10_000);
            session.reoffer();
        }
    } catch (error) {
        handle.discard();
        throw error;
    }
    return handle;
}
