import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as wait } from 'node:timers/promises';
import { registerHooks } from 'node:module';
import { getEventListeners } from 'node:events';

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
const {clipboard,ack} = await import(source.href);

function setup(readOnly=false, withDecoder=false) {
    const events=[], writes=[];
    const env={focused:true, sync:true, reads:0};
    const rfb=Object.assign(new EventTarget(), {
        _rfbAppleARD:true, _rfbConnectionState:'connected', _ardEncryptionEnabled:true, _asyncClipboard:{},
        requestRemoteClipboard(){ env.reads++; },
        forceClipboardPaste(text){ writes.push(text); },
    });
    if (withDecoder) rfb._ardHandleServerClipboard=function(kind,text) {
        if (kind==='partial') return false;
        if (kind==='text') this._writeClipboard(text);
        return true;
    };
    globalThis.window={Hu:{post:(event,data)=>events.push({event,...data})}};
    globalThis.document=Object.assign(new EventTarget(),{hasFocus:()=>env.focused,hidden:false});
    const ui={rfb};
    const clip=clipboard(ui,()=>env.sync,readOnly);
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

test('a native foreground copy delayed by WebView may finish once while visible and blurred', t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id+65});
    const {rfb,clip,events,env}=setup();
    env.focused=false;
    clip.beginCopy(rfb);
    assert.deepEqual(events,[]);
    clip.beginCopy(rfb,id);
    assert.deepEqual(events,[{event:'copyStarted',id}]);
    clip.local({text:'delayed automatic send'});
    t.mock.timers.tick(160);
    assert.equal(env.reads,1);
    assert.equal(rfb._perchAcceptImage(),false);
    rfb._writeClipboard('new');
    clip.beginCopy(rfb,id);
    clip.beginCopy(rfb,id-1);
    t.mock.timers.tick(1800);
    assert.equal(env.reads,1);
    assert.deepEqual(events.slice(1),[{event:'text',text:'new',copyId:id}]);
});

test('the native dispatch deadline includes time waiting in the renderer',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id+1400});
    const {rfb,clip,events,env}=setup();
    clip.beginCopy(rfb,id);
    env.focused=false;
    t.mock.timers.tick(399);
    assert.equal(env.reads,1);
    assert.deepEqual(events,[{event:'copyStarted',id}]);
    t.mock.timers.tick(1);
    env.focused=true;
    rfb._writeClipboard('too late');
    assert.deepEqual(events.slice(1),[{event:'copyCanceled',id}]);
});

test('a hidden renderer performs no pull and may resume only within the original deadline',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    for (const delay of [300,1850]) {
        const {rfb,clip,events,env}=setup();
        clip.beginCopy(rfb,Date.now());
        env.focused=false;
        document.hidden=true;
        assert.equal(rfb._perchRemoteChanged(),false);
        t.mock.timers.tick(delay);
        assert.equal(env.reads,0);
        assert.equal(getEventListeners(document,'visibilitychange').length,delay<1800?1:0);
        document.hidden=false;
        document.dispatchEvent(new Event('visibilitychange'));
        assert.equal(getEventListeners(document,'visibilitychange').length,0);
        assert.equal(env.reads,delay<1800?1:0);
        assert.equal(rfb._perchRemoteChanged(),false);
        rfb._writeClipboard('result');
        assert.equal(events.at(-1).event,delay<1800?'text':'copyCanceled');
    }
    const {rfb,clip,env}=setup();
    clip.beginCopy(rfb,Date.now());
    document.hidden=true;
    t.mock.timers.tick(160);
    assert.equal(getEventListeners(document,'visibilitychange').length,1);
    rfb.dispatchEvent(new Event('disconnect'));
    assert.equal(getEventListeners(document,'visibilitychange').length,0);
    assert.equal(env.reads,0);
});

test('resuming a suspended renderer before its expiry timer runs cannot start a late pull',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup();
    clip.beginCopy(rfb,id);
    env.focused=false;
    document.hidden=true;
    t.mock.timers.tick(160);
    t.mock.timers.setTime(id+2500);
    document.hidden=false;
    document.dispatchEvent(new Event('visibilitychange'));
    assert.equal(env.reads,0);
    assert.deepEqual(events.at(-1),{event:'copyCanceled',id});
});

test('a reply arriving after a suspended renderer resumes cannot become ordinary sync',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events}=setup(false,true);
    clip.beginCopy(rfb,id);
    t.mock.timers.tick(160);
    t.mock.timers.setTime(id+3000);
    rfb._ardHandleServerClipboard('text','expired');
    assert.deepEqual(events,[{event:'copyStarted',id},{event:'copyCanceled',id}]);
    assert.equal(rfb._perchRemoteChanged(),true);
    rfb._ardHandleServerClipboard('text','fresh notification');
    assert.deepEqual(events.at(-1),{event:'text',text:'fresh notification',manual:false});
});

test('a new copy waits for an in-flight handshake, poll, manual pull or earlier copy',t=>{
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    for (const first of ['handshake','poll','manual','copy']) {
        const id=Date.now();
        const {rfb,clip,events,env}=setup();
        if (first==='manual' || first==='poll') clip.requestRemote(rfb,first==='manual');
        else {
            if (first==='copy') clip.beginCopy(rfb,id);
            assert.equal(rfb._perchRemoteChanged(),true);
            rfb.requestRemoteClipboard();
        }
        assert.equal(env.reads,1);
        clip.beginCopy(rfb,id+1);
        env.focused=false;
        assert.equal(rfb._perchRemoteChanged(),false);
        t.mock.timers.tick(240);
        assert.equal(env.reads,1);
        rfb._writeClipboard('old');
        assert.equal(env.reads,2);
        assert.equal(rfb._perchRemoteChanged(),false);
        t.mock.timers.tick(first==='copy'?24:200);
        assert.equal(events.some(e=>e.event==='text'),false);
        rfb._writeClipboard('new');
        assert.deepEqual(events.filter(x=>x.event==='text'),[{event:'text',text:'new',copyId:id+1}]);
    }
});

test('the ARD parser drains each complete old reply once, including empty and fragmented replies',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup(false,true);
    const decode=rfb._ardHandleServerClipboard;
    clip.attach(rfb);
    assert.equal(rfb._ardHandleServerClipboard,decode);
    for (let i=0;i<2;i++) {
        assert.equal(rfb._perchRemoteChanged(),true);
        rfb.requestRemoteClipboard();
    }
    clip.beginCopy(rfb,id);
    env.focused=false;
    assert.equal(rfb._perchRemoteChanged(),false);
    assert.equal(rfb._ardHandleServerClipboard('partial'),false);
    assert.equal(rfb._ardHandleServerClipboard('empty'),true);
    assert.equal(env.reads,2);
    assert.equal(rfb._ardHandleServerClipboard('text','old'),true);
    assert.equal(env.reads,3);
    t.mock.timers.tick(300);
    assert.equal(rfb._ardHandleServerClipboard('text','new'),true);
    assert.deepEqual(events,[{event:'copyStarted',id},{event:'text',text:'new',copyId:id}]);
});

test('a silent older read cannot exhaust a foreground copy, with or without a new notification',t=>{
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    for (const notified of [true,false]) {
        const {rfb,clip,events,env}=setup();
        const id=Date.now();
        clip.requestRemote(rfb,false);
        clip.beginCopy(rfb,id);
        env.focused=false;
        if (notified) assert.equal(rfb._perchRemoteChanged(),false);
        t.mock.timers.tick(160);
        assert.equal(env.reads,1);
        t.mock.timers.tick(600);
        assert.equal(env.reads,2);
        // We cannot tell a stalled old reply from the first fresh sample.
        rfb._writeClipboard(notified ? 'current' : 'stale');
        assert.deepEqual(events.at(-1),{event:'copyStarted',id});
        assert.equal(env.reads,3);
        rfb._writeClipboard('current');
        assert.deepEqual(events.at(-1),{event:'text',text:'current',copyId:id});
        t.mock.timers.tick(1800);
        assert.equal(env.reads,3);
    }
});

test('a known clipboard can finish while Android still owns focus, without another read', t => {
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    for (const local of [true,false]) {
        const {rfb,clip,events,env}=setup(false,true);
        if (local) clip.local({text:'old'});
        rfb._ardHandleServerClipboard('text','old');
        assert.equal(events.length,local?0:1);
        const issued=Date.now();
        clip.beginCopy(rfb,issued);
        t.mock.timers.tick(36);
        assert.equal(env.reads,1);
        rfb._ardHandleServerClipboard('text','new');
        assert.deepEqual(events.at(-1),{event:'text',copyId:issued,text:'new'});
        t.mock.timers.tick(200);
        assert.equal(env.reads,1);
    }
});

test('an empty or unchanged early pasteboard waits for a notification or the regular read', t => {
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    for (const kind of ['empty','text']) for (const notify of ['before','after','never']) {
        const {rfb,clip,events,env}=setup(false,true);
        clip.local({text:'old'});
        rfb._ardHandleServerClipboard('text','old');
        const id=Date.now();
        clip.beginCopy(rfb,id);
        t.mock.timers.tick(37);
        // With no intervening change and a blurred window, do not speculate twice.
        if (notify==='never') env.focused=false;
        if (notify==='before') assert.equal(rfb._perchRemoteChanged(),false);
        rfb._ardHandleServerClipboard(kind,'old');
        assert.deepEqual(events,[{event:'copyStarted',id}]);
        if (notify==='after') {
            assert.equal(rfb._perchRemoteChanged(),true);
            rfb.requestRemoteClipboard();
        }
        t.mock.timers.tick(122);
        assert.equal(env.reads,notify==='never'?1:2);
        t.mock.timers.tick(1);
        assert.equal(env.reads,2);
        const text=notify==='never' ? 'old' : 'new';
        rfb._ardHandleServerClipboard('text',text);
        assert.deepEqual(events.at(-1),{event:'text',copyId:id,text});
        t.mock.timers.tick(1800);
        assert.equal(env.reads,2);
    }
});

test('an empty ordinary reply must not swallow the later Mac change notification', t => {
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup(false,true);
    clip.beginCopy(rfb,id);
    t.mock.timers.tick(160);
    assert.equal(env.reads,1);
    rfb._ardHandleServerClipboard('empty');
    env.focused=false;
    assert.equal(rfb._perchRemoteChanged(),true);
    rfb.requestRemoteClipboard();
    rfb._ardHandleServerClipboard('text','confirmed');
    assert.deepEqual(events.at(-1),{event:'text',copyId:id,text:'confirmed'});
});

test('blurred copies may not borrow an early echo or a superseded first sample', t => {
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    for (const during of [true,false]) {
        const {rfb,clip,events,env}=setup(false,true);
        rfb._ardHandleServerClipboard('text','before');
        const id=Date.now();
        clip.beginCopy(rfb,id);
        t.mock.timers.tick(10);
        assert.equal(rfb._perchRemoteChanged(),true);
        rfb.requestRemoteClipboard();
        if (during) assert.equal(rfb._perchRemoteChanged(),false);
        rfb._ardHandleServerClipboard('text',during?'intermediate':'before');
        assert.deepEqual(events.at(-1),{event:'copyStarted',id});
        t.mock.timers.tick(150);
        assert.equal(env.reads,2);
        rfb._ardHandleServerClipboard('text','after');
        assert.deepEqual(events.at(-1),{event:'text',copyId:id,text:'after'});
        t.mock.timers.tick(500);
        assert.equal(env.reads,2);
    }
});

test('unacknowledged local text is not proof of the Mac pasteboard contents', t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup(false,true);
    rfb._ardHandleServerClipboard('text','older Mac');
    clip.local({text:'sent but not confirmed'});
    clip.beginCopy(rfb,id);
    t.mock.timers.tick(36);
    assert.equal(env.reads,0);
    rfb._ardHandleServerClipboard('text','older Mac');
    assert.deepEqual(events.at(-1),{event:'copyStarted',id});
    t.mock.timers.tick(124);
    assert.equal(env.reads,1);
    rfb._ardHandleServerClipboard('text','result');
    assert.deepEqual(events.at(-1),{event:'text',copyId:id,text:'result'});
});

test('canceling a queued copy cannot turn an older read into an automatic clipboard write', t=>{
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    for (const next of ['none','notification','manual','copy','reset']) {
        const {rfb,clip,events,env}=setup(false,true);
        assert.equal(rfb._perchRemoteChanged(),true);
        rfb.requestRemoteClipboard();
        clip.beginCopy(rfb,Date.now());
        t.mock.timers.tick(160);
        clip.local({text:'new on Android'});
        if (next==='notification') assert.equal(rfb._perchRemoteChanged(),false);
        if (next==='manual') clip.requestRemote();
        if (next==='copy') {
            clip.beginCopy(rfb,Date.now());
            assert.equal(rfb._perchRemoteChanged(),false);
        }
        if (next==='reset') clip.resetSync();
        rfb._ardHandleServerClipboard('text','old poll');
        assert.equal(events.some(e=>e.event==='text'),false,next);
        t.mock.timers.tick(650);
        if (next==='none' || next==='reset') {
            assert.equal(env.reads,1);
            continue;
        }
        assert.equal(env.reads,2);
        rfb._ardHandleServerClipboard('text','latest');
        assert.equal(events.at(-1).text,'latest',next);
        assert.equal(!!events.at(-1).manual,next==='manual');
        assert.equal(!!events.at(-1).copyId,next==='copy');
    }
});

test('a canceled copy cannot race a subsequent notification or a second local copy', t=>{
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    for (const again of [true,false]) {
        const {rfb,clip,events,env}=setup(false,true);
        clip.beginCopy(rfb,Date.now());
        t.mock.timers.tick(160);
        clip.local({text:'Android'});
        assert.equal(rfb._perchRemoteChanged(),false);
        assert.equal(rfb._perchRemoteChanged(),false);
        if (again) clip.local({text:'even newer'});
        assert.equal(rfb._perchAcceptImage(),false);
        rfb._ardHandleServerClipboard('text','canceled');
        assert.equal(events.some(e=>e.event==='text'),false);
        t.mock.timers.tick(600);
        assert.equal(env.reads,again?1:2);
        if (!again) {
            rfb._ardHandleServerClipboard('text','latest');
            assert.equal(events.at(-1).text,'latest');
        }
    }
});

test('a delayed notification after leaving the app can only prime the next foreground shortcut',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup(false,true);
    rfb._ardHandleServerClipboard('text','older');
    env.focused=false;
    assert.equal(rfb._perchRemoteChanged(),false);
    assert.equal(env.reads,0);
    env.focused=true;
    clip.beginCopy(rfb,id);
    assert.equal(env.reads,1);
    rfb._ardHandleServerClipboard('text','unknown until now');
    t.mock.timers.tick(36);
    assert.equal(env.reads,2);
    rfb._ardHandleServerClipboard('text','unknown until now');
    assert.deepEqual(events.at(-1),{event:'copyStarted',id});
    t.mock.timers.tick(32);
    assert.equal(env.reads,3);
    rfb._ardHandleServerClipboard('text','new');
    assert.deepEqual(events.at(-1),{event:'text',copyId:id,text:'new'});
    t.mock.timers.tick(200);
    assert.equal(env.reads,3);
});

test('early unchanged text triggers only one quick recheck before the regular fallback',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup(false,true);
    rfb._ardHandleServerClipboard('text','before');
    clip.beginCopy(rfb,id);
    t.mock.timers.tick(36);
    rfb._ardHandleServerClipboard('text','before');
    t.mock.timers.tick(32);
    assert.equal(env.reads,2);
    rfb._ardHandleServerClipboard('text','before');
    for (let i=0;i<5;i++) assert.equal(rfb._perchRemoteChanged(),false);
    assert.deepEqual(events.at(-1),{event:'copyStarted',id});
    t.mock.timers.tick(92);
    assert.equal(env.reads,3);
    rfb._ardHandleServerClipboard('text','before');
    assert.deepEqual(events.at(-1),{event:'text',copyId:id,text:'before'});
});

test('an unconfirmed local send cannot complete the next shortcut with its own early echo',t=>{
    const id=Date.now();
    t.mock.timers.enable({apis:['Date','setTimeout'],now:id});
    const {rfb,clip,events,env}=setup(false,true);
    clip.local({text:'previous'});
    clip.beginCopy(rfb,id);
    assert.equal(rfb._perchRemoteChanged(),false);
    t.mock.timers.tick(160);
    assert.equal(env.reads,1);
    rfb._ardHandleServerClipboard('text','fresh');
    assert.deepEqual(events.at(-1),{event:'text',copyId:id,text:'fresh'});
});

test('a canceled pull cannot return as ordinary sync after a newer local copy',()=>{
    for (const resume of ['manual','notification','copy','unsolicited']) {
        const {rfb,clip,events,env,writes}=setup();
        clip.beginCopy(rfb);
        env.focused=false;
        assert.equal(rfb._perchRemoteChanged(),true);
        env.focused=true;
        clip.local({text:'new Android text'});
        assert.deepEqual(writes,['new Android text']);
        rfb._writeClipboard('old Mac reply');
        assert.deepEqual(events.map(e=>e.event),['copyStarted','copyCanceled']);
        assert.equal(rfb._perchAcceptImage(),true);
        if (resume==='manual') clip.requestRemote();
        else if (resume!=='unsolicited') {
            if (resume==='copy') clip.beginCopy(rfb);
            assert.equal(rfb._perchRemoteChanged(),true);
        }
        rfb._writeClipboard('new Mac reply');
        assert.equal(events.at(-1).text,'new Mac reply',resume);
    }
});

test('a missing canceled reply cannot suppress a later unannounced pasteboard',t=>{
    let now=100;
    t.mock.timers.enable({apis:['Date','setTimeout'],now:Date.now()});
    t.mock.method(performance,'now',()=>now);
    for (const resume of ['manual','notification','timeout']) {
        const {rfb,clip,events,env}=setup();
        clip.beginCopy(rfb);
        rfb._perchRemoteChanged();
        clip.local({text:'new local'});
        if (resume==='manual') clip.requestRemote();
        if (resume==='notification') assert.equal(rfb._perchRemoteChanged(),false);
        if (resume==='timeout') now+=1800;
        else {
            assert.equal(env.reads,0);
            t.mock.timers.tick(160);
            assert.equal(env.reads,1);
            rfb._writeClipboard('ambiguous reply');
            assert.equal(events.some(e=>e.event==='text'),false);
            assert.equal(env.reads,2);
        }
        rfb._writeClipboard('new reply');
        assert.equal(events.at(-1).text,'new reply',resume);
    }
});

test('a late image is skipped once, then normal text and image transfers still work',async()=>{
    const {rfb,clip,events,writes}=setup();
    clip.beginCopy(rfb);
    rfb._perchRemoteChanged();
    clip.local({text:'Android'});
    assert.deepEqual(writes,['Android']);
    assert.equal(rfb._perchAcceptImage(),false);
    rfb._writeClipboard('Android');
    assert.deepEqual(events.map(e=>e.event),['copyStarted','copyCanceled']);
    rfb._writeClipboard('Mac');
    assert.equal(events.at(-1).text,'Mac');
    const post=window.Hu.post;
    window.Hu.post=(event,data)=>{post(event,data); ack(data.id,true);};
    window.HuPort={postMessage:frame=>ack(new DataView(frame).getUint32(0),true)};
    assert.equal(rfb._perchAcceptImage(),true);
    rfb._perchRemoteImage(new Blob(['image'],{type:'image/png'}));
    await new Promise(resolve=>setImmediate(resolve));
    assert.deepEqual(events.slice(-2).map(e=>e.event),['image','finish']);
});

test('a dispatch timestamp never overrides clipboard, session or visibility restrictions',()=>{
    for (const key of ['sync','readOnly','viewOnly','hidden','finder','encryption','session','pending','unmatched']) {
        const {rfb,ui,clip,events,env}=setup(key==='readOnly');
        if (key==='sync') env.sync=false;
        if (key==='viewOnly') rfb.viewOnly=true;
        if (key==='hidden') document.hidden=true;
        if (key==='finder') rfb._mirraFinderSelection=()=>true;
        if (key==='encryption') rfb._ardEncryptionEnabled=false;
        if (key==='session') ui.rfb=null;
        if (key==='pending') rfb._ardVirtualMediaPending=true;
        const id=Date.now();
        clip.beginCopy(rfb,id,key!=='unmatched');
        document.hidden=false;
        clip.beginCopy(rfb,id);
        assert.deepEqual(events,[{event:'copyCanceled',id}],key);
        assert.equal(env.reads,0);
    }
    const {rfb,clip,events}=setup();
    for (const id of [null,0,-1,NaN,'123']) clip.beginCopy(rfb,id);
    assert.deepEqual(events,[]);
    const expired=Date.now()-1800, future=Date.now()+1000;
    for (const id of [expired,future]) clip.beginCopy(rfb,id);
    assert.deepEqual(events,[{event:'copyCanceled',id:expired},{event:'copyCanceled',id:future}]);
});

test('old images and oversized replies cannot cancel a newer text copy',()=>{
    const {rfb:old,ui,clip,events}=setup();
    const rfb=Object.assign(new EventTarget(),old,{_asyncClipboard:{}});
    ui.rfb=rfb;
    clip.attach(rfb);
    const id=Date.now();
    clip.beginCopy(rfb,id);
    for (const session of [old,rfb]) {
        assert.equal(session._perchAcceptImage(),false);
        session._perchRemoteImage(new Blob(['old'],{type:'image/png'}));
        session._perchClipboardTooLarge(new Error('old'),false);
    }
    assert.equal(rfb._perchRemoteChanged(),true);
    rfb._writeClipboard('new');
    assert.deepEqual(events,[{event:'copyStarted',id},{event:'text',text:'new',copyId:id}]);
    assert.equal(rfb._perchAcceptImage(),true);
});
