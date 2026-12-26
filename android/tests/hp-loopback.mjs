// Run from Rust's high_performance_loopback test. The relay URL is supplied
// over a private pipe. Only the fixture's random port and counters go back.
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

const requireTest = (ok, stage) => { if (!ok) throw new Error(stage); };
const stripes = process.argv[2] === '4' ? 4 : 1;
const size = process.env.HU_HP_SIZE ?? '1920x1080';
const [width, height] = size.split('x').map(Number);
// Cargo prepends DLL lookup paths on Windows. Skip Store execution aliases
// so CreateProcess starts the same interpreter used for the other fixtures.
const python = process.env.HU_PYTHON || (process.platform === 'win32' &&
    process.env.PATH.split(';').filter(p => p && !/WindowsApps/i.test(p))
        .map(p => join(p, 'python.exe')).find(existsSync)) || 'python';
const peer = spawn(python, [
    '-B', fileURLToPath(new URL('hp_fixture.py', import.meta.url)), '--once', '--ephemeral',
    '--direct', '--seconds', '10', '--size', size, '--stripes', String(stripes),
], { windowsHide:true, stdio:['ignore','pipe','inherit'] });
const lines = createInterface({input:peer.stdout})[Symbol.asyncIterator]();
const deadline = setTimeout(() => { peer.kill(); process.exit(3); }, 20000);
let stage = 'start';
async function run() {
    const ready = JSON.parse((await lines.next()).value);
    requireTest(ready.ready && ready.port && !ready.bridge, stage);
    process.stdout.write(String(ready.port) + '\n');
    let base = '';
    for await (const part of process.stdin) base += part;
    base = base.trim();
    requireTest(/^http:\/\/127\.0\.0\.1:\d+\/[0-9a-f]{32}\/$/.test(base), stage);
    const {origin} = new URL(base);
    const ws = base.replace(/^http:/, 'ws:');
    const headers = {Origin:origin};
    stage = 'viewer-import';
    Object.assign(globalThis, {
        window:globalThis, Hu:{}, ipc:{postMessage() {}}, addEventListener() {}, MutationObserver:class {},
        document:{
            documentElement:{}, body:{appendChild(el) { el.parentNode = this; }, removeChild() {}},
            createElement() { return {style:{}, appendChild() {}, offsetWidth:1}; },
            addEventListener() {}, removeEventListener() {}, getElementById() { return null; },
        },
    });
    const {default:RFB} = await import('../../vendor/viewer/noVNC/core/rfb.js');
    const {default:Websock} = await import('../../vendor/viewer/noVNC/core/websock.js');
    const {HpSession} = await import('../../vendor/viewer/ard/hp/session.js');
    const {AudioPipeline} = await import('../../vendor/viewer/ard/hp/audio.js');
    await import('../../vendor/viewer/ard/ard-patch.js');
    const pictures = [];
    let pcm = 0, problem = false, active;
    // Use the production RFB state machine, media negotiation, SRTP relay,
    // H.264 assembler and AAC decoder. Only the hardware outputs are absent.
    const original = HpSession.prototype.start;
    HpSession.prototype.start = function (options) {
        active = this;
        this._WebSocket = class {
            constructor(url, protocols) { return new WebSocket(url, {protocols, headers}); }
        };
        this._createSink = opts => ({
            close() {}, stats:{}, backlog:0,
            push(picture) {
                if (picture.codec !== 'h264' || picture.don !== pictures.length ||
                    picture.stripe !== picture.don % stripes ||
                    picture.frame !== Math.floor(picture.don / stripes)) problem = true;
                pictures.push(Buffer.from(picture.data));
                if (pictures.length === stripes) opts.onFirstFrame();
            },
        });
        this._createAudio = () => AudioPipeline.create({createSink:async () => ({
            close() {},
            push(left, right) {
                if (left.length !== 480 || right.length !== 480 ||
                    left.some(v => v !== 0) || right.some(v => v !== 0)) problem = true;
                pcm++;
            },
        })});
        return original.call(this, options);
    };
    async function request(path, body) {
        const result = await fetch(base + path, {method:'POST', headers, body});
        requireTest(result.ok, 'relay-request');
        return result;
    }
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _sock:new Websock(), _listeners:new Map(), _rfbConnectionState:'connecting',
        _rfbInitState:'ProtocolVersion', _rfbRSAAESAuthenticationState:null,
        _rfbCredentials:{username:'fixture', password:'fixture-pass'},
        _ardVerifyHost:der => request('host-identity', der),
        _ardVirtualLogin:2, _mirraWindowsViewer:true, _ardRequireVirtual:true, _ardRequireHighPerf:true,
        _ardQualityPreset:'highperf', _ardHpAllowed:true, _ardHpMediaUrl:ws+'media',
        _ardHpDisplay:{width, height, scale:1}, _ardVideoCodecs:['h264'],
        _ardHpOnState() {}, _flushing:false, _canvas:{style:{}}, _viewOnly:false,
        _keyboard:{grab() {}}, _asyncClipboard:{grab() {}},
        _resize(w, h) { this._fbWidth = w; this._fbHeight = h; },
        _disconnect() { this._sock.close(); }, _writeClipboard() {},
        _decoders:{}, _FBU:{rects:0, encoding:null},
        _display:{pending:() => false, flip() {}, absX:x => x, absY:y => y},
    });
    stage = 'wire';
    const wire = new WebSocket(ws + 'wire', {protocols:['binary'], headers});
    rfb._sock.attach(wire);
    rfb._sock.on('message', () => rfb._handleMessage());
    let start;
    for (let i = 0; i < 800; i++) {
        await delay(10);
        if (active?.state === 'streaming' && !start) start = performance.now();
        if (start && performance.now() - start > 1400 && pcm >= 75) break;
        if (wire.readyState === WebSocket.CLOSED || active?.state === 'failed') break;
    }
    stage = 'full-encryption';
    requireTest(rfb._ardEncryptionEnabled && rfb._ardHostVerified, stage);
    stage = 'virtual-display';
    requireTest(rfb._ardReportedVirtual && rfb._ardVirtualDisplayAsked, stage);
    stage = 'hp-session';
    requireTest(active?.state === 'streaming' && active._ws.protocol === 'ard-media-native-v2', stage);
    stage = 'video';
    requireTest(active.video.width === width && active.video.height === height &&
                active.video.stripes === stripes && pictures.length > 60*stripes &&
                active.stats.keyPictures >= 2 && !problem, stage);
    stage = 'audio';
    const frames = active._audio?.stats.frames;
    requireTest(frames > 75 && pcm === frames && active._audio.stats.concealed === 0, stage);
    stage = 'relay-stats';
    const stats = await (await request('media-stats')).json();
    requireTest(stats.audioPackets >= pcm && stats.videoPackets > pictures.length &&
                stats.rejected === 0 && stats.errors === 0 && active.stats.authFailures === 0, stage);
    active.close();
    rfb._rfbConnectionState = 'disconnected';
    wire.close();
    stage = 'feedback';
    const observed = JSON.parse((await lines.next()).value);
    requireTest(!observed.error && observed.encrypted &&
                observed.requestedStripes.join(',') === (stripes === 4 ? '1,4' : '1') &&
                observed.stripes === stripes && observed.rejectedFeedback === 0 && observed.videoFeedback >= 60 &&
                observed.audioFeedback > 0 && observed.acks >= 60*stripes && observed.rateReports >= 10, stage);
    if (peer.exitCode === null) await once(peer, 'exit');
    requireTest(peer.exitCode === 0, stage);
    stage = 'video-decode';
    const probe = spawnSync('ffmpeg', ['-v','error','-xerror','-f','h264','-framerate',String(60*stripes),
        '-i','pipe:0','-vf','crop=72:128:0:0,scale=32:18','-pix_fmt','rgb24','-fps_mode','passthrough',
        '-f','rawvideo','pipe:1'], {
        input:Buffer.concat(pictures), windowsHide:true, timeout:5000, maxBuffer:8*1024*1024,
    });
    requireTest(probe.status === 0 && probe.stdout.length === pictures.length*32*18*3, stage);
    // The fixture has a different left-edge marker on each band.
    for (const [i, color] of [[255,0,0],[255,255,0],[0,128,0],[0,0,255]].slice(0, stripes).entries()) {
        const offset = i*32*18*3;
        requireTest(color.every((v, j) => Math.abs(probe.stdout[offset+j]-v) < 75), stage);
    }
    process.stdout.write(JSON.stringify({pictures:pictures.length, audioFrames:frames,
        feedback:observed.videoFeedback + observed.audioFeedback, batches:stats.batches}) + '\n');
}

function fail(error) {
    const name = error?.name?.match(/^[a-zA-Z]+$/)?.[0] || 'Error';
    const code = String(error?.code ?? '').match(/^[A-Z_0-9]*$/)?.[0] || '';
    const pos = String(error?.stack || '').match(/hp-loopback\.mjs:(\d+)/)?.[1] || '';
    process.stderr.write('Synthetic HP failure at ' + stage + ' (' + name + ' ' + code + ' ' + pos + ')\n');
    peer.kill();
    process.exit(1);
}
process.on('uncaughtException', fail);
process.on('unhandledRejection', fail);
run().then(() => { clearTimeout(deadline); process.exit(0); }, fail);
