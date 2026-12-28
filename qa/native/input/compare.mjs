// SPDX-License-Identifier: MPL-2.0
// No live window, Windows clipboard, credentials or network. Feed the
// same synthetic events to the unmodified v0.3.5 handlers and Rust egui.
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {spawnSync} from 'node:child_process';
import assert from 'node:assert/strict';

const rows=[];
const row=(...v)=>rows.push(JSON.stringify(v));
Object.assign(globalThis,{
    window:globalThis,ipc:{},location:new URL('http://127.0.0.1/viewer/'),
    addEventListener(){},MutationObserver:class {},
    document:{
        hidden:false,documentElement:{},hasFocus:()=>true,addEventListener(){},
        body:{appendChild(item){item.parentNode=this;},removeChild(){}},
        createElement(){return {style:{},appendChild(){},offsetWidth:1};},
        getElementById(){return null;},
    },
});
const {default:RFB}=await import('../../../vendor/viewer/noVNC/core/rfb.js');
await import('../../../vendor/viewer/ard/ard-patch.js');
const {installStudioText}=await import('../../../vendor/viewer/ard/studio-text.js');
const {controls,parseShortcut}=await import('../../../vendor/viewer/ard/desk-controls.js');

// Windows gives egui the same logical key for both locations. Compare
// the original DOM lookup, including Apple legacy keysym normalization.
const {getKeysym}=await import('../../../vendor/viewer/noVNC/core/input/util.js');
const {ardKeysym}=await import('../../../vendor/viewer/ard/keysyms.js');
const {windowsKeyboard}=await import('./windows_keys.mjs');
windowsKeyboard(row);
function locationKey(vk,scan,extended,key,location,native=false) {
    const expected=ardKeysym(getKeysym({key,location}));
    assert.ok(Number.isInteger(expected),key);
    row('location',vk,scan,extended,key,native,expected);
}
for (let i=0;i<10;i++) {
    locationKey(0x30+i,0x02+i,false,String(i),0);
    locationKey(0x60+i,0,false,String(i),3);
}
for (const [vk,scan,key] of [
    [0x24,0x47,'Home'], [0x26,0x48,'ArrowUp'], [0x21,0x49,'PageUp'],
    [0x25,0x4b,'ArrowLeft'], [0x27,0x4d,'ArrowRight'], [0x23,0x4f,'End'],
    [0x28,0x50,'ArrowDown'], [0x22,0x51,'PageDown'], [0x2d,0x52,'Insert'],
    [0x2e,0x53,'Delete'],
]) {
    locationKey(vk,scan,false,key,3);
    locationKey(vk,scan,true,key,0);
}
locationKey(13,0x1c,false,'Enter',0);
locationKey(13,0x1c,true,'Enter',3);
locationKey(12,0x4c,false,'Clear',3,true);
for (const [vk,key] of [
    [0x6a,'*'],[0x6b,'+'],[0x6c,','],[0x6d,'-'],[0x6e,'.'],[0x6e,','],[0x6f,'/'],[0x92,'='],
]) locationKey(vk,0,vk===0x6f,key,3);
locationKey(0xa6,0,true,'BrowserBack',0);
for (const [vk,key] of [
    [0x29,'Select'],[0x2b,'Execute'],[0xa7,'BrowserForward'],[0xa8,'BrowserRefresh'],
    [0xa9,'BrowserStop'],[0xaa,'BrowserSearch'],[0xab,'BrowserFavorites'],[0xac,'BrowserHome'],
    [0xb4,'LaunchMail'],[0xb5,'LaunchMediaPlayer'],[0xb6,'LaunchApplication1'],[0xb7,'LaunchApplication2'],
]) locationKey(vk,0,true,key,0,true);

const modifiers=['Cmd','Ctrl','Opt','Shift'];
const labels=['Space','Tab','Enter','Esc','Up','Down','Left','Right','Backspace','Delete','Home','End',
    ...Array.from({length:24},(_,i)=>'F'+(i+1)),
    ...Array.from({length:94},(_,i)=>String.fromCharCode(33+i))];
for(let mask=0;mask<16;mask++)for(const key of labels){
    const label=[...modifiers.filter((_,i)=>mask&(1<<i)),key].join('+');
    row('label',label,parseShortcut(label));
}
for(const label of ['F0','F25','Cmd+Cmd+X','Ctrl+','⌘+K',' Shift + Ctrl + X ','Ctrl++A','Keyboard','cmd+a']){
    row('label',label,parseShortcut(label));
}

for(const layout of ['cmo','com','mco','moc','ocm','omc'])for(const pass of [false,true]){
    const keys=[];
    globalThis.window=Object.assign(new EventTarget(),{macdeskSettings:{capsLockPassthrough:pass}});
    const record=(sym,code,down)=>keys.push([sym,down]);
    const rfb=Object.assign(new EventTarget(),{
        _rfbAppleARD:true,_ardEncryptionEnabled:true,_rfbConnectionState:'connected',
        _asyncClipboard:{},_keyboard:{onkeyevent:record},sendKey:record,requestRemoteClipboard(){},
    });
    const clip=installStudioText({current:()=>rfb,sync:()=>false,modifierLayout:layout,notify(){}});
    clip.attach(rfb);
    const key=rfb._keyboard.onkeyevent;
    for(const [prefix,vk] of [['Control',17],['Meta',91],['Alt',18]])for(const right of [false,true]){
        const code=prefix+(right?'Right':'Left');
        key(0,code,true);key(0,code,true);key(0,code,false);
        row('native',layout,pass,vk===91&&right?92:vk,right,keys.splice(0));
    }
    key(0xffe5,'CapsLock',true);key(0xffe5,'CapsLock',false);
    row('native',layout,pass,20,false,keys.splice(0));
    window.dispatchEvent(new Event('pagehide'));
}

// A remapped Caps Lock is still held in the original Studio handler.
// It must suppress automatic clipboard operations for this chord.
for (const pass of [false,true]) for (const state of ['absent','held','released'])
for (const right of [false,true]) for (const letter of ['C','X','V']) {
    const requests=[], forwarded=[];
    globalThis.window=Object.assign(new EventTarget(),{
        macdeskSettings:{capsLockPassthrough:pass},
        ipc:{postMessage(raw){
            const m=JSON.parse(raw.slice('text-clipboard:'.length));
            if(m.kind==='copy'||m.kind==='read')requests.push(m.kind);
            if(m.kind==='read')queueMicrotask(()=>window.perchDeskClipboardResult({id:m.id,remote:true}));
        }},
    });
    const code='Key'+letter;
    const rfb=Object.assign(new EventTarget(),{
        _rfbAppleARD:true,_ardEncryptionEnabled:true,_rfbConnectionState:'connected',
        _asyncClipboard:{},_keyboard:{onkeyevent(sym,name,down){
            if(name===code)forwarded.push(down);
        }},sendKey(){},requestRemoteClipboard(){},
    });
    const clip=installStudioText({current:()=>rfb,sync:()=>true,modifierLayout:'mco',notify(){}});
    clip.attach(rfb);
    const key=rfb._keyboard.onkeyevent;
    const ctrl=down=>key(right?0xffe4:0xffe3,right?'ControlRight':'ControlLeft',down);
    ctrl(true);
    if(state!=='absent')key(0xffe5,'CapsLock',true);
    if(state==='released')key(0xffe5,'CapsLock',false);
    key(letter.toLowerCase().charCodeAt(0),code,true);
    key(letter.toLowerCase().charCodeAt(0),code,false);
    if(state==='held')key(0xffe5,'CapsLock',false);
    ctrl(false);
    await new Promise(resolve=>setImmediate(resolve));
    assert.deepEqual(forwarded,[true,false]);
    assert.deepEqual(requests,state==='held'?[]:[letter==='V'?'read':'copy']);
    row('clipChord',pass,state,right,letter,requests,forwarded);
    window.dispatchEvent(new Event('pagehide'));
}

// egui-winit omits Paste on an empty or binary Windows clipboard.
// noVNC receives the real down/up sequence even with sync disabled.
for (const folded of [false,true])
for (const form of folded ? ['ctrl','insert','keypad','copy','cut','copyInsert','copyKeypad','delete','deleteKeypad'] : ['ctrl','insert','keypad'])
for (const sync of [false,true]) for (const right of [false,true])
for (const modifierFirst of [false,true]) for (const split of [false,true]) {
    const reads=[], out=[];
    globalThis.window=Object.assign(new EventTarget(),{
        ipc:{postMessage(raw) {
            const m=JSON.parse(raw.slice('text-clipboard:'.length));
            if(m.kind!=='read' && m.kind!=='copy')assert.fail(m.kind);
            reads.push(m.kind);
            if(m.kind==='read')queueMicrotask(()=>window.perchDeskClipboardResult({id:m.id,remote:true}));
        }},
    });
    const rfb=Object.assign(new EventTarget(),{
        _rfbAppleARD:true,_ardEncryptionEnabled:true,_rfbConnectionState:'connected',
        _asyncClipboard:{},_keyboard:{onkeyevent(sym,code,down){out.push([sym,down]);}},
        sendKey(){assert.fail('unexpected chord')},requestRemoteClipboard(){},
    });
    const clip=installStudioText({current:()=>rfb,sync:()=>sync,modifierLayout:'mco',notify(){}});
    clip.attach(rfb);
    const key=rfb._keyboard.onkeyevent;
    const letter={ctrl:'v',copy:'c',cut:'x'}[form];
    const ctrl=!!letter || form.startsWith('copy');
    const mod=down=>key((ctrl?0xffe3:0xffe1)+Number(right),(ctrl?'Control':'Shift')+(right?'Right':'Left'),down);
    const keypad=form.toLowerCase().endsWith('keypad');
    const label=form.startsWith('delete')?'Delete':'Insert';
    const code=letter?'Key'+letter.toUpperCase():keypad?(label==='Insert'?'Numpad0':'NumpadDecimal'):label;
    const hot=down=>key(letter?letter.charCodeAt(0):getKeysym({key:label,location:keypad?3:0}),code,down);
    mod(true); hot(true);
    if(modifierFirst)mod(false);
    hot(false);
    if(!modifierFirst)mod(false);
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(out.length,4);
    assert.deepEqual(reads,letter&&sync?[letter==='v'?'read':'copy']:[]);
    row(folded?'foldedShortcut':'hiddenPaste',form,sync,right,modifierFirst,split,reads,out);
    window.dispatchEvent(new Event('pagehide'));
}

// Defer the OS reply until the entire keyboard burst has arrived. Exercise
// the real v0.3.5 JS serialization and PNG sender with an in-memory response.
const originalFetch=globalThis.fetch;
const png=Buffer.from('89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000a49444154789c636000000002000148afa4710000000049454e44ae426082','hex');
try {
    for(const ok of [false,true])for(const right of [false,true])for(const hold of [false,true])for(const letter of [97,98])
    for(const order of hold?['tap']:['tap','ctrl-first','after-image']){
        const keys=[],reads=[],images=[];
        const completed=Promise.withResolvers();
        globalThis.fetch=async (path,{headers})=>{
            assert.equal(path,'clipboard-image');
            assert.equal(headers['X-Perch-Clipboard-Sequence'],'32');
            assert.equal(headers['X-Perch-Clipboard-Paste'],'1');
            return ok?new Response(png):new Response(null,{status:422});
        };
        globalThis.window=Object.assign(new EventTarget(),{
            ipc:{postMessage(raw){reads.push(JSON.parse(raw.slice('text-clipboard:'.length)));}},
        });
        const cmd=0xffeb+Number(right);
        const record=(sym,code,down)=>{
            keys.push([sym,down]);
            if(!down&&sym===(hold?cmd:letter))completed.resolve();
        };
        const rfb=Object.assign(new EventTarget(),{
            _rfbAppleARD:true,_ardEncryptionEnabled:true,_rfbConnectionState:'connected',
            _asyncClipboard:{},_keyboard:{onkeyevent:record},sendKey:record,requestRemoteClipboard(){},
            _sock:{sQpushBytes(bytes){images.push([bytes[0],keys.length]);},flush(){}},
        });
        const clip=installStudioText({current:()=>rfb,sync:()=>true,modifierLayout:'mco',notify(){}});
        clip.attach(rfb);
        const key=rfb._keyboard.onkeyevent;
        const ctrl=down=>key(right?0xffe4:0xffe3,right?'ControlRight':'ControlLeft',down);
        ctrl(true);
        key(118,'KeyV',true);
        if(order==='tap')key(118,'KeyV',false);
        if(!hold)ctrl(false);
        if(order==='ctrl-first')key(118,'KeyV',false);
        const code=letter===97?'KeyA':'KeyB';
        key(letter,code,true); key(letter,code,false);
        if(hold)ctrl(false);
        await Promise.resolve();
        assert.deepEqual(keys,[[cmd,true]]);
        assert.equal(reads.length,1);
        window.perchDeskClipboardResult({id:reads[0].id,sequence:32,image:32,baseline:31});
        const watchdog=setTimeout(()=>completed.reject(Error('missing queued key')),2000);
        try {await completed.promise;} finally {clearTimeout(watchdog);}
        assert.deepEqual(images,ok?[[31,1]]:[]);
        if(order==='after-image'){
            await new Promise(resolve=>setImmediate(resolve));
            key(118,'KeyV',false);
            await new Promise(resolve=>setImmediate(resolve));
        }
        if(order==='tap')row('paste',ok,right,hold,letter,keys);
        else row('delayedKeys',ok,right,order==='after-image',letter,keys);
        window.dispatchEvent(new Event('pagehide'));
    }
} finally {
    globalThis.fetch=originalFetch;
}

globalThis.window=globalThis;
const wheel={_rfbAppleARD:true,_rfbConnectionState:'connected',_pointerOffset:()=>({x:50,y:80}),_pointerPosition:(x,y)=>({x,y})};
let normalized;
RFB.messages.ardGestureCompactScroll=(_,x,y)=>normalized=[Math.fround(x*45),Math.fround(y*45)];
RFB.messages.ardGestureScrollWheel=()=>{};
for(const reverse of [false,true])for(const mode of [0,1,2]){
    document.getElementById=()=>({checked:reverse});
    for(let i=1;i<=128;i++){
        const dx=((i*13)%61-30)/8,dy=((i*43)%71-35)/4;
        RFB.prototype._handleWheel.call(wheel,{deltaX:dx,deltaY:dy,deltaMode:mode,stopPropagation(){},preventDefault(){}});
        row('wheel',mode,reverse,dx,dy,normalized);
    }
}

let now=0,raf;
Object.defineProperty(globalThis,'performance',{value:{now:()=>now},configurable:true});
globalThis.requestAnimationFrame=f=>{raf=f;return 1;};
globalThis.cancelAnimationFrame=()=>{raf=undefined;};
globalThis.WheelEvent=class {constructor(_,fields){Object.assign(this,fields);}};
function scene(locked=false) {
    const events={},log=[],touches=new Map();
    row('scene',locked);
    const canvas={getBoundingClientRect:()=>({left:0,top:0,width:400,height:300})};
    const rfb={
        _canvas:canvas,_display:{scale:1},sendKey:(k,_,d)=>log.push(['k',k,d]),
        _handleMouseButton:(x,y,b)=>log.push(['p',x,y,b]),_handleMouseMove:(x,y)=>log.push(['p',x,y,0]),
        _handleWheel:({clientX,clientY,deltaX,deltaY})=>log.push(['w',clientX,clientY,deltaX,deltaY]),
    };
    window.addEventListener=(k,f)=>events[k]=f;
    window.ipc={postMessage:message=>log.push([message])};
    window.macdeskSettings={trackpad:true,keyboardPointer:true};
    document.pointerLockElement=locked?canvas:null;
    const config=controls({rfb,connected:true}).config;
    row('settings',config);
    return (dt,kind,...args)=>{
        now+=dt;
        const [a,b,c]=args;
        const payload={preventDefault(){},stopImmediatePropagation(){},target:{closest:()=>true}};
        if(kind.startsWith('touch')){
            if(kind==='touchend'||kind==='touchcancel')touches.delete(a);
            else touches.set(a,{clientX:b,clientY:c});
            Object.assign(payload,{type:kind,touches:Array.from(touches.values())});
        } else if(kind.startsWith('mouse')){
            Object.assign(payload,{movementX:a,movementY:b,buttons:a});
        } else if(kind.startsWith('key')){
            Object.assign(payload,{key:a,repeat:!!b});
        }
        const before=rfb._display.scale;
        if(kind==='tick')raf?.();else events[kind](payload);
        if(before!==rfb._display.scale)log.push(['z',rfb._display.scale]);
        row('frame',now,kind,args,log.splice(0));
    };
}
let fire=scene(true);
fire(10,'mousemove',3,-7);fire(10,'mousedown',1);fire(10,'mouseup',0);
fire(10,'mousemove',1200,-500);fire(10,'mousedown',2);fire(10,'mouseup',0);
fire=scene();
for(const key of ['ArrowDown','ArrowRight','ArrowUp','ArrowLeft']){
    fire(20,'keydown',key);fire(20,'keyup',key);
}
for(const ms of [120,565]){
    fire(30,'keydown','Enter');fire(50,'keydown','Enter',true);fire(ms-50,'keyup','Enter');
}
for(const [dx,dy] of [[0,0],[30,0],[-30,0],[0,-30],[0,30],[24,24]]){
    fire=scene();
    for(let i=1;i<=3;i++)fire(10,'touchstart',i,60*i,100);
    if(dx||dy)for(let i=1;i<=3;i++)fire(10,'touchmove',i,60*i+dx,100+dy);
    for(let i=1;i<=3;i++)fire(10,'touchend',i);
}
fire=scene();
fire(30,'touchstart',1,50,50);fire(10,'touchmove',1,53,52);fire(10,'touchend',1);
fire(30,'touchstart',1,50,50);fire(10,'touchmove',1,170,95);fire(10,'touchend',1);
fire=scene();
fire(30,'touchstart',1,50,50);fire(10,'touchstart',2,250,50);
fire(10,'touchend',1);fire(10,'touchend',2);
fire(30,'touchstart',1,50,50);fire(10,'touchstart',2,250,50);
fire(10,'touchmove',1,50,70);fire(10,'touchmove',2,250,70);
fire(10,'touchend',1);fire(10,'touchend',2);
for(let i=0;i<11;i++)fire(18,'tick');
fire(30,'touchstart',1,50,50);fire(10,'touchstart',2,250,50);
fire(10,'touchmove',2,300,50);fire(10,'touchmove',2,350,50);
fire(10,'touchend',2);fire(10,'touchend',1);

const root=fileURLToPath(new URL('../../../',import.meta.url));
const temp=mkdtempSync(join(tmpdir(),'hu-input-'));
try {
    const file=join(temp,'input.ndjson');
    writeFileSync(file,rows.join('\n')+'\n');
    const run=spawnSync('cargo',['test','--locked','-p','ard-desktop','--no-default-features',
        'input::studio_tests::js_v035','--','--ignored','--exact','--nocapture'],{
        cwd:root,env:{...process.env,HU_INPUT_VECTORS:file},encoding:'utf8',stdio:['ignore','pipe','inherit'],
    });
    if(run.error)throw run.error;
    process.stdout.write(run.stdout);
    assert.equal(run.status,0);
    assert.match(run.stdout,/1 passed/);
} finally {
    rmSync(temp,{recursive:true,force:true});
}
