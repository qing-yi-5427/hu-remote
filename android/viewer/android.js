// Android session adapter. Protocol and reconnect decisions stay in the shared viewer.
import { installInput } from './input.js';
import { installMedia } from './media.js';
import { rawSurface } from './raw-surface.js';
import { uploadFile, downloadFile } from './ard/mirra-transfer.js';
import { securityTypeARD, securityTypeRSATunnel } from './ard/ard-constants.js';
import { usable, ack, pickedFile, sendBlob } from './clipboard.js';
export { clipboard } from './clipboard.js';

// Bound both decoded stripes and the reusable Android pixel buffer to 256 KiB.
const RAW_PIXELS = 65536;

function configureRaw(rfb, surface) {
    const raw = rfb._decoders?.[0];
    if (!raw) return;
    raw.maxBlitPixels = RAW_PIXELS;
    if (typeof rfb._display?.blitCompleteRaw !== 'function') return;

    // Only synchronous uploads can reuse the same pixels across updates.
    let bytes, words, image;
    raw.blitComplete = (display, x, y, width, height, data) => {
        if (rfb._ardHp || rfb._ardHpAllowed || rfb._ardHpCompact ||
            display.pending() || width * height > RAW_PIXELS) return false;
        if (!bytes) {
            bytes = new Uint8ClampedArray(RAW_PIXELS * 4);
            words = new Uint32Array(bytes.buffer);
        }
        // A size change needs only a different view of the same storage.
        if (!image || image.width !== width || image.height !== height) {
            image = new ImageData(bytes.subarray(0, data.length), width, height);
        }
        if ((data.byteOffset & 3) === 0) {
            // Android's little-endian ABIs put the RGBX pad in the high byte.
            const src = new Uint32Array(data.buffer, data.byteOffset, data.length / 4);
            for (let i = 0; i < src.length; i++) words[i] = src[i] | 0xff000000;
        } else {
            bytes.set(data);
            for (let i = 3; i < data.length; i += 4) bytes[i] = 255;
        }
        if (display.blitCompleteRaw(x, y, image, rfb._FBU.rects === 1)) surface?.tile(x,y,image);
        return true;
    };
}

export async function routeInfo(UI, connecting, apply) {
    try {
        const info = await (await fetch('route-info', {method:'POST'})).json();
        if (UI.rfb === connecting && connecting._rfbConnectionState === 'connecting') {
            connecting._huReducedColor = !!info.reducedColor;
            apply();
        }
    } catch { /* automatic quality is advisory */ }
}

function selectedPaths(rfb, signal) {
    return new Promise((resolve, reject) => {
        const stop = paths => {
            clearTimeout(timer);
            signal.removeEventListener('abort', cancel);
            delete rfb._mirraFinderSelection;
            paths ? resolve(paths) : reject(Error('selection'));
        };
        const cancel = () => stop(null);
        const timer = setTimeout(cancel, 3500);
        signal.addEventListener('abort', cancel, { once:true });
        rfb._mirraFinderSelection = text => {
            const paths = [...new Set(text.split(/\r?\n/).filter(Boolean))];
            if (!paths.length || paths.length > 16 ||
                paths.some(path => !path.startsWith('/') || path.length > 1279 || /[\x00-\x1f]/u.test(path))) return false;
            stop(paths);
            return true;
        };
        rfb.sendKey(0xffe9, 'AltLeft', true);
        rfb.sendKey(0xffeb, 'MetaLeft', true);
        try { rfb.sendKey(99, 'KeyC'); }
        finally {
            rfb.sendKey(0xffeb, 'MetaLeft', false);
            rfb.sendKey(0xffe9, 'AltLeft', false);
        }
        // Finder also works when automatic clipboard synchronization is off.
        setTimeout(() => { if (rfb._mirraFinderSelection && usable(rfb)) rfb.requestRemoteClipboard(); }, 260);
    });
}

// Count complete RFB messages, not canvas flips. The parser may be called
// many times for a fragmented update, and a resize can flip without an FBU.
function watchUpdates(rfb) {
    const parse = rfb?._framebufferUpdate;
    if (typeof parse !== 'function') return;
    const own = Object.prototype.hasOwnProperty.call(rfb, '_framebufferUpdate');
    const surface = rawSurface(rfb);
    const times = new Float64Array(4096);
    let first = 0, count = 0, discarded = -Infinity;
    function expire(now) {
        while (count && times[first] <= now - 1000) {
            first = (first + 1) % times.length;
            count--;
        }
    }
    function processUpdate() {
        const complete = parse.call(this);
        if (complete === true && surface) surface.complete(performance.now());
        if (complete === true && !this._ardHp) {
            const now = performance.now();
            expire(now);
            // Bound memory even for a flood of tiny control rectangles.
            // Report again only when every missing update is out of range.
            if (count === times.length) {
                discarded = times[first];
                first = (first + 1) % times.length;
                count--;
            }
            times[(first + count) % times.length] = now;
            count++;
        }
        return complete;
    }
    try { rfb._framebufferUpdate = processUpdate; }
    catch { return; } // A read-only parser can still display a session.
    return {
        rfb, surface,
        read() {
            if (rfb._framebufferUpdate !== processUpdate) return;
            const now = performance.now();
            expire(now);
            if (discarded <= now - 1000) return count;
        },
        close() {
            surface?.close();
            if (rfb._framebufferUpdate !== processUpdate) return;
            if (own) rfb._framebufferUpdate = parse;
            else delete rfb._framebufferUpdate;
        },
    };
}

function diagnostics(rfb, updates) {
    const hp = rfb?._ardHp;
    const video = hp?.video;
    const session = {
        width:video?.width || rfb?._fbWidth || 0,
        height:video?.height || rfb?._fbHeight || 0,
        codec:hp ? video?.codec || 'unknown' : 'standard',
        audio:!!hp?.audioReady, encrypted:!!rfb?._ardEncryptionEnabled,
        reduced:!!rfb?._huReducedColor,
    };
    if (!hp) {
        if (rfb?._rfbConnectionState === 'connected' && updates?.rfb === rfb) {
            const value = updates.read();
            if (value !== undefined) session.standardUpdates = value;
            if (updates.surface?.visible) session.nativeRaw = true;
        }
        return session;
    }
    const pipe = hp?.stats?.pipeline;
    const net = hp?.stats?.network?.video || [];
    const rendered = hp?._sink?.stats;
    const playback = hp?._audio?._sink?.playbackStats;
    const age = performance.now() - rendered?.surfaceAt;
    const current = Number.isFinite(rendered?.surfaceAt) && age >= 0 && age < 1500;
    // The first native callback signals readiness, with no interval yet.
    if (current && rendered.surfaceUpdates > 1) {
        if (Number.isFinite(rendered.surfaceHz)) session.surfaceHz = rendered.surfaceHz;
        if (Number.isFinite(rendered.surfaceP95Ms)) session.surfaceP95Ms = rendered.surfaceP95Ms;
        if (Number.isInteger(rendered.surfaceLong) && Number.isInteger(rendered.surfaceIntervals)) {
            session.surfaceLong = rendered.surfaceLong;
            session.surfaceIntervals = rendered.surfaceIntervals;
        }
    }
    if (Number.isInteger(hp?.stats?.authFailures)) session.mediaRejected = hp.stats.authFailures;
    return {
        ...session,
        decoder:hp?._sink?.stats?.decoder || '',
        fps:pipe?.ms > 0 ? Math.round(1000 * pipe.commits / pipe.ms) : 0,
        audioQueueMs:playback?.queuedMs, audioUnderruns:playback?.underruns,
        adaptiveLevel:hp?.stats?.adaptiveLevel || 0,
        submitToCommitP95Ms:current ? rendered.submitToCommitP95Ms : undefined,
        backlog:pipe?.backlog || 0, drops:pipe?.dropped || 0,
        lost:net.reduce((n, s) => n + (s.lost || 0), 0),
        packets:hp?.stats?.videoPackets || 0,
    };
}

export function install(UI, readOnly, clip, toggleClipboard, observe) {
    const post = window.Hu.post;
    const current = () => UI.rfb;
    const canWrite = rfb => !readOnly && current() === rfb && usable(rfb);
    installMedia(UI);
    const refreshCursor = installInput(UI, {beforePaste:clip.beforePaste, beforeCopy:clip.beginCopy});
    let job, updates;
    async function transfer(rfb, data) {
        if (job || !canWrite(rfb)) return post('transferError');
        job = new AbortController();
        const {signal} = job;
        const valid = () => !signal.aborted && canWrite(rfb);
        let tick = -Infinity;
        try {
            if (data.finder) {
                const paths = await selectedPaths(rfb, signal);
                if (valid()) post('selection', {paths});
                return;
            }
            const items = data.files || data.paths;
            for (const [index, item] of items.entries()) {
                const onProgress = (n,total) => {
                    const now = performance.now();
                    if (now - tick < 100 && n < total) return;
                    tick = now;
                    post('progress', {index, count:items.length, n, total});
                };
                if (!valid()) throw Error('connection');
                if (data.files) {
                    const file = await pickedFile(item);
                    if (!valid()) throw Error('connection');
                    await uploadFile(rfb, file, data.folder, {signal, onProgress});
                } else {
                    const {name, blob} = await downloadFile(rfb, item, {signal, onProgress});
                    await sendBlob(blob, 'file', {name}, valid);
                }
            }
            post('transferred', {received:!!data.paths});
        } catch { post(signal.aborted ? 'canceled' : 'transferError'); }
        finally { job = null; }
    }

    const state = UI.updateVisualState;
    UI.updateVisualState = function (value) {
        state.call(UI, value);
        const rfb = current();
        post('state', {value, auth:!!rfb?._huAuthFailed, key:!!rfb?._ardHostError});
    };
    const connect = UI.connect;
    UI.connect = function (...args) {
        connect.apply(UI, args);
        const rfb = current();
        if (updates?.rfb !== rfb) {
            updates?.close();
            updates = watchUpdates(rfb);
        }
        if (!rfb) return;
        configureRaw(rfb, updates?.surface);
        rfb.addEventListener('disconnect', () => {
            if (updates?.rfb === rfb) {
                updates.close();
                updates = undefined;
            }
            job?.abort();
        }, {once:true});
        rfb.addEventListener('securityfailure', () => post('authError'), {once:true});
        rfb.addEventListener('mirraconsent', e => post('consent', {value:e.detail.state}));
        rfb.addEventListener('arddisplayinfo', () => {
            if (rfb !== current()) return;
            post('displays', {items:(rfb._ardDisplays || []).slice(0,32).map(d => ({
                w:d.w, h:d.h, main:!!d.main,
            }))});
        });
    };
    window.huCommand = (name, data = {}) => {
        const rfb = current();
        switch (name) {
            case 'login': {
                if (!rfb?._rfbAppleARD || !rfb._ardHostVerified || rfb._rfbConnectionState !== 'connecting' ||
                    ![securityTypeARD, securityTypeRSATunnel].includes(rfb._rfbAuthScheme) ||
                    !document.getElementById('noVNC_credentials_dlg').classList.contains('noVNC_open')) return;
                document.getElementById('noVNC_username_input').value = data.user;
                document.getElementById('noVNC_password_input').value = data.password;
                window.huSubmitting = true;
                try { UI.setCredentials(new Event('submit')); }
                finally { window.huSubmitting = false; }
                break;
            }
            case 'audio': if (rfb) rfb.ardAudioMuted = data.muted; break;
            case 'observe':
                if (!readOnly && !job && typeof data.enabled === 'boolean') {
                    observe(data.enabled);
                    refreshCursor();
                }
                break;
            case 'disconnect': job?.abort(); UI.disconnect(); break;
            case 'mini':
                window.deskMiniState = data;
                window.dispatchEvent(new CustomEvent('deskministate', {detail:data}));
                break;
            case 'ack': ack(data.id, data.ok); break;
            case 'stats': post('stats', diagnostics(rfb, updates)); break;
            case 'display':
                if (rfb && (data.index === -1 || rfb._ardDisplays?.[data.index]))
                    rfb.ardSelectedDisplay = data.index === -1 ? null : rfb._ardDisplays[data.index].id;
                break;
            case 'cancel': job?.abort(); break;
            case 'transfer': void transfer(rfb, data); break;
            case 'local': if (canWrite(rfb)) clip.local(data); break;
            case 'remote': if (canWrite(rfb)) clip.requestRemote(); break;
            case 'sync': if (canWrite(rfb)) toggleClipboard(); break;
        }
    };
    post('loaded');
}
