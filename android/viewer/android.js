// Android session adapter. Protocol and reconnect decisions stay in the shared viewer.
import { installInput } from './input.js';
import { installMedia } from './media.js';
import { uploadFile, downloadFile } from './ard/mirra-transfer.js';
import { securityTypeARD, securityTypeRSATunnel } from './ard/ard-constants.js';
import { usable, ack, pickedFile, sendBlob } from './clipboard.js';
export { clipboard } from './clipboard.js';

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

function diagnostics(rfb) {
    const hp = rfb?._ardHp;
    const pipe = hp?.stats?.pipeline;
    const net = hp?.stats?.network?.video || [];
    const video = hp?.video;
    const rendered = hp?._sink?.stats;
    const playback = hp?._audio?._sink?.playbackStats;
    const current = rendered && performance.now() - rendered.surfaceAt < 1500;
    return {
        width:video?.width || rfb?._fbWidth || 0,
        height:video?.height || rfb?._fbHeight || 0,
        codec:video?.codec || 'standard',
        decoder:hp?._sink?.stats?.decoder || '',
        audio:!!hp?.audioReady, encrypted:!!rfb?._ardEncryptionEnabled,
        fps:pipe?.ms > 0 ? Math.round(1000 * pipe.commits / pipe.ms) : 0,
        surfaceHz:current ? rendered.surfaceHz : 0, surfaceP95Ms:current ? rendered.surfaceP95Ms : 0,
        audioQueueMs:playback?.queuedMs, audioUnderruns:playback?.underruns,
        adaptiveLevel:hp?.stats?.adaptiveLevel || 0,
        submitToCommitP95Ms:current ? rendered.submitToCommitP95Ms : undefined,
        backlog:pipe?.backlog || 0, drops:pipe?.dropped || 0,
        lost:net.reduce((n, s) => n + (s.lost || 0), 0),
        packets:hp?.stats?.videoPackets || 0, reduced:!!rfb?._huReducedColor,
    };
}

export function install(UI, readOnly, clip, toggleClipboard, observe) {
    const post = window.Hu.post;
    const current = () => UI.rfb;
    const canWrite = rfb => !readOnly && current() === rfb && usable(rfb);
    installMedia(UI);
    installInput(UI, {beforePaste:clip.beforePaste, beforeCopy:clip.beginCopy});
    let job;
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
        if (!rfb) return;
        // RAW is encoding 0. Avoid one WebView canvas upload per scanline,
        // while keeping each decoded stripe at or below 256 KiB.
        const raw = rfb._decoders?.[0];
        if (raw) raw.maxBlitPixels = 65536;
        rfb.addEventListener('disconnect', () => job?.abort(), {once:true});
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
                if (!readOnly && !job && typeof data.enabled === 'boolean') observe(data.enabled);
                break;
            case 'disconnect': job?.abort(); UI.disconnect(); break;
            case 'mini':
                window.deskMiniState = data;
                window.dispatchEvent(new CustomEvent('deskministate', {detail:data}));
                break;
            case 'ack': ack(data.id, data.ok); break;
            case 'stats': post('stats', diagnostics(rfb)); break;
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
