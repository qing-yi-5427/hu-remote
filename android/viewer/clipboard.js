import { sendClipboardImage } from './ard/mirra-transfer.js';

export function usable(rfb) {
    return !!rfb?._rfbAppleARD && rfb._rfbConnectionState === 'connected' &&
        rfb._ardEncryptionEnabled && !rfb._ardVirtualMediaPending && !rfb.viewOnly;
}

async function readInbox(token) {
    if (!/^[0-9a-f-]{36}$/.test(token)) throw Error('invalid token');
    const response = await fetch('inbox/' + token);
    if (!response.ok) throw Error('read failure');
    return response.blob();
}

// One bounded write at a time. Wait for a native acknowledgement before each
// next chunk so a 128 MiB file never fills the renderer's message queue.
let pending;
let serial = 0;
export function ack(id, ok) {
    if (pending?.id === id) pending.finish(ok);
}

function send(kind, data, bytes) {
    if (pending) return Promise.reject(Error('busy'));
    return new Promise((resolve, reject) => {
        const id = ++serial;
        const finish = ok => {
            clearTimeout(timer);
            pending = null;
            if (ok) resolve();
            else reject(Error('write failed'));
        };
        const timer = setTimeout(() => finish(false), 15000);
        pending = {id, finish};
        try {
            if (!bytes) return window.Hu.post(kind, {...data, id});
            const frame = new Uint8Array(bytes.byteLength + 4);
            new DataView(frame.buffer).setUint32(0, id);
            frame.set(new Uint8Array(bytes), 4);
            window.HuPort.postMessage(frame.buffer);
        } catch { finish(false); }
    });
}

let writing = false;
export async function sendBlob(blob, kind, fields, allowed) {
    if (writing || !allowed()) throw Error('busy');
    writing = true;
    try {
        await send(kind, {...fields, size:blob.size, mime:blob.type});
        for (let i = 0; i < blob.size; i += 131072) {
            if (!allowed()) throw Error('canceled');
            await send(null, null, await blob.slice(i, i + 131072).arrayBuffer());
        }
        if (!allowed()) throw Error('canceled');
        await send('finish');
    } catch (e) {
        window.Hu.post('discard');
        throw e;
    } finally { writing = false; }
}

export async function pickedFile(item) {
    const blob = await readInbox(item.token);
    if (item.size >= 0 && blob.size !== item.size) throw Error('incomplete file');
    return new File([blob], item.name, {type:blob.type});
}

export function clipboard(UI, sync, readOnly) {
    const current = () => UI.rfb;
    let generation = 0, sending = null, manualUntil = 0;
    let lastRemote = null, lastLocal = null;
    const ready = rfb => !readOnly && rfb === current() && usable(rfb);
    const active = () => sync() && document.hasFocus();
    const accept = rfb => ready(rfb) && (active() || performance.now() < manualUntil);
    // Match desktop 0.2.34: a foreground copy may finish after focus moves.
    // Scope that exception to one short-lived text reply, never to polling.
    let pendingCopy, nextId = 0;
    function completeCopy(cancel = true) {
        const copy = pendingCopy;
        if (!copy) return;
        clearTimeout(copy.pull);
        clearTimeout(copy.expiry);
        pendingCopy = undefined;
        if (cancel) window.Hu.post('copyCanceled', {id:copy.id});
    }
    function activeCopy(rfb) {
        if (!pendingCopy || pendingCopy.rfb !== rfb) return;
        if (!sync() || !ready(rfb) || performance.now() >= pendingCopy.until) completeCopy();
        return pendingCopy;
    }
    function beginCopy(rfb) {
        if (!ready(rfb) || !active() || rfb._mirraFinderSelection) return;
        invalidate();
        const copy = pendingCopy = {rfb, id:++nextId, until:performance.now() + 1800};
        window.Hu.post('copyStarted', {id:copy.id});
        copy.expiry = setTimeout(completeCopy, 1800);
        copy.pull = setTimeout(() => {
            if (activeCopy(rfb) === copy && !copy.requested) {
                copy.requested = true;
                rfb.requestRemoteClipboard();
            }
        }, 160);
    }
    function invalidate() {
        completeCopy();
        generation++;
        manualUntil = 0;
        sending = null;
        lastRemote = lastLocal = null;
    }
    function attach(rfb) {
        invalidate();
        rfb._asyncClipboard.grab = () => {};
        rfb._perchCanSend = () => ready(rfb) && active();
        rfb._perchRemoteChanged = () => {
            const copy = activeCopy(rfb);
            if (copy) {
                copy.requested = true;
                clearTimeout(copy.pull);
                return true;
            }
            return accept(rfb) || !!rfb._mirraFinderSelection;
        };
        rfb._perchAcceptImage = () => accept(rfb);
        rfb._perchRemoteImage = blob => {
            completeCopy();
            if (!accept(rfb) || blob.size > 8 * 1024 * 1024 || !['image/jpeg','image/png'].includes(blob.type)) {
                if (ready(rfb)) window.Hu.post('clipError');
                return;
            }
            const epoch = generation;
            const manual = performance.now() < manualUntil;
            manualUntil = 0;
            void sendBlob(blob, 'image', {manual}, () => epoch === generation && ready(rfb) && (active() || manual))
                .catch(() => window.Hu.post('clipError'));
        };
        rfb._perchClipboardTooLarge = () => { completeCopy(); window.Hu.post('clipError'); };
        rfb._writeClipboard = text => {
            if (typeof text !== 'string' || text.length > 262144 || text.includes('\0')) return;
            const copy = activeCopy(rfb);
            if (copy) {
                if (!copy.requested) return;
                completeCopy(false);
                lastRemote = text;
                lastLocal = null;
                window.Hu.post('text', {text, copyId:copy.id});
                return;
            }
            if (!accept(rfb)) return;
            const manual = performance.now() < manualUntil;
            manualUntil = 0;
            if (!manual && (lastLocal === text || lastRemote === text)) return;
            lastRemote = text;
            lastLocal = null;
            window.Hu.post('text', {text, manual});
        };
        rfb.addEventListener('disconnect', () => { if (rfb === current()) invalidate(); }, { once:true });
    }
    function requestRemote(rfb = current(), manual = true) {
        if (!ready(rfb) || (!manual && !active())) return;
        if (manual) completeCopy();
        if (manual) manualUntil = performance.now() + 3000;
        rfb.requestRemoteClipboard();
    }
    function local({token, text, manual}) {
        completeCopy();
        const rfb = current(), epoch = ++generation;
        const valid = () => epoch === generation && ready(rfb) && (manual || active());
        if (!valid()) return;
        const task = (async () => {
            if (token) {
                const blob = await readInbox(token);
                if (!valid() || !await sendClipboardImage(rfb, blob, valid)) throw Error('clipboard');
                lastRemote = lastLocal = null;
            } else {
                if (typeof text !== 'string' || text.length > 262144 || text.includes('\0')) throw Error('clipboard');
                rfb.forceClipboardPaste(text);
                lastLocal = text;
                lastRemote = null;
            }
            if (manual && valid()) window.Hu.post('clipSent');
            return true;
        })().catch(() => { if (valid()) window.Hu.post('clipError'); return false; });
        sending = task;
    }
    async function beforePaste(rfb) {
        if (!ready(rfb)) return false;
        if (!sync()) return true;
        const task = sending;
        return !task || (await task && task === sending && ready(rfb));
    }
    return {attach, invalidate, resetSync:invalidate, requestRemote, local, beforePaste, beginCopy,
            sendLocal: () => window.Hu.post('clipRead')};
}
