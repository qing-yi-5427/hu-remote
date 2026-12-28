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

function inputFixture(t, ctrlCommand, modifierLayout) {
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
    const clip = installStudioText({current:()=>rfb, sync:()=>false, ctrlCommand, modifierLayout, notify() {}});
    clip.attach(rfb);
    return {rfb, keys, clip, key:rfb._keyboard.onkeyevent, blur:()=>{focused=false;}};
}

const switchKeys = [
    [0xffe3, 'ControlLeft', true], [32, 'Space', true],
    [32, 'Space', false], [0xffe3, 'ControlLeft', false],
];

const physical = ['Control','Meta','Alt'];
const mac = {c:['Control',0xffe3], m:['Meta',0xffeb], o:['Alt',0xffe9]};
const layoutCases = [
    ...['cmo','com','mco','moc','ocm','omc'].map(layout=>[layout, false, layout]),
    ['mmo', false, 'mco'], ['mom', false, 'moc'],
    [undefined, undefined, 'mco'], [undefined, true, 'mco'], [undefined, false, 'cmo'],
    ['mmc', true, 'mco'], ['mmm', false, 'cmo'],
];

for (const [layout, ctrlCommand, roles] of layoutCases) {
    test(layout+' Ctrl switch '+ctrlCommand+' maps both sides to '+roles+' and preserves direct Mac actions', t => {
        const {key, keys, clip} = inputFixture(t, ctrlCommand, layout);
        for (const [i, source] of physical.entries()) for (const side of ['Left','Right']) {
            const [name, sym] = mac[roles[i]];
            const expected = [sym + Number(side === 'Right'), name + side];
            key(0, source+side, true);
            key(0, source+side, true);
            key(0, source+side, false);
            deepStrictEqual(keys.splice(0), [[...expected,true,null],[...expected,false,null]]);
        }
        key(0xffe5, 'CapsLock', true);
        key(0xffe5, 'CapsLock', false);
        clip.switchInputSource();
        deepStrictEqual(keys, [...switchKeys, ...switchKeys]);
    });
}

test('migrated mmo sends distinct Ctrl and Win targets with independent releases', t => {
    const {key, keys} = inputFixture(t, true, 'mmo');
    key(0xffe3, 'ControlLeft', true);
    key(0xffeb, 'MetaLeft', true);
    key(0xffe3, 'ControlLeft', false);
    key(0xffe4, 'ControlRight', true);
    key(0xffeb, 'MetaLeft', false);
    key(0xffe4, 'ControlRight', false);
    deepStrictEqual(keys, [
        [0xffeb,'MetaLeft',true,null], [0xffe3,'ControlLeft',true,null],
        [0xffeb,'MetaLeft',false,null], [0xffec,'MetaRight',true,null],
        [0xffe3,'ControlLeft',false,null], [0xffec,'MetaRight',false,null],
    ]);
});

test('standard RFB preserves physical keys and lock state even with an explicit layout', t => {
    const {rfb, key, keys} = inputFixture(t, true, 'moc');
    rfb._rfbAppleARD = false;
    key(0xffe3, 'ControlLeft', true, false, true);
    key(0xffea, 'AltRight', true, false, true);
    key(0xffea, 'AltRight', false, false, true);
    key(0xffe3, 'ControlLeft', false, false, true);
    deepStrictEqual(keys, [[0xffe3,'ControlLeft',true,true],[0xffea,'AltRight',true,true],
        [0xffea,'AltRight',false,true],[0xffe3,'ControlLeft',false,true]]);
});

test('Windows noVNC merges AltGr and releases remapped modifiers on blur', async t => {
    const {key, keys} = inputFixture(t, true, 'com');
    t.mock.getter(globalThis, 'navigator', () => ({platform:'Win32', userAgent:'Windows'}));
    globalThis.MutationObserver = class {};
    t.after(() => { delete globalThis.MutationObserver; });
    Object.assign(document, {
        documentElement:{}, body:{appendChild(node) { node.parentNode = this; }, removeChild() {}},
        createElement:() => ({style:{}, appendChild() {}, offsetWidth:1}),
    });
    const {default:Keyboard} = await import('../../noVNC/core/input/keyboard.js');
    const keyboard = new Keyboard(new EventTarget());
    keyboard.onkeyevent = key;
    keyboard.grab();
    const press = (code, key, timeStamp) => keyboard._handleKeyDown({
        code, key, timeStamp, location:code.endsWith('Right') ? 2 : 1,
        getModifierState:()=>false, stopPropagation() {}, preventDefault() {},
    });
    press('ControlLeft','Control',5);
    press('AltRight','Alt',6);
    window.dispatchEvent(new Event('blur'));
    press('AltRight','Alt',150);
    window.dispatchEvent(new Event('blur'));
    keyboard.ungrab();
    deepStrictEqual(keys, [[0xfe03,'AltRight',true,null],[0xfe03,'AltRight',false,null],
        [0xffec,'MetaRight',true,null],[0xffec,'MetaRight',false,null]]);
});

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
                active._keyboard.onkeyevent(key === 'KeyV' ? 118 : 0xffe3,key,down);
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
    for (const [key,sym] of [['ControlLeft',0xffe3],['KeyV',118],['KeyB',98]])
        active._keyboard.onkeyevent(sym,key,true);
    await Promise.resolve();
    strictEqual(messages.length,1);
    active = session(sent);
    clip.attach(active);
    window.perchDeskClipboardResult({id:1,sequence:2,text:'late'});
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(sent,[]);
    deepStrictEqual(events,['MetaLeft']);
});

function copyFixture(t, {ctrlCommand, modifierLayout, toWindows = true, toMac = true, decode} = {}) {
    t.mock.timers.enable({apis:['setTimeout','setInterval']});
    const keys = [], ipc = [], pulls = [], sent = [], notices = [];
    let focused = true, enabled = true;
    const rfb = session(sent);
    let current = rfb;
    if (decode) rfb._ardHandleServerClipboard = decode;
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
    const clip = installStudioText({current:()=>current,sync:()=>enabled,ctrlCommand,modifierLayout,
        toWindows,toMac,notify:m=>notices.push(m)});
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
        refocus(){ focused=true; },
        change(){ if (rfb._perchRemoteChanged()) rfb.requestRemoteClipboard(); },
        replace(){ current=session([]); clip.attach(current); },
        pause(){ enabled=false; clip.resetSync(); enabled=true; clip.resetSync(); },
    };
}

function chord(f, modifiers, code, sym = code.charCodeAt(3) + 32) {
    const key = f.rfb._keyboard.onkeyevent;
    for (const mod of modifiers) key(0, mod, true);
    key(sym, code, true);
    for (const mod of modifiers) key(0, mod, false);
    key(sym, code, false);
}

test('Dvorak Cmd+J/Q/K and missing keysyms on physical C/X/V never access the clipboard', async t => {
    const f = copyFixture(t, {modifierLayout:'ocm'});
    for (const [code, sym] of [['KeyC',106],['KeyX',113],['KeyV',107],['KeyV',0]]) {
        chord(f, ['AltLeft'], code, sym);
    }
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(f.ipc, []);
    deepStrictEqual(f.notices, []);
    deepStrictEqual(f.sent, []);
    strictEqual(f.keys.length, 16);
});

test('Dvorak Cmd+C/X/V sync the logical shortcuts on I/B/Period', async t => {
    const f = copyFixture(t, {modifierLayout:'ocm'});
    chord(f, ['AltLeft'], 'KeyI', 99);
    chord(f, ['AltLeft'], 'KeyB', 88);
    chord(f, ['AltLeft'], 'Period', 118);
    await Promise.resolve();
    deepStrictEqual(f.ipc.map(m=>m.kind), ['copy','copy','read']);
    const read = f.ipc.at(-1);
    strictEqual(read.copyId, f.ipc[1].id);
    window.perchDeskClipboardResult({id:read.id,sequence:1,text:'sent'});
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(f.sent, ['sent']);
    deepStrictEqual(f.keys.slice(-4), [['MetaLeft',true],['Period',true],['MetaLeft',false],['Period',false]]);
});

test('failed logical paste suppresses its own release, not a later physical KeyV', async t => {
    const f = copyFixture(t);
    chord(f, ['ControlLeft'], 'Period', 118);
    chord(f, ['ControlLeft'], 'KeyV', 107);
    await Promise.resolve();
    window.perchDeskClipboardResult({id:f.ipc[0].id,sequence:1});
    await new Promise(resolve=>setImmediate(resolve));
    strictEqual(f.notices.length, 1);
    deepStrictEqual(f.keys, [['MetaLeft',true],['MetaLeft',false],
        ['MetaLeft',true],['KeyV',true],['MetaLeft',false],['KeyV',false]]);
});

test('a failed repeat of a successful logical paste still releases the letter', async t => {
    const f = copyFixture(t);
    const key = f.rfb._keyboard.onkeyevent;
    key(0xffe3, 'ControlLeft', true);
    key(118, 'Period', true);
    key(118, 'Period', true);
    key(118, 'Period', false);
    key(0xffe3, 'ControlLeft', false);
    await Promise.resolve();
    window.perchDeskClipboardResult({id:f.ipc[0].id,sequence:1,text:'sent'});
    await new Promise(resolve=>setImmediate(resolve));
    window.perchDeskClipboardResult({id:f.ipc[1].id,sequence:2});
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(f.sent, ['sent']);
    strictEqual(f.notices.length, 1);
    deepStrictEqual(f.keys, [['MetaLeft',true],['Period',true],['Period',false],['MetaLeft',false]]);
});

for (const viewOnly of [false,true]) {
    test('Dvorak respects '+(viewOnly ? 'view-only sessions' : 'disabled clipboard directions'), async t => {
        const f = copyFixture(t, {modifierLayout:'ocm', toMac:viewOnly, toWindows:viewOnly});
        f.rfb.viewOnly = viewOnly;
        chord(f, ['AltLeft'], 'KeyI', 99);
        chord(f, ['AltLeft'], 'KeyB', 120);
        chord(f, ['AltLeft'], 'Period', 118);
        await new Promise(resolve=>setImmediate(resolve));
        deepStrictEqual(f.ipc, []);
        deepStrictEqual(f.notices, []);
    });
}

test('QEMU uses the physical position only when an XT scancode exists', async t => {
    const f = copyFixture(t);
    f.rfb._qemuExtKeyEventSupported = true;
    chord(f, ['ControlLeft'], 'KeyI', 99);
    chord(f, ['ControlLeft'], 'Period', 118);
    chord(f, ['ControlLeft'], 'KeyC', 106);
    chord(f, ['ControlLeft'], 'Unidentified', 120);
    chord(f, ['ControlLeft'], 'KeyV', 107);
    await Promise.resolve();
    deepStrictEqual(f.ipc.map(m=>m.kind), ['copy','copy','read']);
    window.perchDeskClipboardResult({id:f.ipc.at(-1).id,sequence:1,text:'sent'});
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(f.sent, ['sent']);
});

for (const [layout, ctrlCommand, roles] of layoutCases) {
    test(layout+' Ctrl switch '+ctrlCommand+' copies only with the unique Command in '+roles, t => {
        const f = copyFixture(t, {modifierLayout:layout, ctrlCommand});
        for (const code of ['KeyC','KeyX','KeyV']) chord(f, ['ControlLeft','MetaLeft'], code);
        deepStrictEqual(f.ipc, []);
        for (const [i, source] of physical.entries()) for (const side of ['Left','Right']) {
            const before = f.ipc.length;
            chord(f, [source+side], side === 'Left' ? 'KeyC' : 'KeyX');
            deepStrictEqual(f.ipc.slice(before).map(m=>m.kind), roles[i] === 'm' ? ['copy'] : []);
        }
    });
}

for (const toMac of [false,true]) for (const toWindows of [false,true]) {
    test('Alt→Command respects clipboard direction send='+toMac+' receive='+toWindows, async t => {
        const f = copyFixture(t, {modifierLayout:'ocm', ctrlCommand:false, toMac, toWindows});
        chord(f, ['AltRight'], 'KeyX');
        if (toWindows) {
            f.change();
            f.rfb._writeClipboard('from Mac');
            const write = f.writes()[0];
            strictEqual(write.requestId, f.ipc[0].id);
            window.perchDeskClipboardWriteStatus('written', false, write.requestId);
        }
        deepStrictEqual(f.ipc.map(m=>m.kind), toWindows ? ['copy','write'] : []);
        chord(f, ['AltRight'], 'KeyV');
        await Promise.resolve();
        const read = f.ipc.find(m=>m.kind === 'read');
        strictEqual(!!read, toMac);
        if (toMac) {
            strictEqual(read.force, true);
            deepStrictEqual(f.keys.slice(4), [['MetaRight',true]]);
            window.perchDeskClipboardResult({id:read.id,sequence:1,text:'from Windows'});
        }
        await new Promise(resolve=>setImmediate(resolve));
        deepStrictEqual(f.sent, toMac ? ['from Windows'] : []);
        deepStrictEqual(f.keys.slice(4), [['MetaRight',true],['KeyV',true],['MetaRight',false],['KeyV',false]]);
    });
}

test('Cmd plus another modifier and AltGr combinations pass through without clipboard traffic', t => {
    const f = copyFixture(t, {modifierLayout:'ocm'});
    const key = f.rfb._keyboard.onkeyevent;
    for (const extra of ['ShiftRight','ControlLeft','MetaRight']) {
        for (const code of ['KeyC','KeyX','KeyV']) chord(f, ['AltLeft',extra], code);
    }
    for (const sym of [0xfe03, 0xff7e]) {
        key(sym, 'AltRight', true);
        chord(f, [], 'KeyC');
        chord(f, [], 'KeyV');
        key(0xffea, 'AltRight', false);
        deepStrictEqual(f.keys.slice(-6), [['AltRight',true],['KeyC',true],['KeyC',false],
            ['KeyV',true],['KeyV',false],['AltRight',false]]);
    }
    deepStrictEqual(f.ipc, []);
    strictEqual(f.keys.length, 9*6+12);
});

test('a blocked modifier press cannot arm clipboard sync after the session becomes ready', t => {
    const f = copyFixture(t, {modifierLayout:'cmo'});
    const key = f.rfb._keyboard.onkeyevent;
    f.rfb._ardVirtualMediaPending = true;
    key(0xffeb,'MetaLeft',true);
    f.rfb._ardVirtualMediaPending = false;
    chord(f, [], 'KeyC');
    key(0xffeb,'MetaLeft',false);
    deepStrictEqual(f.ipc, []);
    chord(f, ['MetaLeft'], 'KeyC');
    deepStrictEqual(f.ipc.map(m=>m.kind), ['copy']);
});

test('disconnect cancels a Win→Command paste and invalidates queued keys and late replies', async t => {
    const f = copyFixture(t, {modifierLayout:'cmo'});
    chord(f, ['MetaLeft'], 'KeyV');
    chord(f, ['MetaLeft'], 'KeyC');
    await Promise.resolve();
    const [copy, read] = f.ipc;
    strictEqual(copy.kind, 'copy');
    strictEqual(read.kind, 'read');
    strictEqual(read.copyId, undefined); // a paste never borrows the next copy
    f.rfb.dispatchEvent(new Event('disconnect'));
    window.perchDeskClipboardResult({id:read.id,sequence:2,text:'stale'});
    await new Promise(resolve=>setImmediate(resolve));
    t.mock.timers.tick(200);
    deepStrictEqual(f.ipc.map(m=>m.kind), ['copy','read']);
    strictEqual(f.pulls.length, 0);
    deepStrictEqual(f.keys, [['MetaLeft',true]]);
    deepStrictEqual(f.notices, []);
    deepStrictEqual(f.sent, []);
});

test('a queued paste releases Command on Ctrl after migrating mmo and losing focus', async t => {
    const f = copyFixture(t, {modifierLayout:'mmo'});
    chord(f, ['ControlLeft'], 'KeyV');
    await Promise.resolve();
    const [read] = f.ipc;
    strictEqual(read.kind, 'read');
    f.blur();
    window.perchDeskClipboardResult({id:read.id,sequence:2,text:'stale'});
    await new Promise(resolve=>setImmediate(resolve));
    deepStrictEqual(f.keys, [['MetaLeft',true],['MetaLeft',false]]);
    deepStrictEqual(f.sent, []);
});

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

for (const loseFocus of [true, false]) {
    test('copy queued behind a paste reserves its sequence on keydown, blur='+loseFocus, async t => {
        const f = copyFixture(t);
        chord(f, ['ControlLeft'], 'KeyV');
        await Promise.resolve();
        const read = f.ipc.find(m=>m.kind==='read');
        f.press();
        const copy = f.ipc.find(m=>m.kind==='copy');
        strictEqual(f.keys.some(([code])=>code==='KeyC'), false);
        if (loseFocus) f.blur();
        f.change(); // may still refer to the paste, not to the queued copy
        t.mock.timers.tick(200);
        strictEqual(f.pulls.length, 0);
        window.perchDeskClipboardResult({id:read.id, sequence:42, text:'paste'});
        await new Promise(resolve=>setImmediate(resolve));
        deepStrictEqual(f.sent, loseFocus ? [] : ['paste']);
        deepStrictEqual(f.keys.slice(-4), [['MetaLeft',true],['KeyC',true],['KeyC',false],['MetaLeft',false]]);
        t.mock.timers.tick(160);
        strictEqual(f.pulls.length, 1);
        f.rfb._writeClipboard('copied');
        deepStrictEqual(f.writes(), [{kind:'write', text:'copied', force:false, requestId:copy.id}]);
        window.perchDeskClipboardWriteStatus('local-changed', false, copy.id);
        t.mock.timers.tick(300);
        strictEqual(f.writes().length, 1);
    });
}

for (const old of ['notification', 'poll', 'copy']) {
    test('an earlier '+old+' reply cannot take the next copy ID after blur', t => {
        const f = copyFixture(t);
        if (old==='copy') f.press();
        if (old==='poll') f.clip.requestRemote(f.rfb, false);
        else f.change();
        f.press();
        const id = f.ipc.at(-1).id;
        f.blur();
        if (old!=='copy') f.change();
        t.mock.timers.tick(170);
        f.rfb._writeClipboard('previous');
        t.mock.timers.tick(75);
        deepStrictEqual(f.writes(), []);
        strictEqual(f.pulls.length, 2);
        f.rfb._writeClipboard('current');
        deepStrictEqual(f.writes(), [{kind:'write', text:'current', force:false, requestId:id}]);
        t.mock.timers.tick(500);
        strictEqual(f.pulls.length, 2);
    });
}

test('duplicate Mac notifications cannot multiply the background read', t => {
    const f = copyFixture(t);
    f.press();
    f.blur();
    f.change();
    f.change();
    t.mock.timers.tick(200);
    strictEqual(f.pulls.length, 1);
});

test('the queued copy does not restart its 1800 ms window after blur', async t => {
    const f = copyFixture(t);
    chord(f, ['ControlLeft'], 'KeyV');
    await Promise.resolve();
    f.press();
    t.mock.timers.tick(300);
    f.blur();
    await new Promise(resolve=>setImmediate(resolve));
    t.mock.timers.tick(1501);
    strictEqual(f.pulls.length, 1);
    f.refocus();
    f.rfb._writeClipboard('expired');
    deepStrictEqual(f.writes(), []);
});

test('an older local poll cannot cancel a queued foreground copy', async t => {
    const f = copyFixture(t);
    window.dispatchEvent(new Event('focus'));
    const poll = f.ipc.at(-1);
    chord(f, ['ControlLeft'], 'KeyV');
    await Promise.resolve();
    f.press();
    window.perchDeskClipboardResult({id:poll.id, sequence:41, text:'prior local'});
    await new Promise(resolve=>setImmediate(resolve));
    f.blur();
    await new Promise(resolve=>setImmediate(resolve));
    t.mock.timers.tick(180);
    strictEqual(f.pulls.length, 1);
    deepStrictEqual(f.sent, []);
});

test('an absent old reply gets one bounded recheck, and a late duplicate cannot undo a local copy', t => {
    const f = copyFixture(t);
    f.change();
    f.press();
    const id = f.ipc.at(-1).id;
    f.blur();
    f.change();
    f.rfb._writeClipboard('ambiguous');
    t.mock.timers.tick(170);
    strictEqual(f.pulls.length, 3);
    deepStrictEqual(f.writes(), []);
    f.rfb._writeClipboard('verified');
    window.perchDeskClipboardWriteStatus('local-changed', false, id);
    f.refocus();
    f.rfb._writeClipboard('late duplicate');
    deepStrictEqual(f.writes(), [{kind:'write',text:'verified',force:false,requestId:id}]);
    t.mock.timers.tick(180);
    strictEqual(f.pulls.length, 3);
});

for (const kind of ['image', 'oversized']) {
    test('a stale '+kind+' response cannot cancel a newer text copy', t => {
        const f = copyFixture(t);
        f.press();
        f.change();
        f.press();
        f.blur();
        f.change();
        if (kind==='image') strictEqual(f.rfb._perchAcceptImage(), false);
        else f.rfb._perchClipboardTooLarge(new Error('oversized'), false);
        f.rfb._writeClipboard('current');
        deepStrictEqual(f.writes().map(m=>m.text), ['current']);
        t.mock.timers.tick(200);
        strictEqual(f.pulls.length, 2);
    });
}

test('pausing sync invalidates a copy still queued behind a paste', async t => {
    const f = copyFixture(t);
    chord(f, ['ControlLeft'], 'KeyV');
    await Promise.resolve();
    f.press();
    f.pause();
    f.blur();
    await new Promise(resolve=>setImmediate(resolve));
    f.change();
    t.mock.timers.tick(200);
    f.rfb._writeClipboard('after pause');
    strictEqual(f.pulls.length, 0);
    deepStrictEqual(f.writes(), []);
});

test('an automatic reply cannot become a forced manual write or a panel result', async t => {
    const f = copyFixture(t);
    f.press();
    f.change();
    f.clip.requestRemote();
    f.rfb._writeClipboard('old copy');
    f.rfb._writeClipboard('manual');
    deepStrictEqual(f.writes(), [{kind:'write',text:'manual',force:true}]);
    f.change();
    const panel = f.clip.receiveText(f.rfb, undefined, false);
    f.rfb._writeClipboard('old poll');
    f.rfb._writeClipboard('panel');
    deepStrictEqual(await panel, {outcome:'panel',text:'panel'});
    strictEqual(f.writes().length, 1);
});

test('aborting the panel cannot give its reply to a subsequent copy', async t => {
    const f = copyFixture(t);
    const abort = new AbortController();
    const panel = f.clip.receiveText(f.rfb, abort.signal, false);
    abort.abort();
    await rejects(panel, {name:'AbortError'});
    f.press();
    f.blur();
    f.change();
    f.rfb._writeClipboard('canceled');
    f.rfb._writeClipboard('current');
    deepStrictEqual(f.writes().map(m=>m.text), ['current']);
});

test('a complete empty packet consumes one pull, a partial packet or text callback consumes no extra pull', t => {
    const f = copyFixture(t, {decode(done, text) {
        if (text) this._writeClipboard(text);
        return done;
    }});
    f.change();
    f.rfb._ardHandleServerClipboard(true);
    f.change();
    f.press();
    f.blur();
    f.change();
    f.rfb._ardHandleServerClipboard(false);
    f.rfb._ardHandleServerClipboard(true, 'old');
    f.rfb._ardHandleServerClipboard(true, 'current');
    t.mock.timers.tick(200);
    strictEqual(f.pulls.length, 3);
    deepStrictEqual(f.writes().map(m=>m.text), ['current']);
});

test('losing encryption revokes a pending background copy', t => {
    const f = copyFixture(t);
    f.press();
    f.change();
    f.blur();
    f.rfb._ardEncryptionEnabled = false;
    f.rfb._writeClipboard('unusable');
    f.rfb._ardEncryptionEnabled = true;
    f.rfb._writeClipboard('after rekey');
    deepStrictEqual(f.writes(), []);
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

function timedClipboard(t, opts) {
    let now = 0;
    t.mock.method(performance, 'now', () => now);
    const f = copyFixture(t, opts);
    f.advance = ms => { now += ms; t.mock.timers.tick(ms); };
    f.local = async (sequence = 42) => {
        f.refocus();
        window.dispatchEvent(new Event('focus'));
        const read = f.ipc.at(-1);
        strictEqual(read.kind, 'read');
        window.perchDeskClipboardResult({id:read.id, baseline:41, sequence, text:read.observe ? null : 'new Windows'});
        await new Promise(resolve => setImmediate(resolve));
    };
    return f;
}

test('an overdue Mac copy cannot borrow a focus poll after Windows copied newer text', async t => {
    const f = timedClipboard(t);
    f.press();
    f.blur();
    f.advance(160);
    f.advance(1740);
    await f.local();
    deepStrictEqual(f.sent, ['new Windows']);
    strictEqual(f.pulls.length, 2);
    f.rfb._writeClipboard('overdue');
    deepStrictEqual(f.writes(), []);
    f.rfb._writeClipboard('fresh');
    deepStrictEqual(f.writes(), [{kind:'write', text:'fresh', force:false}]);
    f.advance(200);
    strictEqual(f.pulls.length, 2);
});

for (const toMac of [true, false]) {
    test('an earlier ordinary read cannot overwrite a newer local sequence, toMac=' + toMac, async t => {
        const f = timedClipboard(t, {toMac});
        f.change();
        await f.local();
        f.rfb._writeClipboard('before Windows copy');
        deepStrictEqual(f.writes(), []);
        f.change();
        f.rfb._writeClipboard('new Mac');
        deepStrictEqual(f.writes().map(m => m.text), ['new Mac']);
    });
}

test('an expired copy cannot become a manual Windows write or a manual panel result', async t => {
    const f = timedClipboard(t);
    f.press();
    f.blur();
    f.advance(160);
    f.advance(1740);
    strictEqual(f.pulls.length, 1);
    f.refocus();
    f.clip.requestRemote();
    f.rfb._writeClipboard('expired');
    deepStrictEqual(f.writes(), []);
    f.rfb._writeClipboard('manual');
    deepStrictEqual(f.writes(), [{kind:'write', text:'manual', force:true}]);
    f.change();
    f.blur();
    f.advance(2000);
    const panel = f.clip.receiveText(f.rfb, undefined, false);
    f.rfb._writeClipboard('stale poll');
    f.rfb._writeClipboard('panel');
    deepStrictEqual(await panel, {outcome:'panel', text:'panel'});
});

test('a missing old reply gets a bounded recheck without leaving a phantom read', async t => {
    const f = timedClipboard(t);
    f.press();
    f.blur();
    f.advance(160);
    f.advance(1740);
    strictEqual(f.pulls.length, 1);
    await f.local();
    f.rfb._writeClipboard('ambiguous');
    deepStrictEqual(f.writes(), []);
    f.advance(160);
    strictEqual(f.pulls.length, 3);
    f.rfb._writeClipboard('confirmed');
    f.rfb._writeClipboard('late duplicate');
    deepStrictEqual(f.writes().map(m => m.text), ['confirmed']);
    f.clip.requestRemote();
    f.rfb._writeClipboard('next manual');
    strictEqual(f.writes().at(-1).text, 'next manual');
    strictEqual(f.writes().at(-1).force, true);
});

test('a focus change cancels an ambiguous automatic recheck, not the next explicit copy', async t => {
    const f = timedClipboard(t);
    f.change();
    f.blur();
    await f.local();
    f.change();
    f.rfb._writeClipboard('ambiguous');
    f.blur();
    f.advance(180);
    strictEqual(f.pulls.length, 2);
    deepStrictEqual(f.writes(), []);
    f.refocus();
    f.press();
    f.change();
    f.rfb._writeClipboard('old after blur');
    f.rfb._writeClipboard('verified');
    deepStrictEqual(f.writes().map(m => m.text), ['verified']);
});

test('the delayed duplicate of a recheck cannot be promoted to a later forced write', async t => {
    const f = timedClipboard(t, {decode(text) { this._writeClipboard(text); return true; }});
    f.change();
    await f.local();
    f.change();
    f.rfb._ardHandleServerClipboard('old poll');
    f.advance(160);
    strictEqual(f.pulls.length, 3);
    f.rfb._ardHandleServerClipboard('first valid');
    f.clip.requestRemote();
    f.rfb._ardHandleServerClipboard('duplicate of automatic response');
    deepStrictEqual(f.writes(), [{kind:'write', text:'first valid', force:false}]);
    f.rfb._ardHandleServerClipboard('explicit');
    strictEqual(f.writes().at(-1).text, 'explicit');
    strictEqual(f.writes().at(-1).force, true);
});

test('a silent Mac cannot create an unbounded retry loop or permanently block a fresh copy', t => {
    const f = timedClipboard(t);
    for (let i = 0; i < 24; ++i) f.change();
    f.blur();
    f.advance(2500);
    strictEqual(f.pulls.length, 24);
    f.refocus();
    f.press();
    f.change();
    f.blur();
    let answered = 24;
    while (answered < f.pulls.length && answered < 34) {
        answered++;
        f.rfb._writeClipboard('fresh');
        f.advance(160);
    }
    strictEqual(f.pulls.length <= 32, true);
    deepStrictEqual(f.writes().map(m => m.text), ['fresh']);
    f.advance(4000);
    strictEqual(f.pulls.length, answered);
});
