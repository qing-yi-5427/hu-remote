import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as wait } from 'node:timers/promises';
import { registerHooks } from 'node:module';

const source = new URL('../viewer/clipboard.js',import.meta.url);
const shared = new URL('../../vendor/viewer/',import.meta.url);
registerHooks({
    resolve(specifier, context, next) {
        if (context.parentURL === source.href && specifier.startsWith('./ard/')) {
            return {url:new URL(specifier, shared).href, shortCircuit:true};
        }
        return next(specifier,context);
    }
});
const {clipboard} = await import(source.href);

function setup() {
    const events=[], writes=[];
    const env={focused:true, sync:true, reads:0};
    const rfb=Object.assign(new EventTarget(), {
        _rfbAppleARD:true, _rfbConnectionState:'connected', _ardEncryptionEnabled:true, _asyncClipboard:{},
        requestRemoteClipboard(){ env.reads++; },
        forceClipboardPaste(text){ writes.push(text); },
    });
    globalThis.window={Hu:{post:(event,data)=>events.push({event,...data})}};
    globalThis.document={hasFocus:()=>env.focused};
    const ui={rfb};
    const clip=clipboard(ui,()=>env.sync,false);
    clip.attach(rfb);
    return {rfb,ui,clip,events,env,writes};
}

test('0.2.34: a foreground Cmd+C can finish once after focus changes', () => {
    const {rfb,clip,events,env}=setup();
    clip.beginCopy(rfb);
    assert.equal(events[0].event,'copyStarted');
    rfb._writeClipboard('late poll');
    env.focused=false;
    assert.equal(rfb._perchRemoteChanged(),true);
    rfb._writeClipboard('新文字 🎹');
    assert.deepEqual(events.slice(1),[{event:'text',copyId:events[0].id,text:'新文字 🎹'}]);
    assert.equal(rfb._perchRemoteChanged(),false);
    assert.equal(rfb._perchAcceptImage(),false);
    rfb._writeClipboard('background');
    clip.beginCopy(rfb);
    assert.equal(events.length,2);
});

test('0.2.34: missing clipboard notification falls back to a single targeted pull',async () => {
    const {rfb,clip,events,env}=setup();
    clip.beginCopy(rfb);
    env.focused=false;
    await wait(220);
    assert.equal(env.reads,1);
    rfb._writeClipboard('fallback');
    assert.equal(events.at(-1).text,'fallback');
    assert.equal(events.at(-1).copyId,events[0].id);
});

test('an intervening Android copy cancels the outstanding text intent',async () => {
    const {rfb,clip,events,env,writes}=setup();
    clip.beginCopy(rfb);
    clip.local({text:'local'});
    assert.equal(await clip.beforePaste(rfb),true);
    env.focused=false;
    rfb._writeClipboard('stale');
    assert.deepEqual(writes,['local']);
    assert.deepEqual(events.map(x=>x.event),['copyStarted','copyCanceled']);
});

test('disconnect, disabled sync, stale sessions and non-encrypted sessions cannot complete a copy',()=>{
    for (const key of ['disconnect','sync','session','encryption','viewOnly']) {
        const {rfb,ui,clip,events,env}=setup();
        clip.beginCopy(rfb);
        env.focused=false;
        if (key==='disconnect') rfb.dispatchEvent(new Event('disconnect'));
        if (key==='sync') env.sync=false;
        if (key==='session') ui.rfb=null;
        if (key==='encryption') rfb._ardEncryptionEnabled=false;
        if (key==='viewOnly') rfb.viewOnly=true;
        assert.equal(rfb._perchRemoteChanged(),false);
        rfb._writeClipboard('wrong');
        assert.equal(events.some(x=>x.event==='text'),false);
        clip.invalidate();
    }
});

test('a second copy supersedes the first and old polls do not win',()=>{
    const {rfb,clip,events}=setup();
    clip.beginCopy(rfb);
    clip.beginCopy(rfb);
    rfb._writeClipboard('late');
    assert.equal(events.at(-1).event,'copyStarted');
    const id=events.at(-1).id;
    rfb._perchRemoteChanged();
    rfb._writeClipboard('latest');
    assert.equal(events.at(-1).copyId,id);
    assert.equal(events.at(-1).text,'latest');
});
