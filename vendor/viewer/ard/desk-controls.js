const modifier = {Cmd:0xffeb, Ctrl:0xffe3, Opt:0xffe9, Shift:0xffe1};
const special = {Space:32,Tab:0xff09,Enter:0xff0d,Esc:0xff1b,Up:0xff52,Down:0xff54,Left:0xff51,Right:0xff53,Backspace:0xff08,Delete:0xffff,Home:0xff50,End:0xff57};
const defaults = ['Cmd+Tab','Cmd+Space','Cmd+C','Cmd+V','Cmd+Z','Cmd+Shift+4','Ctrl+Up','Ctrl+Down','Ctrl+Left','Ctrl+Right'];
const gestures = ['up','down','left','right','tap'];
const defaultBindings = ['Ctrl+Up','Ctrl+Down','Ctrl+Left','Ctrl+Right','Keyboard'];

export function parseShortcut(label) {
    const parts = label.trim().split('+').map(x=>x.trim());
    const key = parts.pop();
    if (parts.some(x=>!Object.hasOwn(modifier,x)) || new Set(parts).size!==parts.length) return null;
    const functionKey = /^F([1-9]|1[0-9]|2[0-4])$/.exec(key);
    const code = special[key] ?? (functionKey ? 0xffbd+Number(functionKey[1]) : /^[\x21-\x7e]$/.test(key) ? key.toLowerCase().codePointAt(0) : undefined);
    return code ? [...parts.map(x=>modifier[x]),code] : null;
}

export function controls(UI) {
    const raw = window.macdeskSettings || {};
    const config = {
        shortcuts:Array.isArray(raw.shortcuts) && raw.shortcuts.length ? raw.shortcuts : [...defaults],
        bindings:Array.isArray(raw.bindings) && raw.bindings.length===5 ? raw.bindings : [...defaultBindings],
        trackpad:!!raw.trackpad, keyboardPointer:!!raw.keyboardPointer,
        capsLockPassthrough:raw.capsLockPassthrough === true,
        idleMinutes:[0,5,15,30,60].includes(raw.idleMinutes)?raw.idleMinutes:0,
    };
    const save = ()=>{
        window.macdeskSettings = {...config};
        window.ipc?.postMessage('prefs:'+JSON.stringify(config));
    };
    const send = (label)=>{
        if (!UI.connected || UI.rfb?.viewOnly) return;
        if(label==='Keyboard') {window.ipc?.postMessage('keyboard');return;}
        const keys = parseShortcut(label);
        if(!keys) return;
        for(const key of keys) UI.rfb.sendKey(key,'',true);
        for(const key of keys.toReversed()) UI.rfb.sendKey(key,'',false);
    };
    let idleTimer;
    function schedule(){
        clearTimeout(idleTimer);
        if(config.idleMinutes && document.hidden && UI.connected) {
            idleTimer=setTimeout(()=>{if(document.hidden && UI.connected) UI.disconnect();},config.idleMinutes*60000);
        }
    }
    document.addEventListener('visibilitychange',schedule);
    const within = element => !!element?.closest('#noVNC_container') && UI.connected && !UI.rfb.viewOnly;
    let path=null, pointer=null, inertia=0;
    const choosePointer = rfb => {
        const c=rfb._canvas, box=c.getBoundingClientRect();
        if(!pointer || pointer.rfb!==rfb) pointer={rfb,x:box.width/2,y:box.height/2};
        return pointer;
    };
    const move = (rfb,dx,dy)=>{
        const p=choosePointer(rfb), box=rfb._canvas.getBoundingClientRect();
        p.x=Math.max(0,Math.min(box.width-1,p.x+dx));p.y=Math.max(0,Math.min(box.height-1,p.y+dy));
        rfb._handleMouseMove(p.x,p.y);
    };
    const click = (rfb,mask)=>{
        const p=choosePointer(rfb);
        rfb._handleMouseButton(p.x,p.y,mask);
        rfb._handleMouseButton(p.x,p.y,0);
    };
    function capture(){
        if(UI.connected && !UI.rfb.viewOnly) return UI.rfb._canvas.requestPointerLock();
    }
    for(const name of ['mousemove','mousedown','mouseup'])window.addEventListener(name,e=>{
        const rfb=UI.rfb;
        if(!rfb || document.pointerLockElement!==rfb._canvas)return;
        e.preventDefault();e.stopImmediatePropagation();
        if(name==='mousemove') move(rfb,e.movementX,e.movementY);
        else {
            const p=choosePointer(rfb);
            const mask=(e.buttons&1)|((e.buttons&2)<<1)|((e.buttons&4)>>1);
            rfb._handleMouseButton(p.x,p.y,mask);
        }
    },true);
    document.addEventListener('pointerlockchange',()=>{
        const rfb=UI.rfb;
        if (!document.pointerLockElement && rfb && pointer?.rfb===rfb && rfb._mouseButtonMask)rfb._handleMouseButton(pointer.x,pointer.y,0);
    });
    const centroid = list=>{
        let x=0,y=0;
        for(const t of list){x+=t.clientX;y+=t.clientY;}
        return [x/list.length,y/list.length];
    };
    const distance = t=>Math.hypot(t[0].clientX-t[1].clientX,t[0].clientY-t[1].clientY);
    const stop=e=>{e.stopImmediatePropagation();e.preventDefault();};
    function wheel(dx,dy){
        if(!UI.connected || UI.rfb.viewOnly) return;
        const rfb=UI.rfb, p=choosePointer(rfb), rect=rfb._canvas.getBoundingClientRect();
        rfb._handleWheel(new WheelEvent('wheel',{clientX:rect.left+p.x,clientY:rect.top+p.y,deltaX:dx,deltaY:dy}));
    }
    window.addEventListener('touchstart',e=>{
        if(!config.trackpad || !within(e.target))return;
        stop(e); cancelAnimationFrame(inertia);
        const [x,y]=centroid(e.touches), n=e.touches.length;
        if(!path || n>=path.n) path={n,x,y,startX:x,startY:y,distance:n===2?distance(e.touches):0,scale:UI.rfb._display.scale,
            moved:false,pinching:false,dx:0,dy:0,last:performance.now()};
    },{capture:true,passive:false});
    window.addEventListener('touchmove',e=>{
        if(!path || !UI.connected)return;
        stop(e);
        if(e.touches.length!==path.n)return;
        const [x,y]=centroid(e.touches),dx=x-path.x,dy=y-path.y;
        const steps=Math.hypot(x-path.startX,y-path.startY);
        if(steps>5)path.moved=true;
        if(path.n===1)move(UI.rfb,dx,dy);
        if(path.n===2){
            const ratio=distance(e.touches)/Math.max(1,path.distance);
            if(Math.abs(ratio-1)>.09)path.pinching=true;
            if(path.pinching){
                UI.rfb.scaleViewport=false;
                UI.rfb._display.scale=Math.min(6,Math.max(.25,ratio*path.scale));
            }else if(path.moved){wheel(-dx,-dy);}
        }
        Object.assign(path,{x,y,dx,dy,last:performance.now()});
    },{capture:true,passive:false});
    function end(e){
        if(!path)return;
        stop(e);
        if(e.touches.length)return;
        const s=path;path=null;
        if(e.type==='touchcancel' || !UI.connected)return;
        if(s.n===3){
            const dx=s.x-s.startX,dy=s.y-s.startY;
            const action=Math.max(Math.abs(dx),Math.abs(dy))<22?'tap':Math.abs(dx)>Math.abs(dy)?(dx>0?'right':'left'):(dy>0?'down':'up');
            send(config.bindings[gestures.indexOf(action)]);
        }else if(!s.moved && !s.pinching && s.n<=2){click(UI.rfb,s.n===2?4:1);}
        else if(s.n===2 && !s.pinching && performance.now()-s.last<75){
            let dx=-s.dx,dy=-s.dy;
            const tick=()=>{dx*=.82;dy*=.82;if(Math.hypot(dx,dy)>1 && UI.connected && !document.hidden){wheel(dx,dy);inertia=requestAnimationFrame(tick);}};
            inertia=requestAnimationFrame(tick);
        }
    }
    for(const event of ['touchend','touchcancel'])window.addEventListener(event,end,{capture:true,passive:false});
    window.addEventListener('blur',()=>{path=null;cancelAnimationFrame(inertia);});
    let downAt=0;
    for(const name of ['keydown','keyup']) window.addEventListener(name,e=>{
        if(!config.keyboardPointer || !within(e.target))return;
        const delta={ArrowUp:[0,-1],ArrowDown:[0,1],ArrowLeft:[-1,0],ArrowRight:[1,0]}[e.key];
        if(delta){
            stop(e);if(name==='keydown')move(UI.rfb,delta[0]*12,delta[1]*12);
        }else if(e.key==='Enter'){
            stop(e);if(name==='keydown'&&!e.repeat)downAt=performance.now();
            else if(name==='keyup')click(UI.rfb,performance.now()-downAt>550?4:1);
        }
    },true);
    return {config,send,capture,save:()=>{save();schedule();}, defaults,defaultBindings};
}
