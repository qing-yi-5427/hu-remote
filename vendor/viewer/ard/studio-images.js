import { t } from '../locale/studio.js';
import { sendClipboardImage } from './mirra-transfer.js';

const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const RETRY_DELAY = 750;

async function signature(blob) {
    const digest = await crypto.subtle.digest('SHA-256', await blob.arrayBuffer());
    return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
}

export function systemImages(allowed, notify = () => {}) {
    let state;

    function connection(rfb) {
        if (state?.rfb !== rfb) {
            state = { rfb, initial: null, observed: null, observedImage: null, handled: null,
                      reading: null, writing: null, retry: null, local: null, remote: null,
                      localVersion: 0, remoteVersion: 0 };
        }
        return state;
    }

    function observe(rfb, sequence, image, baseline) {
        if (!Number.isInteger(sequence) || sequence <= 0 || sequence > 0xffffffff) return;
        const current = connection(rfb);
        // A screenshot can arrive between enablement and the first 350 ms poll.
        // Older bridges do not supply a baseline. Keep their first poll private.
        current.initial ??= Number.isInteger(baseline) && baseline > 0 && baseline <= 0xffffffff ?
            baseline : sequence;
        if (sequence !== current.observed) current.localVersion++;
        current.observed = sequence;
        current.observedImage = image === sequence ? image : null;
    }

    function pendingLocal(current) {
        return current.observedImage !== null && current.observedImage !== current.initial &&
            current.observedImage !== current.handled;
    }

    async function send(rfb, sequence, explicit = false) {
        if (!allowed(rfb) || !Number.isInteger(sequence) || sequence <= 0 || sequence > 0xffffffff) return false;
        const current = connection(rfb);
        if ((!explicit && !pendingLocal(current)) || current.observedImage !== sequence) return false;
        if (current.reading) return current.reading.sequence === sequence ? current.reading.promise : false;
        if (current.retry?.sequence === sequence && performance.now() < current.retry.after) return false;

        const task = { sequence };
        const version = current.localVersion;
        const valid = () => state === current && allowed(rfb) && version === current.localVersion;
        current.reading = task;
        task.promise = (async () => {
            const reply = await fetch('clipboard-image', {
                method: 'POST',
                headers: {
                    'X-Perch-Clipboard-Sequence': String(sequence),
                    ...(explicit ? { 'X-Perch-Clipboard-Paste': '1' } : {}),
                },
            });
            if (!valid()) return false;
            if ([204, 413, 422].includes(reply.status)) {
                current.handled = sequence;
                if (reply.status === 413) notify(t('图片太大，不能复制；可另存原图。'));
                if (reply.status === 422) notify(t('Windows 图片剪贴板不可用'));
                return false;
            }
            if (!reply.ok) throw new Error(t('Windows 图片剪贴板不可用'));
            const blob = await reply.blob();
            const hash = await signature(blob);
            if (!valid()) return false;
            if (!await sendClipboardImage(rfb, blob, valid)) return false;
            current.handled = sequence;
            current.delivered = sequence;
            current.local = hash;
            current.remote = null;
            return true;
        })().catch(error => {
            if (!valid()) return false;
            if (error instanceof RangeError) {
                current.handled = sequence;
                notify(t('图片超出 Mac 剪贴板传输上限（压缩后 7 MiB）。'));
                return false;
            }
            current.retry = { sequence, after: performance.now() + RETRY_DELAY };
            return false;
        }).finally(() => { current.reading = null; });
        return task.promise;
    }

    async function receive(rfb, blob) {
        if (!allowed(rfb) || !blob.size || blob.size > MAX_IMAGE_BYTES) return false;
        const current = connection(rfb);
        if (current.observed === null || pendingLocal(current)) return false;
        const sequence = current.observed;
        const version = ++current.remoteVersion;
        const localVersion = current.localVersion;
        const valid = () => state === current && allowed(rfb) && version === current.remoteVersion &&
            localVersion === current.localVersion && !pendingLocal(current);
        const write = (current.writing || Promise.resolve()).catch(() => {}).then(async () => {
            const hash = await signature(blob);
            if (!valid()) return false;
            if (current.local === hash) {
                current.local = null;
                current.remote = hash;
                return true;
            }
            if (current.remote === hash) return true;
            const response = await fetch('clipboard-image', {
                method: 'POST',
                headers: { 'X-Perch-Clipboard-Sequence': String(sequence) },
                body: blob,
            });
            if (!response.ok || !valid()) return false;
            current.remote = hash;
            return true;
        });
        current.writing = write;
        try { return await write; }
        finally {
            if (current.writing === write) current.writing = null;
        }
    }

    return {
        send,
        receive,
        observe,
        delivered(rfb, sequence) { return state?.rfb === rfb && state.delivered === sequence; },
        pending(rfb) { return state?.rfb === rfb && pendingLocal(state); },
        reset() { state = undefined; },
        textChanged() {
            if (state) {
                state.local = state.remote = state.delivered = null;
                state.localVersion++;
                state.remoteVersion++;
            }
        },
    };
}
