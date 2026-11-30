import { t } from '../locale/studio.js';
import { systemImages } from './studio-images.js';

const maxCharacters = 1024 * 1024;
const encoded = new TextEncoder();

export function installStudioText({ current, sync, ctrlCommand, notify }) {
    let nextId = 0;
    const replies = new Map();
    window.perchDeskClipboardResult = reply => replies.get(reply.id)?.(reply);

    const readWindows = force => new Promise(resolve => {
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
        window.ipc.postMessage('text-clipboard:' + JSON.stringify({kind:'read', id, force}));
    });

    const usable = rfb => rfb && rfb === current() && rfb._rfbAppleARD &&
        rfb._rfbConnectionState === 'connected' && rfb._ardEncryptionEnabled && !rfb.viewOnly;

    async function sendLocal(force, rfb = current(), allowImage = true) {
        if (!usable(rfb)) return false;
        const reply = await readWindows(force);
        if (!usable(rfb) || !reply || requested?.resolve) return false;
        images.observe(rfb, reply.sequence, reply.image);
        if (typeof reply.text !== 'string') {
            const sent = allowImage && await images.send(rfb, reply.image);
            if (sent) nextRemoteRead = Math.max(nextRemoteRead, performance.now() + 750);
            return sent;
        }
        return sendText(reply.text, rfb);
    }

    function sendText(text, rfb = current()) {
        if (!usable(rfb) || typeof text !== 'string' || text.length > maxCharacters ||
            text.includes('\0') || encoded.encode(text).byteLength > maxCharacters) return false;
        images.textChanged();
        rfb.forceClipboardPaste(text);
        // The remote clipboard is now expected to contain text, even if its
        // previous value put periodic requests into the image cooldown.
        nextRemoteRead = Math.min(nextRemoteRead, performance.now() + 1500);
        return true;
    }

    const images = systemImages(rfb => sync() && usable(rfb));
    let requested;
    let nextRemoteRead = 0;
    let lastWriteWarning = -Infinity;
    window.perchDeskClipboardWriteStatus = (outcome, explicit, requestId) => {
        if (requestId != null) {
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
        token.signal?.removeEventListener('abort', token.abort);
        token.text = undefined;
        if (error) token.reject?.(error);
        else token.resolve?.(result);
    }

    function cancel() {
        if (requested) complete(requested, undefined, new DOMException('Canceled', 'AbortError'));
    }

    function requestRemote(rfb = current(), explicit = true) {
        if (!usable(rfb) || requested?.resolve) return;
        if (explicit) {
            cancel();
            const token = requested = { rfb };
            token.timer = setTimeout(() => {
                complete(token);
                if (usable(rfb)) notify(t('Mac 未返回剪贴板文本。'));
            }, 2200);
        }
        rfb.requestRemoteClipboard();
    }

    function receiveText(rfb, signal, writeWindows) {
        return new Promise((resolve, reject) => {
            if (signal?.aborted) return reject(new DOMException('Canceled', 'AbortError'));
            if (!usable(rfb)) return reject(new Error(t('此会话无法读取 Mac 剪贴板。')));
            cancel();
            const id = nextId = (nextId + 1) >>> 0;
            const token = requested = { rfb, id, resolve, reject, signal, writeWindows };
            token.abort = () => complete(token, undefined, new DOMException('Canceled', 'AbortError'));
            signal?.addEventListener('abort', token.abort, { once: true });
            token.timer = setTimeout(() => complete(token, undefined, new Error(t('Mac 未返回剪贴板文本。'))), 2200);
            try { rfb.requestRemoteClipboard(); }
            catch (error) { complete(token, undefined, error); }
        });
    }

    const poll = async () => {
        const rfb = current();
        if (!sync() || !document.hasFocus() || !usable(rfb) || requested?.resolve) return;
        await sendLocal(false, rfb);
        if (!sync() || !document.hasFocus() || !usable(rfb) || performance.now() < nextRemoteRead) return;
        nextRemoteRead = performance.now() + 1500;
        requestRemote(rfb, false);
    };
    window.addEventListener('focus', poll);
    const pollHandle = setInterval(poll, 350);
    window.addEventListener('pagehide', () => { clearInterval(pollHandle); cancel(); }, { once: true });

    function attach(rfb) {
        cancel();
        window.dispatchEvent(new Event('perchdesk-text-session'));
        rfb.addEventListener('disconnect', () => {
            if (requested?.rfb === rfb) cancel();
        }, { once: true });
        nextRemoteRead = performance.now() + 1500;
        rfb._perchAcceptImage = () => sync() && usable(rfb);
        rfb._perchRemoteImage = blob => {
            // Back off repeated copies only after storing or recognizing the image.
            void images.receive(rfb, blob).then(handled => {
                if (handled && usable(rfb)) nextRemoteRead = performance.now() + 10000;
            }).catch(() => {});
        };
        rfb._asyncClipboard.grab = () => {};
        rfb._writeClipboard = text => {
            const token = requested?.rfb === rfb ? requested : null;
            const manual = !!token;
            if (!usable(rfb) || (!sync() && !manual) || typeof text !== 'string' || text.length > maxCharacters) return;
            if (!manual && images.pending(rfb)) return;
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
            window.ipc.postMessage('text-clipboard:' + JSON.stringify({kind:'write', text, force:manual, requestId:token?.id}));
        };
        const original = rfb._keyboard.onkeyevent;
        const held = new Set();
        let pendingKeys;
        rfb._keyboard.onkeyevent = (keysym, code, down, ...locks) => {
            if (down) held.add(code); else held.delete(code);
            const mapsCtrl = ctrlCommand && rfb._rfbAppleARD;
            const windowsCtrl = held.has('ControlLeft') || held.has('ControlRight');
            const onlyCtrl = windowsCtrl && !held.has('AltLeft') && !held.has('AltRight') &&
                !held.has('ShiftLeft') && !held.has('ShiftRight');
            const clipboardChord = mapsCtrl && onlyCtrl && sync() && usable(rfb);
            const paste = clipboardChord && down && code === 'KeyV';
            const copy = clipboardChord && !down && (code === 'KeyC' || code === 'KeyX');
            if (mapsCtrl && (code === 'ControlLeft' || code === 'ControlRight')) {
                const left = code === 'ControlLeft';
                keysym = left ? 0xffeb : 0xffec; // X11 Super, macOS Command
                code = left ? 'MetaLeft' : 'MetaRight';
            }
            const forward = () => {
                original(keysym, code, down, ...locks);
                if (copy) setTimeout(() => { if (sync()) requestRemote(rfb, false); }, 220);
            };
            if (paste || pendingKeys) {
                const before = pendingKeys || Promise.resolve();
                const action = paste ? before.then(() => sendLocal(true, rfb)) : before;
                const task = action.then(forward, forward);
                pendingKeys = task;
                task.then(() => { if (pendingKeys === task) pendingKeys = null; });
            } else {
                forward();
            }
        };
    }

    return { attach, sendLocal, requestRemote, receiveText, sendText };
}
