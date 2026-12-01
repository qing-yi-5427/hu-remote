"""Trace raw virtual-display dimensions and guarded mouse positions over one session."""

import argparse
import ctypes as c
import json
from pathlib import Path
import time

import win32gui

from hp_seams import INSTALL, small_text, windows_seams
from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import snapshot, studio_release_hash, viewer, window_handle
from studio_reconnect import submit_login
from studio_scale import INPUT, click, gesture_echo, nominal_point


TAP = """(async () => {
    if(!location.pathname.endsWith('/ard.html'))return;
    if(window.qaPointerWire)return;
    await import(new URL('./ard/ard-patch.js',location.href).href);
    const {default:RFB}=await import(new URL('./noVNC/core/rfb.js',location.href).href);
    const trace=window.qaPointerWire={serverInit:[],displayInfo:[],resizes:[],reveals:[],clicks:[]};
    const simple=({w,h,scale,x,y})=>({w,h,scale,x,y});
    const state=r=>({fb:[r._fbWidth,r._fbHeight],requested:r._ardHpRequestedDisplay??null,
        proxy:r._ardHpDisplay??null,displays:r._ardDisplays?.map(simple),scale:r._display.scale,
        viewport:{...r._display._viewportLoc},canvas:r._canvas.getBoundingClientRect().toJSON(),
        mouseBacking:r._ardHpPointerBacking??null,pixelFit:r._ardHpPixelFit??null});
    window.qaPointerState=state;
    const oldInit=RFB.prototype._negotiateServerInit;
    RFB.prototype._negotiateServerInit=function(){
        if(!this._sock.rQwait('QA size only',4)) {
            const bytes=this._sock.rQpeekBytes(4);
            const next=[(bytes[0]<<8)|bytes[1],(bytes[2]<<8)|bytes[3]];
            if(!trace.serverInit.some(d=>d[0]===next[0]&&d[1]===next[1])&&trace.serverInit.length<4)trace.serverInit.push(next);
        }
        return oldInit.call(this);
    };
    const oldInfo=RFB.prototype._ardApplyDisplayInfo2;
    RFB.prototype._ardApplyDisplayInfo2=function(info,width,height){
        if(trace.displayInfo.length<30)trace.displayInfo.push({rect:[width,height],width:info.width,height:info.height,
            displays:info.displays?.map(simple)});
        return oldInfo.call(this,info,width,height);
    };
    const oldResize=RFB.prototype._resize;
    RFB.prototype._resize=function(width,height){
        if(trace.resizes.length<50)trace.resizes.push({width,height,reoffering:!!this._ardHp?.reoffering()});
        return oldResize.call(this,width,height);
    };
    const oldReveal=RFB.prototype._ardHpReveal;
    RFB.prototype._ardHpReveal=function(width,height){
        const result=oldReveal.call(this,width,height);
        if(trace.reveals.length<12)trace.reveals.push({media:[width,height],...state(this)});
        return result;
    };
    for(const type of ['pointerEvent','extendedPointerEvent']) {
        const old=RFB.messages[type];
        RFB.messages[type]=function(socket,x,y,mask){
            if(mask===1&&trace.clicks.length<16)trace.clicks.push({type,x,y});
            return old.call(this,socket,x,y,mask);
        };
    }
})().catch(error=>{window.qaPointerTapError=error.name;})"""


STATE = """import('./noVNC/app/ui.js').then(({default:ui})=>qaPointerState(ui.rfb))"""


def stage_pointer(dev, name):
    media = snapshot(dev)['media']
    with mac_native_fixture(lifetime=25, workload='scale-probe', dev=dev) as fixture:
        source = fixture.scale_screen()
        dev.js(INPUT)
        wait_for(lambda:fixture.text_focus() and dev.js('scaleFixtureClick()===0'), 8,
                 'The resize fixture was not focused and visible')
        state = dev.js(STATE)
        requested = [[round(media[0]*fraction),round(media[1]*.39)] for fraction in (.23,.64)]
        requested.append([media[0]-24,media[1]-24])
        points = []
        for count, point in enumerate(requested,1):
            if not fixture.text_focus() or dev.js('scaleFixtureClick()') != count-1:
                raise RuntimeError('The synthetic input fixture was not guarded')
            last = dev.js('qaPointerWire.clicks.length')
            click(dev,nominal_point(dev,media,point,True))
            wait_for(lambda:dev.js(f'scaleFixtureClick()==={count}'), 3, 'No Mac click echoed in the video')
            got = fixture.input_state()
            received = [got['x'],got['y']]
            points.append({'requestedBacking':point,'appKitBacking':[got['x'],got['y']],
                           'maxErrorPixels':max(abs(a-b) for a,b in zip(point,received)),
                           'wire':dev.js(f'qaPointerWire.clicks.slice({last})')})
        gestures = gesture_echo(dev, fixture, media)
    return {'stage':name,'media':media,'appKit':source,'rfb':state,'points':points,'gestures':gestures}


def run(exe, force_exact=False):
    with viewer('highperf', 'auto', control=True, mute_audio=True, autostart=False, executable=exe) as (dev,pid):
        dev.call('Page.addScriptToEvaluateOnNewDocument', source=TAP)
        dev.js("document.querySelector('#start .primary').click()")
        wait_for(lambda:dev.js("location.pathname.endsWith('/ard.html')"), 10, 'Start did not open the viewer')
        if not dev.js('!!window.qaPointerWire'):
            dev.js(TAP)
        handled = set()

        def ready():
            if ('login' not in handled and
                    dev.js("!!document.querySelector('#noVNC_credentials_dlg.noVNC_open')")):
                submit_login(dev)
                handled.add('login')
            if ('picker' not in handled and
                    dev.js("!!document.querySelector('#noVNC_ard_type_dlg.noVNC_open')")):
                dev.js("document.querySelector('input[name=ard_display][value=virtual]').click()")
                if not dev.js("document.querySelector('input[name=ard_quality][value=highperf]').disabled"):
                    dev.js("document.querySelector('input[name=ard_quality][value=highperf]').click();"+
                           "document.querySelector('#noVNC_ard_type_continue').click()")
                    handled.add('picker')
            return snapshot(dev)['streaming']

        try:
            wait_for(ready,25,'The traced virtual session did not start')
        except RuntimeError as error:
            raise RuntimeError(f'{error}; session {snapshot(dev)}; trace installed {dev.js("!!window.qaPointerWire")}, '
                               f'handled {sorted(handled)}') from None
        early_capture = bool(dev.js('!!window.qaPointerWire'))
        if not early_capture:
            dev.js(TAP)
        assert dev.js('!!window.qaPointerWire'), 'The pointer trace could not be installed'
        first = stage_pointer(dev, 'windowed')
        win32gui.ShowWindow(window_handle(pid).value, 3)
        wait_for(lambda:snapshot(dev)['media'] != first['media'], 9, 'The maximized display did not resize')
        time.sleep(.45)
        second = stage_pointer(dev, 'maximized')
        if not force_exact:
            win32gui.ShowWindow(window_handle(pid).value, 9)
            wait_for(lambda:snapshot(dev)['media']==first['media'],9,'The original windowed mode did not return')
            third = stage_pointer(dev, 'restored')
            stages = [first,second,third]
            return {'sha256':studio_release_hash(exe),'stages':stages,'earlyWireCapture':early_capture,
                    'wireGeometry':dev.js('qaPointerWire'),'clipboardSync':False,
                    'passed':all(point['maxErrorPixels']<=3 for stage in stages
                                 for point in (*stage['points'],*stage['gestures'].values()))}
        # Keep the window and Mac 2× convention unchanged, request encoder backing
        # dimensions within one backing pixel of this Windows display viewport.
        request = {'width':1920,'height':1052,'scale':2}
        accepted = dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb._ardHpResize("+json.dumps(request)+"))")
        wait_for(lambda:snapshot(dev)['media']==[3840,2104], 9, 'A physical-sized 2x offer did not take effect')
        time.sleep(.45)
        third = stage_pointer(dev, 'maximized-physical-sized-2x')
        dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb.viewOnly=true)")
        with mac_native_fixture(lifetime=25, workload='seam-probe', dev=dev) as fixture:
            state = dev.js(INSTALL)
            wait_for(lambda:dev.js('qaSeams.guard()'),8,'The exact-size composition fixture was not visible')
            composed = windows_seams(dev,fixture,state,dev.js('qaSeams.assembled()'))
            text = small_text(dev,fixture,state,fixture.scale_screen())
        return {'sha256':studio_release_hash(exe),'stages':[first,second,third],'requested':request,
                'clientAccepted':accepted,'earlyWireCapture':early_capture,
                'wireGeometry':dev.js('qaPointerWire'),'exactViewer':state,
                'exactWindowsComposition':composed,'exactDarkText':text,'clipboardSync':False}


if __name__ == '__main__':
    c.windll.user32.SetProcessDpiAwarenessContext(c.c_void_p(-4))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--force-exact', action='store_true')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    data = run(args.exe,args.force_exact)
    args.report.write_text(json.dumps(data,indent=2)+'\n',encoding='utf-8')
    print(json.dumps({'stages':data['stages'],'serverInit':data['wireGeometry']['serverInit'],
                      'displayInfo':data['wireGeometry']['displayInfo']},indent=2))
