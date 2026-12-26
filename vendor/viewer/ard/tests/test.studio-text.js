import { test } from 'node:test';
import { deepStrictEqual, rejects, strictEqual } from 'node:assert';
import { installStudioText } from '../studio-text.js';

function session(sent) {
    return Object.assign(new EventTarget(), {
        _rfbAppleARD: true,
        _ardEncryptionEnabled: true,
        _rfbConnectionState: 'connected',
        _asyncClipboard: {},
        _keyboard: { onkeyevent() {} },
        requestRemoteClipboard() {},
        forceClipboardPaste(text) { sent.push(text); },
    });
}

function inputFixture(t, ctrlCommand = true) {
    const keys = [];
    let focused = true;
    const rfb = session([]);
    rfb.sendKey = (...args) => keys.push(args);
    rfb._keyboard.onkeyevent = (sym, code, down, num, caps) => keys.push([sym, code, down, caps]);
    globalThis.window = Object.assign(new EventTarget(), {macdeskSettings:{}});
    globalThis.document = {hasFocus:()=>focused};
    t.after(() => {
        window.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clip = installStudioText({current:()=>rfb, sync:()=>false, ctrlCommand, notify() {}});
    clip.attach(rfb);
    return {rfb, keys, clip, key:rfb._keyboard.onkeyevent, blur:()=>{focused=false;}};
}

const switchKeys = [
    [0xffe3, 'ControlLeft', true], [32, 'Space', true],
    [32, 'Space', false], [0xffe3, 'ControlLeft', false],
];

for (const mapping of [true,false]) {
    test('Caps Lock switches once with clipboard off and Ctrl → Command ' + mapping, t => {
        const {key, keys, clip} = inputFixture(t, mapping);
        for (const down of [true,true,true,false]) key(0xffe5, 'CapsLock', down);
        deepStrictEqual(keys, switchKeys);
        strictEqual(clip.switchInputSource(), true);
        deepStrictEqual(keys, [...switchKeys, ...switchKeys]);
        key(0xffe3, 'ControlLeft', true);
        key(0xffe5, 'CapsLock', true);
        key(0xffe5, 'CapsLock', false);
        key(0xffe3, 'ControlLeft', false);
        deepStrictEqual(keys.slice(8).map(row=>row[1]), Array(2).fill(mapping?'MetaLeft':'ControlLeft'));
    });
}

test('Caps Lock never switches a read-only, inactive or unready Mac', t => {
    const {rfb, keys, key, clip, blur} = inputFixture(t);
    const attempt = () => {
        key(0xffe5, 'CapsLock', true);
        key(0xffe5, 'CapsLock', false);
        strictEqual(clip.switchInputSource(), false);
    };
    rfb.viewOnly = true; attempt();
    rfb.viewOnly = false; rfb._ardEncryptionEnabled = false; attempt();
    rfb._ardEncryptionEnabled = true; rfb._ardVirtualMediaPending = true; attempt();
    rfb._ardVirtualMediaPending = false; blur(); attempt();
    deepStrictEqual(keys, []);
});

test('local Caps does not invert normal or shifted remote letters, raw mode is available', t => {
    const {keys, key} = inputFixture(t);
    key(65, 'KeyA', true, false, true);
    key(65, 'KeyA', false);
    key(0xffe1, 'ShiftLeft', true);
    key(98, 'KeyB', true, false, true);
    key(0xffe1, 'ShiftLeft', false);
    key(98, 'KeyB', false);
    deepStrictEqual(keys.map(row=>row[0]), [97,97,0xffe1,66,0xffe1,66]);
    strictEqual(keys[0][3], null);
    window.macdeskSettings.capsLockPassthrough = true;
    key(0xffe5,'CapsLock',true,false,true);
    key(0xffe5,'CapsLock',false,false,true);
    key(65,'KeyA',true,false,true);
    deepStrictEqual(keys.slice(6), [[0xffe5,'CapsLock',true,true],[0xffe5,'CapsLock',false,true],[65,'KeyA',true,true]]);
});

test('manual panel text bypasses Windows and only a matching failed write exposes fallback text', async context => {
    const messages = [], sent = [];
    const host = Object.assign(new EventTarget(), {
        ipc: { postMessage(message) { messages.push(JSON.parse(message.slice('text-clipboard:'.length))); } },
    });
    let active = session(sent);
    globalThis.window = host;
    globalThis.document = { hasFocus: () => false };
    context.after(() => {
        host.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clipboard = installStudioText({ current: () => active, sync: () => true, notify() {} });
    clipboard.attach(active);
    const marker = '剪贴板 🪺\r\nå';
    const readPanel = clipboard.receiveText(active, new AbortController().signal, false);
    active._writeClipboard(marker);
    deepStrictEqual(await readPanel, { outcome: 'panel', text: marker });
    deepStrictEqual(messages, []);
    strictEqual(clipboard.sendText(marker), true);
    deepStrictEqual(sent, [marker]);

    active._writeClipboard('background');
    deepStrictEqual(messages, []);
    const readWindows = clipboard.receiveText(active, new AbortController().signal, true);
    active._writeClipboard(marker);
    const id = messages.at(-1).requestId;
    host.perchDeskClipboardWriteStatus('busy', false);
    host.perchDeskClipboardWriteStatus('busy', true, id);
    deepStrictEqual(await readWindows, { outcome: 'busy', text: marker });
    const written = clipboard.receiveText(active, new AbortController().signal, true);
    active._writeClipboard(marker);
    host.perchDeskClipboardWriteStatus('written', true, messages.at(-1).requestId);
    deepStrictEqual(await written, { outcome: 'written', text: null });

    const abort = new AbortController();
    const closing = clipboard.receiveText(active, abort.signal, true);
    active._writeClipboard(marker);
    const staleId = messages.at(-1).requestId;
    abort.abort();
    await rejects(closing, { name: 'AbortError' });
    const oldSession = active;
    const switching = clipboard.receiveText(active, new AbortController().signal, false);
    active = session(sent);
    clipboard.attach(active);
    await rejects(switching, { name: 'AbortError' });
    host.perchDeskClipboardWriteStatus('busy', true, staleId);
    oldSession._writeClipboard('from the closed session');
    strictEqual(messages.at(-1).kind, 'baseline');
    strictEqual(messages.at(-2).requestId, staleId);
});

test('oversized automatic replies are quiet and manual reads fail without replacing the clipboard', async context => {
    const messages = [], notices = [];
    const rfb = session([]);
    globalThis.window = Object.assign(new EventTarget(), {
        ipc: { postMessage(message) { messages.push(message); } },
    });
    globalThis.document = { hasFocus: () => true };
    context.after(() => {
        window.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clip = installStudioText({current: () => rfb, sync: () => true, notify: text => notices.push(text)});
    clip.attach(rfb);
    const error = new Error('too large');
    rfb._perchClipboardTooLarge(error, false);
    deepStrictEqual(notices, []);
    const panel = clip.receiveText(rfb, undefined, false);
    rfb._perchClipboardTooLarge(error, false);
    await rejects(panel, /too large/);
    clip.requestRemote();
    rfb._perchClipboardTooLarge(error, false);
    deepStrictEqual(notices, ['too large']);
    const largeText = clip.receiveText(rfb, undefined, true);
    rfb._writeClipboard('x'.repeat(1024 * 1024 + 1));
    await rejects(largeText, /超过|limit|size/i);
    const next = clip.receiveText(rfb, undefined, false);
    rfb._writeClipboard('after');
    deepStrictEqual(await next, {outcome:'panel', text:'after'});
    deepStrictEqual(messages, []);
});

for (const mode of ['pause', 'blur', 'resume', 'switch', 'manual', 'timeout']) {
    test('clipboard in flight: ' + mode, async context => {
        const messages = [], sent = [], keys = [];
        let focused = true, enabled = true, active = session(sent);
        globalThis.window = Object.assign(new EventTarget(), {
            ipc: { postMessage(message) { messages.push(JSON.parse(message.slice('text-clipboard:'.length))); } },
        });
        globalThis.document = { hasFocus: () => focused };
        context.after(() => {
            window.dispatchEvent(new Event('pagehide'));
            delete globalThis.window;
            delete globalThis.document;
        });
        active._keyboard.onkeyevent = (_, code, down) => keys.push([code,down]);
        const clip = installStudioText({ current: () => active, sync: () => enabled, ctrlCommand: true, notify() {} });
        clip.attach(active);
        if (mode === 'timeout') {
            for (const [key, down] of [['ControlLeft',true],['KeyV',true],['KeyV',false],['ControlLeft',false]])
                active._keyboard.onkeyevent(0,key,down);
            await new Promise(resolve => setTimeout(resolve, 540));
            deepStrictEqual(keys, [['MetaLeft',true],['MetaLeft',false]]);
            deepStrictEqual(sent, []);
            return;
        }
        if (mode === 'manual') enabled = false;
        const job = clip.sendLocal(mode === 'manual');
        if (mode === 'pause') enabled = false;
        if (mode === 'blur') focused = false;
        if (mode === 'resume') { enabled = false; clip.invalidate(); enabled = true; }
        if (mode === 'switch') { active = session(sent); clip.attach(active); }
        window.perchDeskClipboardResult({id:messages[0].id,sequence:3,text:'test'});
        await job;
        deepStrictEqual(sent, mode === 'manual' ? ['test'] : []);
    });
}

for (const toMac of [false,true]) for (const toWindows of [false,true]) {
    test(`clipboard directions send=${toMac} receive=${toWindows}`, async t => {
        const sent = [], messages = [], received = [];
        let enabled = true, sequence = 1;
        const rfb = session(sent);
        globalThis.window = Object.assign(new EventTarget(), {
            ipc:{postMessage(raw) {
                const message = JSON.parse(raw.slice('text-clipboard:'.length));
                messages.push(message);
                if (message.kind === 'write') received.push(message.text);
            }},
        });
        globalThis.document = {hasFocus:()=>true};
        t.after(() => {
            window.dispatchEvent(new Event('pagehide'));
            delete globalThis.window;
            delete globalThis.document;
        });
        const clip = installStudioText({current:()=>rfb,sync:()=>enabled,toMac,toWindows,notify() {}});
        clip.attach(rfb);
        const copy = async text => {
            const n = messages.length;
            const work = clip.sendLocal(false);
            if (toMac || toWindows) {
                const msg = messages[n];
                strictEqual(msg.observe,!toMac);
                window.perchDeskClipboardResult({id:msg.id,sequence:++sequence,text});
            }
            strictEqual(await work,toMac);
        };
        for (let i=0;i<100;i++) {
            const text = i===99 ? '长'.repeat(300000) : '中文 🚀\r\n\r\n\tlet n = '+Math.floor(i/2);
            await copy(text);
            strictEqual(rfb._perchRemoteChanged(),toWindows);
            rfb._writeClipboard(text+' B');
            if (toMac) strictEqual(sent.at(-1)===text,true);
            if (toWindows) strictEqual(received.at(-1)===text+' B',true);
        }
        strictEqual(sent.length,toMac?100:0);
        strictEqual(received.length,toWindows?100:0);
        strictEqual(rfb._perchAcceptImage(),toWindows);
        strictEqual(rfb._perchCanSend(),toMac);
        enabled = false;
        clip.resetSync();
        strictEqual(await clip.sendLocal(false),false);
        strictEqual(rfb._perchRemoteChanged(),false);
        rfb._writeClipboard('paused');
        enabled = true;
        clip.resetSync();
        rfb._writeClipboard('stale');
        strictEqual(received.length,toWindows?100:0);
        rfb._perchRemoteChanged();
        rfb._writeClipboard('after');
        strictEqual(received.length,toWindows?101:0);
    });
}

test('a pending paste and queued key never move to a replacement session', async t => {
    const sent = [], events = [], messages = [];
    let active = session(sent);
    active._keyboard.onkeyevent = (_,code) => events.push(code);
    globalThis.window = Object.assign(new EventTarget(), {ipc:{postMessage:m=>messages.push(m)}});
    globalThis.document = {hasFocus:()=>true};
    t.after(() => {
        window.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clip = installStudioText({current:()=>active,sync:()=>true,ctrlCommand:true,notify() {}});
    clip.attach(active);
    for (const key of ['ControlLeft','KeyV','KeyB']) active._keyboard.onkeyevent(0,key,true);
    await Promise.resolve();
    strictEqual(messages.length,1);
    active = session(sent);
    clip.attach(active);
    window.perchDeskClipboardResult({id:1,sequence:2,text:'late'});
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(sent,[]);
    deepStrictEqual(events,['MetaLeft']);
});

function copyFixture(t, {ctrlCommand = true, toWindows = true, toMac = true} = {}) {
    t.mock.timers.enable({apis:['setTimeout','setInterval']});
    const keys = [], ipc = [], pulls = [], sent = [], notices = [];
    let focused = true, enabled = true;
    const rfb = session(sent);
    let current = rfb;
    rfb.requestRemoteClipboard = () => pulls.push('request');
    rfb._keyboard.onkeyevent = (_,code,down) => keys.push([code,down]);
    globalThis.window = Object.assign(new EventTarget(), {
        ipc: { postMessage(raw) { ipc.push(JSON.parse(raw.slice('text-clipboard:'.length))); } },
    });
    globalThis.document = {hasFocus:()=>focused};
    t.after(() => {
        window.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clip = installStudioText({current:()=>current,sync:()=>enabled,ctrlCommand,toWindows,toMac,notify:m=>notices.push(m)});
    clip.attach(rfb);
    function press(code='KeyC', ctrlFirst=false) {
        const key = rfb._keyboard.onkeyevent;
        const symbol = code === 'KeyC' ? 99 : 120;
        key(0xffe3,'ControlLeft',true);
        key(symbol,code,true);
        if (ctrlFirst) key(0xffe3,'ControlLeft',false);
        key(symbol,code,false);
        if (!ctrlFirst) key(0xffe3,'ControlLeft',false);
    }
    return {clip,rfb,keys,ipc,pulls,press,sent,notices,
        writes:()=>ipc.filter(m=>m.kind==='write'),
        blur(){ focused=false; window.dispatchEvent(new Event('blur')); },
        change(){ if (rfb._perchRemoteChanged()) rfb.requestRemoteClipboard(); },
        replace(){ current=session([]); clip.attach(current); },
        pause(){ enabled=false; clip.resetSync(); enabled=true; clip.resetSync(); },
    };
}

for (const code of ['KeyC','KeyX']) for (const ctrlFirst of [true,false]) {
    test(code+' finishes the foreground copy after blur, Ctrl released first='+ctrlFirst, t => {
        const f=copyFixture(t);
        f.press(code,ctrlFirst);
        f.blur();
        f.change();
        f.rfb._writeClipboard('新文本');
        strictEqual(f.writes().length,1);
        const [written]=f.writes();
        strictEqual(written.force,false);
        strictEqual(written.text,'新文本');
        strictEqual(written.requestId,f.ipc.find(m=>m.kind==='copy').id);
        window.perchDeskClipboardWriteStatus('written',false,written.requestId);
        f.change();
        f.rfb._writeClipboard('unrelated background text');
        t.mock.timers.tick(2500);
        strictEqual(f.writes().length,1);
        strictEqual(f.pulls.length,1);
        strictEqual(f.ipc.some(m=>m.kind==='read'),false);
        deepStrictEqual(f.keys.slice(0,2),[['MetaLeft',true],[code,true]]);
        strictEqual(f.keys.length,4);
    });
}

test('a delayed reply survives blur after a change notice, without a duplicate pull', t => {
    const f=copyFixture(t);
    f.press();
    f.change();
    f.blur();
    t.mock.timers.tick(300);
    f.rfb._writeClipboard('result');
    strictEqual(f.pulls.length,1);
    strictEqual(f.writes().length,1);
});

test('without a Mac change notice a single copy pull survives blur and early Ctrl release', t => {
    const f=copyFixture(t,{toMac:false});
    f.press('KeyC',true);
    f.blur();
    f.rfb._writeClipboard('late poll before the new request');
    strictEqual(f.writes().length,0);
    t.mock.timers.tick(280);
    strictEqual(f.pulls.length,1);
    f.rfb._writeClipboard('new');
    deepStrictEqual(f.writes().map(m=>m.text),['new']);
});

for (const how of ['timeout','disconnect','reconnect','pause','closed','inactive','viewOnly','noMapping','noReceive','shift','tooLarge']) {
    test('no background write for '+how, t => {
        const f=copyFixture(t,{ctrlCommand:how!=='noMapping',toWindows:how!=='noReceive'});
        if (how==='inactive') f.blur();
        if (how==='viewOnly') f.rfb.viewOnly=true;
        if (how==='shift') f.rfb._keyboard.onkeyevent(0xffe1,'ShiftLeft',true);
        f.press();
        f.blur();
        if (how==='timeout') t.mock.timers.tick(3000);
        if (how==='disconnect') f.rfb.dispatchEvent(new Event('disconnect'));
        if (how==='reconnect') f.replace();
        if (how==='pause') f.pause();
        if (how==='closed') window.dispatchEvent(new Event('pagehide'));
        if (how==='tooLarge') f.rfb._perchClipboardTooLarge(new Error('large'),false);
        f.change();
        f.rfb._writeClipboard('should be ignored');
        strictEqual(f.writes().length,0);
        strictEqual(f.rfb._perchAcceptImage(),false);
    });
}

test('a busy copy can retry briefly but a newer Windows copy or Ctrl+C supersedes it', t => {
    const f=copyFixture(t);
    f.press();
    f.change();
    f.rfb._writeClipboard('first');
    const first=f.writes()[0].requestId;
    window.perchDeskClipboardWriteStatus('busy',false,first);
    t.mock.timers.tick(100);
    strictEqual(f.writes().length,2);
    window.perchDeskClipboardWriteStatus('busy',false,first);
    f.press();
    f.blur();
    f.change();
    f.rfb._writeClipboard('second');
    const second=f.writes().at(-1).requestId;
    strictEqual(second!==first,true);
    window.perchDeskClipboardWriteStatus('local-changed',false,second);
    t.mock.timers.tick(2500);
    deepStrictEqual(f.writes().map(m=>m.text),['first','first','second']);
});

for (const localChanged of [false,true]) {
    test('immediate Cmd+V respects the newer clipboard, Windows changed='+localChanged, async t => {
        const f=copyFixture(t);
        f.press();
        const copy=f.ipc.find(m=>m.kind==='copy');
        const key=f.rfb._keyboard.onkeyevent;
        key(0xffe3,'ControlLeft',true);
        key(118,'KeyV',true);
        key(118,'KeyV',false);
        key(0xffe3,'ControlLeft',false);
        await Promise.resolve();
        const read=f.ipc.find(m=>m.kind==='read');
        strictEqual(read.copyId,copy.id);
        window.perchDeskClipboardResult({id:read.id,remote:!localChanged,
            sequence:localChanged ? 52 : 51,text:localChanged ? 'new local' : null});
        await new Promise(resolve=>setImmediate(resolve));
        deepStrictEqual(f.sent,localChanged ? ['new local'] : []);
        deepStrictEqual(f.keys.slice(-4),[['MetaLeft',true],['KeyV',true],['KeyV',false],['MetaLeft',false]]);
    });
}

test('copy retries are finite and persistent contention is reported', t => {
    const f=copyFixture(t);
    f.press();
    f.change();
    f.rfb._writeClipboard('copy');
    const id=f.writes()[0].requestId;
    for (let attempt=0;attempt<4;attempt++) {
        window.perchDeskClipboardWriteStatus('busy',false,id);
        t.mock.timers.tick(135);
    }
    strictEqual(f.writes().length,4);
    strictEqual(f.notices.length,1);
    f.blur();
    f.change();
    f.rfb._writeClipboard('background text');
    strictEqual(f.writes().length,4);
});
