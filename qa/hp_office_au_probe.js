// Bounded memory-only sample from a replacement stream on the guarded office display.
const OFFICE_SAMPLE_MAX_SECONDS = 64;
const OFFICE_SAMPLE_PAGE_BYTES = 384 * 1024;
const OFFICE_SAMPLE_ROW_PAGE = 1024;

function officeSampleLimits(seconds) {
    const span = Math.max(10, seconds);
    return {bytes:Math.floor(24 * 1024 * 1024 * span / 10), aus:Math.ceil(3072 * span / 10)};
}

function encodeOfficeSamplePage(page) {
    if (typeof page.toBase64 === 'function') return page.toBase64();
    let binary = '';
    for (let at = 0; at < page.length; at += 8192) {
        binary += String.fromCharCode(...page.subarray(at, at + 8192));
    }
    return btoa(binary);
}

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
    if (!/^[0-9a-f]{8}$/.test(nonce) || !Number.isInteger(seconds) || seconds < 1 ||
        seconds > OFFICE_SAMPLE_MAX_SECONDS || !Number.isInteger(display) || display <= 0 || display >= 0xffffffff) {
        throw new Error('Invalid disposable office sample parameters');
    }
    const [{default:ui}, {VideoSink}, {extendSeq}] = await Promise.all([
        import('./noVNC/app/ui.js'), import('./ard/hp/video-sink.js'), import('./ard/hp/seq.js'),
    ]);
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
    const limits = officeSampleLimits(seconds);
    const pages = [], rows = [];
    let size = 0, sink, start, deadline, timer, expiry, transferDeadline;
    let stopped, previousDon, recoveryGeneration;

    function append(data) {
        let at = 0;
        while (at < data.length) {
            const index = Math.floor(size / OFFICE_SAMPLE_PAGE_BYTES);
            const startOfPage = index * OFFICE_SAMPLE_PAGE_BYTES;
            const pageOffset = size - startOfPage;
            const page = pages[index] ??= new Uint8Array(Math.min(OFFICE_SAMPLE_PAGE_BYTES, limits.bytes - startOfPage));
            const count = Math.min(data.length - at, page.length - pageOffset);
            page.set(data.subarray(at, at + count), pageOffset);
            at += count;
            size += count;
        }
    }

    function keepForTransfer() {
        const now = performance.now();
        transferDeadline ??= now + Math.max(30_000, seconds * 2000);
        clearTimeout(expiry);
        expiry = setTimeout(() => handle.discard(), Math.min(20_000, Math.max(0, transferDeadline - now)));
    }

    function hasTransferScope() {
        return guarded() && rightShape() && session._sink === sink && !session.reoffering();
    }

    function checkTransfer() {
        if (transferDeadline === undefined || performance.now() >= transferDeadline || !hasTransferScope()) {
            handle.discard();
            throw new Error('The guarded HEVC sample is no longer available');
        }
        keepForTransfer();
    }

    function freeze(reason) {
        if (stopped) return;
        stopped = reason;
        clearTimeout(timer);
        if (proto.push === observe) Object.defineProperty(proto, 'push', saved);
        if (session._beginReoffer === observeReoffer) {
            if (savedReoffer) Object.defineProperty(session, '_beginReoffer', savedReoffer);
            else delete session._beginReoffer;
        }
        // A disconnected DevTools client must not leave the compressed sample in the viewer.
        expiry = setTimeout(() => handle.discard(), 20_000);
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
                    if (rows.length >= limits.aus || size + data.byteLength > limits.bytes) {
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
                        rows.push([frameId, stripe, don, size, data.byteLength]);
                        append(data);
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
            if (!guarded() || (sink && !hasTransferScope())) {
                freeze('stream-changed');
                handle.discard();
                return {rows:[], size:0, seconds, rowCount:0, stopReason:'stream-changed'};
            }
            freeze('finished');
            if (rows.length) keepForTransfer();
            return {rows:seconds <= 10 ? rows : undefined, size, rowCount:rows.length, seconds,
                startMs:start ?? null, deadlineMs:deadline ?? null, stopReason:stopped};
        },
        metadata(offset, count) {
            checkTransfer();
            if (!Number.isInteger(offset) || !Number.isInteger(count) || offset < 0 ||
                count < 1 || count > OFFICE_SAMPLE_ROW_PAGE || offset + count > rows.length) {
                throw new Error('Invalid office sample row range');
            }
            return rows.slice(offset, offset + count);
        },
        chunk(offset, length) {
            checkTransfer();
            const index = Math.floor(offset / OFFICE_SAMPLE_PAGE_BYTES);
            const within = offset - index * OFFICE_SAMPLE_PAGE_BYTES;
            if (!Number.isInteger(offset) || !Number.isInteger(length) || offset < 0 || length < 1 ||
                offset + length > size || within + length > OFFICE_SAMPLE_PAGE_BYTES) {
                throw new Error('Invalid office sample range');
            }
            return encodeOfficeSamplePage(pages[index].subarray(within, within + length));
        },
        discard() {
            freeze('discarded');
            clearTimeout(expiry);
            for (const page of pages) page.fill(0);
            pages.length = 0;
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
