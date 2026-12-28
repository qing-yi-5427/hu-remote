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
    let lastRemote = null, lastLocal = null, missedChange = false;
    const ready = rfb => !readOnly && rfb === current() && usable(rfb);
    const active = () => sync() && !document.hidden && document.hasFocus();
    const accept = rfb => ready(rfb) && (active() || performance.now() < manualUntil);
    // Match desktop 0.2.34: a foreground copy may finish after focus moves.
    // Scope that exception to one short-lived text reply, never to polling.
    const copyWindowMs = 1800;
    let pendingCopy, nextId = 0, lastIssued = 0;
    // ARD has no client request ID. Track complete replies in wire order,
    // including reads started by the handshake before the first shortcut.
    const reads = new WeakMap();
    function inFlight(stream) {
        return stream?.count > 0 && Date.now() < stream.until && performance.now() < stream.expires;
    }
    function noteRead(rfb) {
        const stream = reads.get(rfb);
        stream.count = inFlight(stream) ? stream.count + 1 : 1;
        stream.until = Date.now() + copyWindowMs;
        stream.expires = performance.now() + copyWindowMs;
        stream.drop = false;
    }
    function discardReads(rfb) {
        const stream = reads.get(rfb);
        if (!stream) return;
        clearTimeout(stream.timer);
        stream.resume = null;
        stream.ambiguous = false;
        // A suspended renderer may resume with both the command deadline
        // and the original read timer overdue. Reject that reply on arrival.
        if (pendingCopy?.rfb === rfb && stream.count) {
            stream.until = Date.now() + copyWindowMs;
            stream.expires = performance.now() + copyWindowMs;
        }
        stream.drop = inFlight(stream);
    }
    // A silent older request must not consume the next shortcut's entire
    // lifetime. Only the newest action may run when the stream drains.
    function draining(rfb, delay, resume) {
        const stream = reads.get(rfb);
        if (!inFlight(stream)) return false;
        if (!stream.resume) {
            stream.resume = () => {
                clearTimeout(stream.timer);
                const missing = stream.count > 0;
                stream.count = 0;
                stream.drop = false;
                stream.resume = null;
                if (rfb === current()) resume();
                // If an old reply never arrived, the first payload after the
                // timeout cannot safely be attributed to either request.
                stream.ambiguous = missing && stream.count > 0;
            };
            stream.timer = setTimeout(stream.resume, Math.min(delay, stream.until - Date.now()));
        }
        return true;
    }
    function endRead(rfb) {
        const stream = reads.get(rfb);
        if (!stream.count || --stream.count || rfb !== current()) return;
        stream.drop = false;
        const copy = activeCopy(rfb);
        if (copy) copy.sampling = false;
        if (stream.resume) return stream.resume();
        if (stream.ambiguous) {
            stream.ambiguous = false;
            if (!copy) return refresh(rfb);
            copy.requested = false;
            return copy.pullNow();
        }
        if (!copy?.requested) return;
        // A complete but empty reply can precede the actual Mac change.
        // Allow a change to trigger one fresh sample before confirmation.
        copy.requested = false;
        if (copy.changedDuringRead && copy.attempts < (copy.probe ? 2 : 3)) copy.pullNow();
        else if (copy.probe) {
            const wait = Math.max(0, copy.confirmAt - Date.now());
            const retry = copy.same && copy.attempts === 1 && active();
            copy.pull = setTimeout(copy.pullNow, retry ? Math.min(24, wait) : wait);
        }
    }
    function allowPull(copy, notified = false) {
        if (copy.requested) {
            if (notified) copy.changedDuringRead = true;
            return false;
        }
        if (document.hidden || copy.attempts >= 3) return false;
        const now = Date.now();
        if (notified && copy.localPending && now < copy.confirmAt) return false;
        if (draining(copy.rfb, Math.min(600, (copy.wallUntil - now) / 2), copy.pullNow)) return false;
        // A second early notification may still echo the old value. Keep the
        // scheduled confirmation rather than spending it on a duplicate.
        if (copy.probe && copy.attempts >= 2 && now < copy.confirmAt) return false;
        clearTimeout(copy.pull);
        copy.sampling = copy.same = false;
        copy.requested = true;
        copy.changedDuringRead = false;
        copy.probe = copy.previous != null && now < copy.confirmAt;
        copy.attempts++;
        noteRead(copy.rfb);
        return true;
    }
    function completeCopy(cancel = true) {
        const copy = pendingCopy;
        if (!copy) return;
        clearTimeout(copy.pull);
        clearTimeout(copy.expiry);
        if (copy.visible) document.removeEventListener('visibilitychange', copy.visible);
        pendingCopy = undefined;
        if (cancel) window.Hu.post('copyCanceled', {id:copy.id});
    }
    function cancelPull() {
        discardReads(pendingCopy?.rfb ?? current());
        completeCopy();
    }
    function activeCopy(rfb) {
        if (!pendingCopy || pendingCopy.rfb !== rfb) return;
        // Visibility can resume before suspended renderer timers catch up.
        if (!sync() || !ready(rfb) || performance.now() >= pendingCopy.until ||
            Date.now() >= pendingCopy.wallUntil) cancelPull();
        return pendingCopy;
    }
    function expectedReply(rfb) {
        if (!ready(rfb) || (pendingCopy && pendingCopy.rfb !== rfb)) return false;
        const copy = activeCopy(rfb);
        const stream = reads.get(rfb);
        return !((stream.drop || stream.ambiguous) && inFlight(stream)) && (!copy || copy.requested);
    }
    function refresh(rfb) {
        if (!accept(rfb) || pendingCopy || rfb._mirraFinderSelection) return;
        noteRead(rfb);
        rfb.requestRemoteClipboard();
    }
    function ordinaryRead(rfb) {
        const stream = reads.get(rfb);
        if (stream.drop && draining(rfb, 160, () => refresh(rfb))) return false;
        noteRead(rfb);
        return true;
    }
    function beginCopy(rfb, issuedAt, matched = true) {
        // A foreground key event can reach WebView after the window lost focus.
        // Native registration starts the deadline; rendering delays never renew it.
        const now = Date.now();
        let remaining = copyWindowMs;
        if (issuedAt !== undefined) {
            if (!Number.isSafeInteger(issuedAt) || issuedAt <= lastIssued) return;
            const age = now - issuedAt;
            if (age >= -16) lastIssued = issuedAt;
            if (age < -16 || age >= copyWindowMs) matched = false;
            remaining -= Math.max(0, age);
        } else if (!document.hasFocus()) return;
        if (!matched || !ready(rfb) || !sync() || document.hidden || rfb._mirraFinderSelection) {
            if (issuedAt !== undefined) window.Hu.post('copyCanceled', {id:issuedAt});
            return;
        }
        // When we know the previous text, a changed reply can be delivered
        // before Android gives another app focus. Never publish an unchanged
        // early sample, and keep the normal fallback for unknown clipboards.
        const quick = issuedAt && active() && !pendingCopy && !inFlight(reads.get(rfb)) &&
            performance.now() >= manualUntil && remaining > 160;
        const previous = quick ? lastRemote : null;
        const sampling = quick && missedChange;
        // A previous local send can generate a notification of its own.
        const localPending = issuedAt !== undefined && lastLocal != null;
        invalidate();
        const copy = pendingCopy = {
            rfb, id:issuedAt ?? ++nextId, until:performance.now() + remaining, wallUntil:now + remaining,
            requested:false, attempts:0, previous, sampling, localPending, confirmAt:now + 160,
        };
        window.Hu.post('copyStarted', {id:copy.id});
        copy.expiry = setTimeout(cancelPull, remaining);
        copy.pullNow = () => {
            if (activeCopy(rfb) !== copy || copy.requested) return;
            if (document.hidden) {
                copy.visible = copy.pullNow;
                document.addEventListener('visibilitychange', copy.visible, {once:true});
                return;
            }
            if (allowPull(copy)) rfb.requestRemoteClipboard();
        };
        // If a change was missed while away, the last delivered text is not
        // a reliable baseline. Sample it before sending Cmd+C, never publish it.
        if (sampling) {
            noteRead(rfb);
            // Failure to refresh a baseline must never swallow the key.
            try { rfb.requestRemoteClipboard(); }
            catch { endRead(rfb); }
        }
        if (previous == null && !sampling) copy.pull = setTimeout(copy.pullNow, Math.min(160, remaining - 1));
        else copy.pull = setTimeout(() => {
            if ((copy.previous == null && !copy.sampling) || !active()) {
                copy.pull = setTimeout(copy.pullNow, Math.max(0, copy.confirmAt - Date.now()));
            } else copy.pullNow();
        }, 36);
    }
    function invalidate() {
        cancelPull();
        generation++;
        manualUntil = 0;
        sending = null;
        missedChange = false;
        lastRemote = lastLocal = null;
    }
    function attach(rfb) {
        invalidate();
        if (!reads.has(rfb)) {
            reads.set(rfb,{count:0,until:0});
            // Empty, non-text and discarded pasteboards need not invoke a
            // clipboard hook. The ARD parser returns true once per whole reply.
            const decode = rfb._ardHandleServerClipboard;
            if (decode) rfb._ardHandleServerClipboard = function (...args) {
                const finder = !!this._mirraFinderSelection;
                const complete = decode.apply(this,args);
                if (complete && !finder) endRead(this);
                return complete;
            };
        }
        rfb._asyncClipboard.grab = () => {};
        rfb._perchCanSend = () => ready(rfb) && active();
        rfb._perchRemoteChanged = () => {
            const copy = activeCopy(rfb);
            if (rfb._mirraFinderSelection) return true;
            if (copy) return allowPull(copy, true);
            if (!accept(rfb)) {
                if (ready(rfb) && sync()) {
                    missedChange ||= lastRemote != null;
                    lastRemote = lastLocal = null;
                }
                return false;
            }
            return ordinaryRead(rfb);
        };
        rfb._perchAcceptImage = () => expectedReply(rfb) && accept(rfb);
        rfb._perchRemoteImage = blob => {
            if (!rfb._perchAcceptImage()) return;
            completeCopy();
            lastRemote = lastLocal = null;
            missedChange = false;
            if (blob.size > 8 * 1024 * 1024 || !['image/jpeg','image/png'].includes(blob.type)) {
                window.Hu.post('clipError');
                return;
            }
            const epoch = generation;
            const manual = performance.now() < manualUntil;
            manualUntil = 0;
            void sendBlob(blob, 'image', {manual}, () => epoch === generation && ready(rfb) && (active() || manual))
                .catch(() => window.Hu.post('clipError'));
        };
        rfb._perchClipboardTooLarge = (error, image) => {
            if (!expectedReply(rfb)) return;
            if (!image) completeCopy();
            window.Hu.post('clipError');
        };
        function receiveText(text) {
            if (typeof text !== 'string' || text.length > 262144 || text.includes('\0')) return;
            const copy = activeCopy(rfb);
            if (copy?.sampling) {
                copy.previous = text;
                return;
            }
            if (!expectedReply(rfb)) return;
            if (copy) {
                copy.same = text === copy.previous;
                if (copy.probe && (copy.changedDuringRead || copy.same)) return;
                completeCopy(false);
                lastRemote = text;
                lastLocal = null;
                window.Hu.post('text', {text, copyId:copy.id});
                return;
            }
            if (!accept(rfb)) return;
            const manual = performance.now() < manualUntil;
            manualUntil = 0;
            missedChange = false;
            const unchanged = lastLocal === text || lastRemote === text;
            lastRemote = text;
            lastLocal = null;
            if (!manual && unchanged) return;
            window.Hu.post('text', {text, manual});
        }
        rfb._writeClipboard = text => {
            receiveText(text);
            if (!rfb._ardHandleServerClipboard) endRead(rfb);
        };
        rfb.addEventListener('disconnect', () => { if (rfb === current()) invalidate(); }, { once:true });
    }
    function requestRemote(rfb = current(), manual = true) {
        if (!ready(rfb) || (!manual && !active())) return;
        if (manual) {
            cancelPull();
            manualUntil = performance.now() + 3000;
        } else if (pendingCopy) return;
        if (ordinaryRead(rfb)) rfb.requestRemoteClipboard();
    }
    function local({token, text, manual}) {
        const rfb = current();
        if (!ready(rfb) || (!manual && !active())) return;
        cancelPull();
        manualUntil = 0;
        missedChange = false;
        const epoch = ++generation;
        const valid = () => epoch === generation && ready(rfb) && (manual || active());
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
