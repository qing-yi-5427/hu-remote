import { t } from '../locale/studio.js';
import XtScancode from '../noVNC/core/input/xtscancodes.js';
import { systemImages } from './studio-images.js';

const maxCharacters = 1024 * 1024;
const copyWindowMs = 1800;
const copyFallbackMs = 160;
const encoded = new TextEncoder();

const layouts = new Set(['cmo', 'com', 'mco', 'moc', 'ocm', 'omc']);
const modifierKeys = { c:['Control', 0xffe3], m:['Meta', 0xffeb], o:['Alt', 0xffe9] };
// Match RFB.sendKey: only the QEMU extension with an XT code sends the
// physical position. A Dvorak KeyV, for example, normally sends 'k'.
const clipboardCodes = {67:'KeyC', 99:'KeyC', 88:'KeyX', 120:'KeyX', 86:'KeyV', 118:'KeyV'};

function keyboardMap(layout, ctrlCommand) {
    // Keep Command on Ctrl when migrating a layout that assigned it twice.
    if (layout === 'mmo') layout = 'mco';
    if (layout === 'mom') layout = 'moc';
    const roles = layouts.has(layout) ? layout : ctrlCommand === false ? 'cmo' : 'mco';
    const map = new Map();
    for (let i = 0; i < roles.length; i++) {
        const [key, base] = modifierKeys[roles[i]];
        for (const side of ['Left','Right']) {
            map.set(['Control','Meta','Alt'][i] + side, {
                code:key + side, keysym:base + Number(side === 'Right'), command:roles[i] === 'm',
            });
        }
    }
    return map;
}

export function installStudioText({ current, sync, ctrlCommand, modifierLayout, notify, toMac = true, toWindows = true }) {
    const modifiers = keyboardMap(modifierLayout, ctrlCommand);
    let nextId = 0;
    let generation = 0;
    let polling = false;
    let localSequence;
    let attached = false;
    // Receive-only sessions must not periodically overwrite a newer
    // Windows copy with an unchanged Mac pasteboard.
    let awaitRemoteChange = !toMac;
    const replies = new Map();
    window.perchDeskClipboardResult = reply => replies.get(reply.id)?.(reply);

    const readWindows = (force, copyId) => new Promise(resolve => {
        if (replies.size > 3) return resolve(null);
        const id = nextId = (nextId + 1) >>> 0;
        const timer = setTimeout(() => {
            replies.delete(id);
            resolve(null);
        }, 480);
        replies.set(id, text => {
            clearTimeout(timer);
            replies.delete(id);
            resolve(text);
        });
        window.ipc.postMessage('text-clipboard:' + JSON.stringify({kind:'read', id, force, observe:!toMac, copyId}));
    });

    const usable = rfb => rfb && rfb === current() && rfb._rfbAppleARD &&
        rfb._rfbConnectionState === 'connected' && rfb._ardEncryptionEnabled && !rfb.viewOnly;

    function switchInputSource(rfb = current()) {
        if (!usable(rfb) || rfb._ardVirtualMediaPending || !document.hasFocus()) return false;
        // Send Mac Control directly, outside the optional Windows Ctrl → Command mapping.
        rfb.sendKey(0xffe3, 'ControlLeft', true);
        try {
            rfb.sendKey(0x20, 'Space', true);
            rfb.sendKey(0x20, 'Space', false);
        } finally {
            rfb.sendKey(0xffe3, 'ControlLeft', false);
        }
        return true;
    }

    async function sendLocal(force, rfb = current(), allowImage = true, paste = false) {
        const epoch = generation;
        if (!toMac && (force || !toWindows)) return false;
        const guarded = !force || paste;
        const valid = () => epoch === generation && (!guarded || (sync() && document.hasFocus()));
        if (!valid() || !usable(rfb)) return false;
        const copy = paste && activeCopy(rfb);
        const reply = await readWindows(force, copy?.forwarded ? copy.id : undefined);
        if (!valid() || !usable(rfb) || !reply || requested?.resolve) return false;
        if (!force && activeCopy(rfb)) return false;
        // Native reads advance the sequence checked by automatic writes.
        // An older Mac read must not inherit this newer Windows sequence.
        if (reply.sequence != null) {
            if (!reply.remote && reply.sequence !== (localSequence ?? reply.baseline)) discardPolls(rfb);
            localSequence = reply.sequence;
        }
        if (paste && reply.remote) return true;
        images.observe(rfb, reply.sequence, toMac ? reply.image : null, reply.baseline);
        if (!toMac) return false;
        if (typeof reply.text !== 'string') {
            if (paste && reply.image && images.delivered(rfb, reply.image)) return true;
            const sent = allowImage && await images.send(rfb, reply.image, paste);
            if (sent) nextRemoteRead = Math.max(nextRemoteRead, performance.now() + 750);
            return sent;
        }
        return sendText(reply.text, rfb, paste);
    }

    function sendText(text, rfb = current(), paste = false) {
        if (!toMac || !usable(rfb) || typeof text !== 'string' || text.length > maxCharacters ||
            text.includes('\0') || encoded.encode(text).byteLength > maxCharacters) return false;
        if (!paste || pendingCopy?.forwarded) finishCopy();
        images.textChanged();
        discardPolls(rfb);
        rfb.forceClipboardPaste(text);
        // The remote clipboard is now expected to contain text, even if its
        // previous value put periodic requests into the image cooldown.
        nextRemoteRead = Math.min(nextRemoteRead, performance.now() + 1500);
        return true;
    }

    const images = systemImages(rfb => sync() && document.hasFocus() && usable(rfb), notify);
    let requested;
    const pendingPulls = new WeakMap();
    function discardPolls(rfb) {
        for (const pull of pendingPulls.get(rfb) ?? []) {
            if (pull.id === undefined) pull.discard = true;
        }
    }
    function recordPull(rfb, owner) {
        const pulls = pendingPulls.get(rfb);
        if (!pulls) return;
        // ARD replies are ordered but carry no request ID. Preserve slots for
        // expired reads so late replies cannot borrow the next request. Bound
        // the backlog even when the Mac stops answering.
        if (pulls.length >= 8) pulls.shift();
        pulls.push({id:owner?.id, until:owner?.deadline ?? performance.now() + (owner ? 2200 : copyWindowMs)});
    }
    let nextRemoteRead = 0;
    let lastWriteWarning = -Infinity;

    // A foreground Cmd+C/X owns one short-lived text transfer. Alt+Tab may
    // happen before either the pasteboard notification or its reply. Keep
    // this transfer separate from background polling and manual forced reads.
    let pendingCopy;
    function finishCopy() {
        if (!pendingCopy) return;
        clearTimeout(pendingCopy.pull);
        clearTimeout(pendingCopy.retry);
        clearTimeout(pendingCopy.expiry);
        pendingCopy = undefined;
    }
    function activeCopy(rfb) {
        if (!pendingCopy || pendingCopy.rfb !== rfb) return;
        if (!sync() || !usable(rfb) || performance.now() >= pendingCopy.deadline) {
            finishCopy();
            return;
        }
        return pendingCopy;
    }
    function reserveCopy(rfb) {
        finishCopy();
        const id = nextId = (nextId + 1) >>> 0;
        const copy = pendingCopy = {rfb, id, deadline:performance.now()+copyWindowMs, attempts:0};
        // Capture the sequence at keydown even if an earlier paste is still
        // waiting for IPC. Losing focus cancels that paste, not this shortcut.
        window.ipc.postMessage('text-clipboard:' + JSON.stringify({kind:'copy',id}));
        copy.expiry = setTimeout(finishCopy, copyWindowMs);
        return copy;
    }
    function forwardedCopy(copy) {
        const {rfb} = copy;
        if (activeCopy(rfb) !== copy || rfb._ardVirtualMediaPending) return;
        stopLocalTransfers();
        copy.forwarded = true;
        copy.pull = setTimeout(() => {
            if (activeCopy(rfb) === copy && !copy.requested) requestRemote(rfb, false);
        }, copyFallbackMs);
    }
    function writeCopy(copy) {
        if (activeCopy(copy.rfb) !== copy) return;
        copy.attempts++;
        window.ipc.postMessage('text-clipboard:' + JSON.stringify({
            kind:'write', text:copy.text, force:false, requestId:copy.id,
        }));
    }

    window.perchDeskClipboardWriteStatus = (outcome, explicit, requestId) => {
        if (requestId != null) {
            if (pendingCopy?.id === requestId) {
                const copy = pendingCopy;
                if (outcome === 'busy' && copy.attempts < 4) {
                    copy.retry = setTimeout(() => writeCopy(copy), 40 * copy.attempts);
                } else {
                    finishCopy();
                    if (outcome === 'busy') notify(t('Windows 剪贴板暂不可用，请重试。'));
                    if (outcome === 'unsupported') notify(t('Mac 剪贴板文本超过支持范围。'));
                }
                return;
            }
            const token = requested;
            if (token?.id === requestId && usable(token.rfb) && token.text !== undefined) {
                complete(token, { outcome, text: outcome === 'written' ? null : token.text });
            }
            return;
        }
        if (outcome === 'written') {
            if (explicit) notify(t('已接收 Mac 剪贴板文本。'));
            return;
        }
        if (outcome === 'local-changed') return;
        if (!explicit && (!sync() || performance.now() - lastWriteWarning < 15000)) return;
        lastWriteWarning = performance.now();
        if (outcome === 'unsupported') notify(t('Mac 剪贴板文本超过支持范围。'));
        else notify(explicit ? t('Windows 剪贴板暂不可用，请重试。') : t('Windows 剪贴板暂不可用，稍后将重试。'));
    };
    function complete(token, result, error) {
        if (requested !== token) return;
        requested = null;
        clearTimeout(token.timer);
        clearTimeout(token.pull);
        token.signal?.removeEventListener('abort', token.abort);
        token.text = undefined;
        if (error) token.reject?.(error);
        else token.resolve?.(result);
    }

    function cancel() {
        finishCopy();
        if (requested) complete(requested, undefined, new DOMException('Canceled', 'AbortError'));
    }

    function requestRemote(rfb = current(), explicit = true) {
        if (!toWindows || !usable(rfb) || requested?.resolve) return;
        if (explicit) {
            cancel();
            const id = nextId = (nextId + 1) >>> 0;
            const token = requested = { rfb, id };
            recordPull(rfb, token);
            token.timer = setTimeout(() => {
                complete(token);
                if (usable(rfb)) notify(t('Mac 未返回剪贴板文本。'));
            }, 2200);
        } else if (!rfb._perchRemoteChanged?.()) return;
        rfb.requestRemoteClipboard();
    }

    function receiveText(rfb, signal, writeWindows) {
        return new Promise((resolve, reject) => {
            if (signal?.aborted) return reject(new DOMException('Canceled', 'AbortError'));
            if (!toWindows || !usable(rfb)) return reject(new Error(t('此会话无法读取 Mac 剪贴板。')));
            cancel();
            const id = nextId = (nextId + 1) >>> 0;
            const token = requested = { rfb, id, resolve, reject, signal, writeWindows };
            recordPull(rfb, token);
            token.abort = () => complete(token, undefined, new DOMException('Canceled', 'AbortError'));
            signal?.addEventListener('abort', token.abort, { once: true });
            token.timer = setTimeout(() => complete(token, undefined, new Error(t('Mac 未返回剪贴板文本。'))), 2200);
            try { rfb.requestRemoteClipboard(); }
            catch (error) { complete(token, undefined, error); }
        });
    }

    function invalidate() {
        discardPolls(current());
        localSequence = undefined;
        finishCopy();
        stopLocalTransfers();
    }
    function stopLocalTransfers() {
        generation++;
        images.textChanged();
        for (const resolve of replies.values()) resolve(null);
    }
    function resetSync() {
        invalidate();
        cancel();
        images.reset();
        awaitRemoteChange = true;
        if (sync()) window.ipc.postMessage('text-clipboard:{"kind":"baseline"}');
    }

    const poll = async () => {
        const rfb = current();
        if (!sync() || !document.hasFocus() || !usable(rfb) || requested?.resolve) return;
        if (polling || activeCopy(rfb)) return;
        const epoch = generation;
        polling = true;
        try { await sendLocal(false, rfb); }
        finally { polling = false; }
        if (epoch !== generation || !toWindows || !toMac || awaitRemoteChange) return;
        if (!sync() || !document.hasFocus() || !usable(rfb) || performance.now() < nextRemoteRead) return;
        nextRemoteRead = performance.now() + 1500;
        requestRemote(rfb, false);
    };
    window.addEventListener('focus', poll);
    window.addEventListener('blur', () => {
        discardPolls(current());
        stopLocalTransfers();
    });
    const pollHandle = setInterval(poll, 350);
    window.addEventListener('pagehide', () => { clearInterval(pollHandle); invalidate(); cancel(); }, { once: true });

    function attach(rfb) {
        let disconnected = false;
        if (attached) {
            resetSync();
            // Also exclude copies made during a slow reconnect handshake.
            rfb.addEventListener('ardencryptionstate', () => {
                if (rfb === current() && rfb._ardEncryptionEnabled) resetSync();
            }, {once:true});
        } else attached = true;
        window.dispatchEvent(new Event('perchdesk-text-session'));
        rfb.addEventListener('disconnect', () => {
            disconnected = true;
            if (rfb === current()) stopLocalTransfers();
            if (pendingCopy?.rfb === rfb) finishCopy();
            if (requested?.rfb === rfb) cancel();
        }, { once: true });
        nextRemoteRead = performance.now() + 1500;
        rfb._perchCanSend = () => toMac && sync() && usable(rfb);
        // ARD echoes a session ID, not a request ID. Match automatic and
        // manual replies in wire order, storing no clipboard data here.
        const pulls = [];
        pendingPulls.set(rfb, pulls);
        const decode = rfb._ardHandleServerClipboard;
        if (decode) rfb._ardHandleServerClipboard = function (...args) {
            // Empty responses have no text/image callback. Account for a
            // complete packet exactly once, excluding discard continuations.
            // Rechecks can share the same token in consecutive wire slots.
            const count = this._ardClipboardSkip ? 0 : pulls.length;
            const done = decode.apply(this, args);
            if (done && count && pulls.length === count) pulls.shift();
            return done;
        };
        rfb._perchRemoteChanged = () => {
            if (!toWindows || !sync() || !usable(rfb) || requested) return false;
            const copy = activeCopy(rfb);
            if (!copy && !document.hasFocus()) return false;
            if (copy) {
                if (!copy.forwarded || copy.requested) return false;
                copy.requested = true;
                clearTimeout(copy.pull);
            }
            recordPull(rfb, copy);
            awaitRemoteChange = false;
            return true;
        };
        function acceptReply(copy = activeCopy(rfb)) {
            const pull = pulls.shift();
            const owner = requested?.rfb === rfb ? requested : copy;
            if ((copy && !copy.requested) || owner?.text !== undefined) return false;
            if (pull && !pull.discard && pull.until > performance.now() && pull.id === owner?.id) {
                pull.discard = true; // Invalidate all rechecks of this same request.
                return true;
            }
            // An older request may never answer. Recheck the newest live
            // request only after consuming an ambiguous reply. Each retry
            // replaces one older slot, so silence alone cannot cause a loop.
            const target = pulls.at(-1);
            if (target && !target.retry && !target.discard && target.id === owner?.id) {
                target.retry = setTimeout(() => {
                    target.retry = null;
                    if (pulls.at(-1) !== target || target.discard || target.until <= performance.now() ||
                        !usable(rfb) || owner?.text !== undefined) return;
                    if (owner ? owner !== requested && owner !== activeCopy(rfb)
                              : requested || activeCopy(rfb) || !sync() || !document.hasFocus()) return;
                    // Keep a slot for the extra wire reply. A late duplicate
                    // cannot become the result of a subsequent manual read.
                    pulls.push(target);
                    rfb.requestRemoteClipboard();
                }, copyFallbackMs);
            }
            return false;
        }
        const canAcceptImage = () => toWindows && !awaitRemoteChange && sync() && document.hasFocus() && usable(rfb);
        rfb._perchAcceptImage = () => (pulls.length || requested || activeCopy(rfb) ? acceptReply() : true) &&
            !requested?.resolve && canAcceptImage();
        rfb._perchRemoteImage = blob => {
            if (!canAcceptImage()) return;
            finishCopy();
            // Back off repeated copies only after storing or recognizing the image.
            void images.receive(rfb, blob).then(handled => {
                if (handled && usable(rfb)) nextRemoteRead = performance.now() + 10000;
            }).catch(() => {});
        };
        rfb._perchClipboardTooLarge = (error, image) => {
            if (!usable(rfb)) return;
            if (!image && pulls.length && !acceptReply()) return;
            if (!image) finishCopy();
            // Back off polling the same payload. Copy commands and change
            // notifications still request the next clipboard immediately.
            nextRemoteRead = performance.now() + 10000;
            const token = requested;
            if (image || token?.rfb !== rfb || token.text !== undefined) return;
            complete(token, undefined, error);
            if (!token.reject) notify(error.message);
        };
        rfb._asyncClipboard.grab = () => {};
        rfb._writeClipboard = text => {
            const token = requested?.rfb === rfb ? requested : null;
            const manual = !!token;
            if (!usable(rfb)) {
                if (rfb === current()) cancel();
                return;
            }
            if (!toWindows || typeof text !== 'string') return;
            if (text.length > maxCharacters) {
                rfb._perchClipboardTooLarge(new Error(t('Mac 剪贴板文本超过支持范围。')));
                return;
            }
            const copy = activeCopy(rfb);
            if (!acceptReply(copy)) return;
            if (!manual && !copy && (awaitRemoteChange || !sync() || !document.hasFocus())) return;
            if (!manual && !copy && images.pending(rfb)) return;
            if (token?.text !== undefined) return;
            if (token?.resolve) {
                if (!token.writeWindows) {
                    complete(token, { outcome: 'panel', text });
                    return;
                }
                token.text = text;
                clearTimeout(token.timer);
                token.timer = setTimeout(() => complete(token, { outcome: 'unavailable', text: token.text }), 1000);
            } else if (token) {
                complete(token);
            }
            nextRemoteRead = Math.min(nextRemoteRead, performance.now() + 1500);
            images.textChanged();
            if (copy) {
                copy.text = text;
                writeCopy(copy);
                return;
            }
            window.ipc.postMessage('text-clipboard:' + JSON.stringify({
                kind:'write', text, force:manual, requestId:token?.resolve ? token.id : undefined,
            }));
        };
        const original = rfb._keyboard.onkeyevent;
        const held = new Set();
        const mapped = new Map();
        const letters = new Map();
        let consumeCaps = false;
        let pendingKeys, suppressedPaste = null;
        rfb._keyboard.onkeyevent = (keysym, code, down, ...locks) => {
            if (disconnected) return;
            const mapsCaps = rfb._rfbAppleARD && !window.macdeskSettings?.capsLockPassthrough;
            const alreadyDown = held.has(code);
            if (down) held.add(code); else held.delete(code);
            let switchSource = false;
            if (code === 'CapsLock') {
                if (!alreadyDown) consumeCaps = mapsCaps;
                if (consumeCaps) {
                    if (!down || alreadyDown || held.size !== 1 || !usable(rfb) || !document.hasFocus()) return;
                    switchSource = true;
                }
            }
            // Windows can still toggle its local LED. Don't mirror that state
            // to the Mac or let it invert the case of subsequent Latin keys.
            if (mapsCaps && locks[1] === true && down && /^Key[A-Z]$/.test(code) &&
                ((keysym >= 65 && keysym <= 90) || (keysym >= 97 && keysym <= 122))) {
                const shift = held.has('ShiftLeft') || held.has('ShiftRight');
                keysym = shift ? keysym & ~32 : keysym | 32;
                letters.set(code, keysym);
            }
            if (!down && letters.has(code)) {
                keysym = letters.get(code);
                letters.delete(code);
            }
            if (mapsCaps) locks[1] = null;
            if (rfb._rfbAppleARD && modifiers.has(code)) {
                // Remember the actual down target for noVNC's keyup and blur releases.
                // AltGr arrives as ISO_Level3_Shift or Mode_switch, often on AltRight.
                let target = mapped.get(code);
                if (down) {
                    if (alreadyDown || !usable(rfb) || rfb._ardVirtualMediaPending) return;
                    target = keysym === 0xfe03 || keysym === 0xff7e ? {code, keysym} : modifiers.get(code);
                    mapped.set(code, target);
                } else {
                    if (!target) return;
                    mapped.delete(code);
                }
                ({keysym, code} = target);
            }
            const shortcut = rfb._qemuExtKeyEventSupported && XtScancode[code] ? code : clipboardCodes[keysym];
            const clipboardChord = down && (shortcut === 'KeyC' || shortcut === 'KeyX' || shortcut === 'KeyV') &&
                mapped.size > 0 && held.size === mapped.size + 1 && [...mapped.values()].every(k => k.command) &&
                sync() && usable(rfb) && !rfb._ardVirtualMediaPending && document.hasFocus();
            const paste = toMac && clipboardChord && shortcut === 'KeyV';
            const copy = toWindows && clipboardChord && !alreadyDown && shortcut !== 'KeyV' &&
                !requested && reserveCopy(rfb);
            const epoch = generation;
            const forward = () => {
                if (disconnected) return;
                if (switchSource) {
                    if (epoch === generation) switchInputSource(rfb);
                    return;
                }
                if (suppressedPaste !== null && suppressedPaste === code) {
                    suppressedPaste = null;
                    if (!down) return;
                }
                if (rfb !== current() || rfb._rfbConnectionState !== 'connected') return;
                original(keysym, code, down, ...locks);
                if (copy) forwardedCopy(copy);
            };
            if (paste || pendingKeys) {
                const before = pendingKeys || Promise.resolve();
                const task = before.then(async () => {
                    if (disconnected) return;
                    if (paste) {
                        const sent = epoch === generation && await sendLocal(true, rfb, true, true).catch(() => false);
                        if (disconnected) return;
                        if (!sent || epoch !== generation || !usable(rfb)) {
                            // Failed repeats still owe a release for a successful initial press.
                            if (!alreadyDown) suppressedPaste = code;
                            if (usable(rfb)) notify(t('剪贴板同步未完成，已取消粘贴。请重试或暂停同步后粘贴 Mac 内容。'));
                            return;
                        }
                    }
                    forward();
                }).catch(() => {});
                pendingKeys = task;
                task.then(() => { if (pendingKeys === task) pendingKeys = null; });
            } else {
                forward();
            }
        };
    }

    return { attach, invalidate, resetSync, toMac, toWindows, sendLocal, requestRemote, receiveText, sendText, switchInputSource };
}
