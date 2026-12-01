"""Inspect cursor rendering in a dedicated, non-input Windows desktop."""

import argparse
from base64 import b64decode
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
from io import BytesIO
import json
import msvcrt
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from uuid import uuid4

from PIL import Image
from websockets.sync.client import connect
import win32api
import win32con
import win32event
import win32process
from app_executable import studio_command
from legacy_session import DevTools, viewer_endpoint, wait_for
from mac_fixture import credential_file, fixture_display_id, mac_native_fixture, saved_mac
from studio_display import snapshot, studio_release_hash
from studio_reconnect import submit_login


EXE = Path(__file__).resolve().parents[1] / 'target/gpu-probe-isolated/hu-remote.exe'
USER = c.WinDLL('user32', use_last_error=True)
KERNEL = c.WinDLL('kernel32', use_last_error=True)
DESKTOP_ACCESS = 0x0083  # read objects, create windows, write objects
CALLBACK = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)

TAP = """(async()=>{
    if (!location.pathname.endsWith('/ard.html') || window.qaCursorOffer) return;
    await import('./ard/ard-patch.js');
    const {default:RFB}=await import('./noVNC/core/rfb.js');
    if (window.qaCursorOffer) return;
    window.qaCursorOffer=[];
    const send=RFB.messages.ardMediaStreamNegotiation;
    RFB.messages.ardMediaStreamNegotiation=function(sock, bytes) {
        const buf=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
        if (bytes.length>=36 && bytes[0]===0x1c && buf.getUint16(10)>0 && buf.getUint16(12)>0 &&
            qaCursorOffer.length<12) qaCursorOffer.push({little:buf.getUint32(6,true),big:buf.getUint32(6)});
        return send.apply(this,arguments);
    };
})()"""

PROBE = """(async()=>{
    const {default:ui}=await import('./noVNC/app/ui.js');
    const rfb=ui.rfb, hp=rfb?._ardHp, initial=hp?._sink;
    window.qaCursorBinding?.events.abort();
    const events=new AbortController();
    window.qaCursorBinding={rfb,hp,initial,events};
    const scratch=document.createElement('canvas');
    const ctx=scratch.getContext('2d',{willReadFrequently:true,colorSpace:'srgb'});
    let pointer=null;
    document.addEventListener('pointermove',event=>{
        if (event.target===rfb?._canvas || document.captureElement===rfb?._canvas) {
            pointer=[event.clientX,event.clientY,event.buttons];
        }
    },{capture:true,signal:events.signal});
    const source=()=>{
        if (!ui.connected || ui.rfb!==rfb || rfb._ardHp!==hp || hp?.state!=='streaming' || !initial ||
            hp._sink!==initial || !rfb._ardEncryptionEnabled || !rfb.ardOnVirtualDisplay?.() || rfb.viewOnly ||
            new URLSearchParams(location.search).get('deskClipboard')!=='0') return null;
        return initial.stats.renderer==='Video compositor' ? initial._videoPresenter?.video : initial._canvas;
    };
    const read=(src,x,y,w,h)=>{
        scratch.width=w; scratch.height=h;
        ctx.drawImage(src,x,y,w,h,0,0,w,h);
        return ctx.getImageData(0,0,w,h).data;
    };
    const dark=(rgba,i)=>rgba[i]+rgba[i+1]+rgba[i+2]<384;
    function guard(src, fix) {
        if (!src || getComputedStyle(src).visibility!=='visible' || getComputedStyle(src).opacity==='0' ||
            (src.videoWidth||src.width)!==fix.size[0] || (src.videoHeight||src.height)!==fix.size[1]) return null;
        const [x,y,w,h]=fix.region;
        const nonce=BigInt('0x'+fix.nonce);
        for (const [row,dy] of [8,h-16].entries()) {
            const bytes=read(src,x,y+dy+4,w,1);
            if (!dark(bytes,12*4)) return null;
            for (let bit=0;bit<64;bit++) {
                const expected=Number((nonce>>BigInt(63-bit))&1n)^row;
                if (dark(bytes,(44+8*bit)*4)!==Boolean(expected)) return null;
            }
        }
        const word=(y,signature)=>{
            const bytes=read(src,600,y,384,1);
            let word=0;
            for(let bit=0;bit<16;bit++)if(!dark(bytes,(12+24*bit)*4)) word|=1<<bit;
            return (word&255)===signature ? (word>>8) : null;
        };
        const clicks=word(92,0xa5), motion=word(164,0x5a);
        return clicks===null || motion===null ? null : [clicks&15,motion&15];
    }
    function local(target) {
        const style=getComputedStyle(target).cursor;
        const tip=style.startsWith('url(')?style.match(/\\)\\s+(-?\\d+)\\s+(-?\\d+)\\s*,/):null;
        const cursor=rfb._cursor, node=cursor?._canvas;
        const pos=node?.getBoundingClientRect();
        const software=!!node?.isConnected&&pos.width>0&&pos.height>0&&getComputedStyle(node).visibility==='visible';
        let softwarePixels=null;
        if (software && node.width<=256 && node.height<=256) {
            const data=node.getContext('2d')?.getImageData(0,0,node.width,node.height).data;
            if (data) {
                softwarePixels=0;
                for (let i=3;i<data.length;i+=4) if (data[i]>127) softwarePixels++;
            }
        }
        return {preference:rfb._ardHpShowLocalCursor??null, captureWithoutCursor:rfb._ardHpCursorCaptureWithout??null,
            css:style.startsWith('url(')?'custom':style,cssHotspot:tip?[+tip[1],+tip[2]]:null,
            softwareVisible:software,softwarePosition:software?[pos.x,pos.y]:null,softwarePixels,
            softwareHotspot:software?[cursor._hotSpot.x,cursor._hotSpot.y]:null,lastDomPointer:pointer};
    }
    window.qaCursorGhost=(fix,point=null,strip=null)=>{
        const src=source(), receipt=guard(src,fix);
        if (!receipt) return null;
        const target=rfb._canvas, box=src.getBoundingClientRect();
        const css=point?[box.left+(point[0]+.5)*box.width/fix.size[0],box.top+(point[1]+.5)*box.height/fix.size[1]]:null;
        const hit=css?document.elementFromPoint(...css):null;
        const captureProxy=hit?.id==='noVNC_mouse_capture_elem' && document.captureElement===target;
        const out={receipt,css,local:local(target),codec:hp.video?.codec??null,renderer:initial.stats.renderer,
            commits:initial.stats.commits??0, flags:window.qaCursorOffer??[],hitRfb:hit===target,
            hitKind:hit===target?'rfb':captureProxy?'rfb-drag-proxy':hit?.tagName??null};
        if (!strip) return out;
        const [x,y,w,h]=strip, bytes=read(src,x,y,w,h);
        // Use one 8-pixel-wide strip at each outside edge as the flat control.
        const patches=[[],[],[]];
        for(let row=0;row<h;row+=3) for(const col of [1,3,5,7,w-8,w-6,w-4,w-2]) {
            for(let c=0;c<3;c++) patches[c].push(bytes[(row*w+col)*4+c]);
        }
        const bg=patches.map(a=>a.sort((a,b)=>a-b)[a.length>>1]);
        if (!(bg[0]>70&&bg[0]<155&&bg[1]>45&&bg[1]<115&&bg[2]>104&&bg[2]<203&&bg[2]-bg[1]>37) ||
            patches.some((a,c)=>a[Math.floor(.90*a.length)]-a[Math.floor(.10*a.length)]>12)) return null;
        let component, groups=[];
        for (let col=0;col<w;col++) for (let row=0;row<h;row++) {
            const i=(row*w+col)*4;
            if (Math.max(Math.abs(bg[0]-bytes[i]),Math.abs(bg[1]-bytes[i+1]),Math.abs(bg[2]-bytes[i+2]))<=42) continue;
            if (!component || col-component.right>2) {
                component={left:col,right:col,top:row,bottom:row,pixels:0}; groups.push(component);
            }
            component.right=col; component.top=Math.min(row,component.top);
            component.bottom=Math.max(row,component.bottom); component.pixels++;
        }
        out.background=bg;
        out.cursorShapes=groups.filter(a=>a.pixels>=8).map(a=>({x:x+a.left,y:y+a.top,
            width:a.right-a.left+1,height:a.bottom-a.top+1,pixels:a.pixels}));
        if (out.cursorShapes.some(s=>s.width>96||s.height>96)||out.cursorShapes.length>12) return null;
        return out;
    };
})()"""

PATH_STATE = """(async()=>{
    const {default:ui}=await import('./noVNC/app/ui.js');
    const r=ui.rfb, hp=r?._ardHp, sink=hp?._sink, cursor=r?._cursor?._canvas;
    const style=r?._canvas?getComputedStyle(r._canvas).cursor:null;
    const transport=sink?._decoder?.transportStats;
    return {codec:hp?.video?.codec??null, renderer:sink?.stats?.renderer??null,
        nativeOptIn:window.perchDeskNativePresentation===true,nativeWideOnly:window.perchDeskNativeWideOnly===true,
        nativeVisible:transport?.gpuVisible??null, fullShown:sink?._fullShown===true,
        captureWithoutCursor:r?._ardHpCursorCaptureWithout??null,flags:window.qaCursorOffer??[],
        domCursor:style?.startsWith('url(')?'custom':style,
        softwareVisible:!!cursor?.isConnected&&cursor.width>0&&cursor.height>0&&getComputedStyle(cursor).visibility==='visible'};
})()"""


class Startup(c.Structure):
    _fields_ = [('cb', w.DWORD), ('reserved', w.LPWSTR), ('desktop', w.LPWSTR), ('title', w.LPWSTR),
                ('x', w.DWORD), ('y', w.DWORD), ('width', w.DWORD), ('height', w.DWORD),
                ('x_chars', w.DWORD), ('y_chars', w.DWORD), ('fill', w.DWORD), ('flags', w.DWORD),
                ('show', w.WORD), ('reserved_size', w.WORD), ('reserved_ptr', c.c_void_p),
                ('stdin', w.HANDLE), ('stdout', w.HANDLE), ('stderr', w.HANDLE)]


class ProcessInformation(c.Structure):
    _fields_ = [('process', w.HANDLE), ('thread', w.HANDLE), ('pid', w.DWORD), ('tid', w.DWORD)]


def declare(dll, name, restype, *argtypes):
    fn = getattr(dll, name)
    fn.restype = restype
    fn.argtypes = argtypes
    return fn


create_desktop = declare(USER, 'CreateDesktopW', w.HANDLE, w.LPCWSTR, w.LPCWSTR, c.c_void_p,
                         w.DWORD, w.DWORD, c.c_void_p)
input_desktop = declare(USER, 'OpenInputDesktop', w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
close_desktop = declare(USER, 'CloseDesktop', w.BOOL, w.HANDLE)
thread_desktop = declare(USER, 'GetThreadDesktop', w.HANDLE, w.DWORD)
set_thread_desktop = declare(USER, 'SetThreadDesktop', w.BOOL, w.HANDLE)
object_info = declare(USER, 'GetUserObjectInformationW', w.BOOL, w.HANDLE, c.c_int,
                      c.c_void_p, w.DWORD, c.POINTER(w.DWORD))
enumerate_windows = declare(USER, 'EnumDesktopWindows', w.BOOL, w.HANDLE, CALLBACK, w.LPARAM)
window_pid = declare(USER, 'GetWindowThreadProcessId', w.DWORD, w.HWND, c.POINTER(w.DWORD))
is_visible = declare(USER, 'IsWindowVisible', w.BOOL, w.HWND)
get_client_rect = declare(USER, 'GetClientRect', w.BOOL, w.HWND, c.POINTER(w.RECT))
create_process = declare(KERNEL, 'CreateProcessW', w.BOOL, w.LPCWSTR, w.LPWSTR, c.c_void_p, c.c_void_p,
                         w.BOOL, w.DWORD, c.c_void_p, w.LPCWSTR, c.POINTER(Startup),
                         c.POINTER(ProcessInformation))


def desktop_name(handle):
    name = c.create_unicode_buffer(256)
    needed = w.DWORD()
    if not handle or not object_info(handle, 2, name, c.sizeof(name), c.byref(needed)):
        raise c.WinError(c.get_last_error())
    return name.value


def input_name():
    handle = input_desktop(0, False, 1)
    if not handle:
        raise c.WinError(c.get_last_error())
    try:
        return desktop_name(handle)
    finally:
        close_desktop(handle)


def owned_windows(handle, pid):
    found = []

    @CALLBACK
    def check(hwnd, _):
        owner = w.DWORD()
        tid = window_pid(hwnd, c.byref(owner))
        if owner.value == pid and is_visible(hwnd):
            found.append((hwnd, tid))
        return True

    # Empty desktops can return FALSE. Only a found, independently checked
    # window is accepted as proof of isolation.
    enumerate_windows(handle, check, 0)
    return found


def client_size(hwnd):
    rect = w.RECT()
    if not get_client_rect(hwnd,c.byref(rect)):
        return (0,0)
    return (rect.right-rect.left,rect.bottom-rect.top)


@contextmanager
def isolated_desktop():
    original = thread_desktop(win32api.GetCurrentThreadId())
    active = input_name()
    name = 'HuCursorQA-' + uuid4().hex[:12]
    handle = create_desktop(name, None, None, 0, DESKTOP_ACCESS, None)
    if not handle:
        raise c.WinError(c.get_last_error())
    try:
        if not set_thread_desktop(original):
            raise c.WinError(c.get_last_error())
        if desktop_name(handle) != name or input_name() != active or active == name:
            raise RuntimeError('The disposable Windows desktop could not be isolated from the current input desktop')
        yield handle, name, active
    finally:
        close_desktop(handle)


@contextmanager
def launch(exe, name, arguments, env, credentials=None, *, studio=True):
    startup = Startup(cb=c.sizeof(Startup), desktop=f'WinSta0\\{name}')
    info = ProcessInformation()
    program = studio_command(exe) if studio else [str(exe)]
    command = c.create_unicode_buffer(subprocess.list2cmdline([*program, *arguments]))
    # The child receives the normal environment and a unique WebView2 profile.
    block = c.create_unicode_buffer('\0'.join(f'{key}={value}' for key,value in sorted(env.items(), key=lambda p:p[0].upper())) + '\0')
    with _launch_handles(credentials) as handles:
        if handles:
            stdout, reader, writer = handles
            startup.flags = win32con.STARTF_USESTDHANDLES
            startup.stdin = msvcrt.get_osfhandle(reader.fileno())
            startup.stdout = startup.stderr = msvcrt.get_osfhandle(stdout.fileno())
        if not create_process(str(exe), command, None, None, bool(handles), 0x08000400, block, str(exe.parent),
                              c.byref(startup), c.byref(info)):
            raise c.WinError(c.get_last_error())
        try:
            if handles:
                reader.close()
                writer.write(credentials)
                writer.close()
            yield info
        finally:
            if win32event.WaitForSingleObject(info.process, 1200) == win32event.WAIT_TIMEOUT:
                win32process.TerminateProcess(info.process, 1)
                win32event.WaitForSingleObject(info.process, 5000)
            win32api.CloseHandle(info.thread)
            win32api.CloseHandle(info.process)


@contextmanager
def _launch_handles(credentials):
    if credentials is None:
        yield None
        return
    read_fd, write_fd = os.pipe()
    with os.fdopen(read_fd, 'rb') as reader, os.fdopen(write_fd, 'wb') as writer, open('NUL', 'wb') as stdout:
        os.set_handle_inheritable(msvcrt.get_osfhandle(read_fd), True)
        os.set_handle_inheritable(msvcrt.get_osfhandle(stdout.fileno()), True)
        yield stdout, reader, writer


def valid_window(desktop, name, active, pid):
    input_handle = input_desktop(0, False, 1)
    if not input_handle:
        raise c.WinError(c.get_last_error())
    try:
        if desktop_name(input_handle) != active or active == name:
            raise RuntimeError('The Windows input desktop changed')
        if owned_windows(input_handle, pid):
            raise RuntimeError('The test viewer was observed on the current Windows input desktop')
        matching = owned_windows(desktop, pid)
        if not matching:
            return None
        # Desktop enumeration can find the viewer's small auxiliary window first.
        def area(entry):
            width,height = client_size(entry[0])
            return width*height
        return max(matching,key=area)[0]
    finally:
        close_desktop(input_handle)


@contextmanager
def studio_on_desktop(arguments, credentials=None, *, include_desktop=False):
    with socket.socket() as reserve:
        reserve.bind(('127.0.0.1', 0))
        port = reserve.getsockname()[1]
    with isolated_desktop() as (desktop, name, active), tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile:
        env = {**os.environ, 'WEBVIEW2_USER_DATA_FOLDER':profile,
               'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={port} --remote-debugging-address=127.0.0.1 '
                                                       '--mute-audio --disable-audio-output'}
        with launch(EXE, name, arguments, env, credentials) as child:
            hwnd = wait_for(lambda:valid_window(desktop,name,active,child.pid), 12, 'Viewer was never observed on the isolated desk')
            address = wait_for(lambda:viewer_endpoint(port,'start.html'), 14, 'WebView2 DevTools was unavailable on the isolated desk')
            with connect(address, proxy=None) as ws:
                dev = DevTools(ws)
                guard = lambda: valid_window(desktop, name, active, child.pid) == hwnd
                try:
                    viewer = (dev, child.pid, hwnd, guard)
                    yield (*viewer, name) if include_desktop else viewer
                finally:
                    try:
                        dev.js("window.ipc.postMessage('close')", timeout=2)
                    except Exception:
                        pass


def capture(dev, x, y, width, height, *, scale=1):
    result = dev.call('Page.captureScreenshot', format='png', fromSurface=True,
                      clip=dict(x=x, y=y, width=width, height=height, scale=scale), timeout=5)
    with Image.open(BytesIO(b64decode(result['data'], validate=True))) as image:
        return image.convert('RGB')


def preflight(report):
    args = ['--host', '127.0.0.1', '--port', '5900', '--autostart', '0', '--session', 'highperf',
            '--density', 'auto', '--view-only', '1', '--clipboard', '0']
    with studio_on_desktop(args) as (dev, _, _, guard):
        report['windowOnIsolatedNonInputDesktop'] = guard()
        if not report['windowOnIsolatedNonInputDesktop']:
            raise RuntimeError('The viewer left the isolated desktop before the synthetic local preflight')
        report['visibility'] = dev.js('document.visibilityState')
        dev.js("""document.body.innerHTML='<div id=qa style="position:fixed;left:0;top:0;width:64px;height:64px;'
                  + 'background:#e72c50;z-index:999999"></div>';window.qaEvents=0;
                  document.querySelector('#qa').addEventListener('pointermove',()=>window.qaEvents++);true""")
        dev.call('Input.dispatchMouseEvent',type='mouseMoved',x=16,y=16,button='none')
        report['targetedDevtoolsPointerEvent'] = bool(dev.js('window.qaEvents===1'))
        image = capture(dev, 12, 12, 12, 12)
        red, green, blue = image.getpixel((3,3))
        report['syntheticComposedPixel'] = red > 180 and green < 80 and 50 < blue < 133
        report['desktopGuardRemained'] = guard()
        report['passed'] = all(report[k] for k in ('windowOnIsolatedNonInputDesktop','targetedDevtoolsPointerEvent',
                                                    'syntheticComposedPixel','desktopGuardRemained'))


def live(report, flag_override=None, codec=None, expect_single=False, toggle_cursor=False, native_gpu='0'):
    target = saved_mac()
    user, password = credential_file().read_text(encoding='utf-8-sig').splitlines()[:2]
    credentials = json.dumps({'username':user, 'password':password}).encode()
    args = ['--host', target['Host'], '--port', str(target['Port']), '--autostart', '0', '--session', 'highperf',
            '--density', '4k', '--view-only', '0', '--clipboard', '0', '--native-gpu', native_gpu, '--credentials-stdin', '1']
    if codec:
        args.extend(('--codec',codec))
    report['codecSelection'] = codec or 'auto'
    report['nativeGpuSelection'] = native_gpu
    with studio_on_desktop(args, credentials) as (dev, _, _, windows_guard):
        report['isolatedWindowsDesktop'] = windows_guard()
        if not report['isolatedWindowsDesktop']:
            raise RuntimeError('No isolated Windows viewer before starting the Mac connection')
        tap = TAP
        if flag_override:
            little = 'true' if flag_override == 'le' else 'false'
            tap = tap.replace('qaCursorOffer.push({little:buf.getUint32(6,true),big:buf.getUint32(6)});',
                              '{ bytes=bytes.slice(); const word=new DataView(bytes.buffer);'
                              f' word.setUint32(6,5,{little});'
                              ' qaCursorOffer.push({little:word.getUint32(6,true),big:word.getUint32(6)}); }')
            tap = tap.replace('return send.apply(this,arguments);', 'return send.call(this,sock,bytes);')
        report['negotiationOverride'] = flag_override
        dev.call('Page.addScriptToEvaluateOnNewDocument', source=tap)
        dev.js("document.querySelector('#start .primary').click()")
        wait_for(lambda:dev.js("location.pathname.endsWith('/ard.html')"), 10, 'Start did not open the viewer')
        dev.js(tap)
        handled = set()

        def ready():
            if 'login' not in handled and dev.js("!!document.querySelector('#noVNC_credentials_dlg.noVNC_open')"):
                submit_login(dev)
                handled.add('login')
            if 'picker' not in handled and dev.js("!!document.querySelector('#noVNC_ard_type_dlg.noVNC_open')"):
                dev.js("document.querySelector('input[name=ard_display][value=virtual]').click()")
                if not dev.js("document.querySelector('input[name=ard_quality][value=highperf]').disabled"):
                    dev.js("document.querySelector('input[name=ard_quality][value=highperf]').click();"
                           "document.querySelector('#noVNC_ard_type_continue').click()")
                    handled.add('picker')
            state = snapshot(dev)
            return state if state['streaming'] and state['connected'] and state['encrypted'] and state['media']==[3840,2160] else None

        state = wait_for(ready, 27, 'The encrypted fixed-4K virtual session did not start')
        report['session'] = state
        report['virtualDisplayId'] = fixture_display_id(dev)
        report['selectedPresentation'] = dev.js(PATH_STATE)
        if not windows_guard():
            raise RuntimeError('The viewer left the isolated Windows desktop before the Mac fixture')
        if report['selectedPresentation']['nativeVisible'] or 'D3D' in (report['selectedPresentation']['renderer'] or ''):
            raise RuntimeError('Selected native presentation has no DOM media pixels for independent fixture authentication; no input sent')
        with mac_native_fixture(lifetime=48,workload='scale-probe',dev=dev) as fixture:
            report['virtualFixture'] = fixture.audit
            extent = state['media']
            display = fixture.scale_screen()
            if [round(n*display['backingScale']) for n in display['logicalPoints']]!=extent:
                raise RuntimeError('The Mac fixture is not the 4K frame source')

            def safe_geometry():
                geom = fixture.geometry()
                return geom['screenNumber']==fixture.audit['targetDisplay'] and geom['onScreen']==1 and bool(
                    geom['activeSpace']) and geom['sessionLocked']!=1 and [geom['width'],geom['height']]==display['logicalPoints']

            wait_for(lambda:fixture.text_focus() and safe_geometry(),6,'The isolated Mac input fixture did not become visible and key')
            nonce, region, _ = fixture.text_reference()
            fix = {'size':extent,'region':region,'nonce':nonce}
            dev.js(PROBE)
            coords = [(900+240*column, 1280) for column in range(8)]
            strip = [782,1234,1980,125]
            report['fixtureDisplay'] = display
            report['flatFixtureRoiBacking'] = strip
            report['samples'] = samples = []

            def probe(point=None, pixels=False):
                return dev.js('qaCursorGhost('+json.dumps(fix)+','+json.dumps(point)+','+
                              json.dumps(strip if pixels else None)+')',timeout=3)

            wait_for(probe,6,'Both fixture-only visual nonce bands did not authenticate the decoded 4K surface')
            report['fixtureVisualNonceMatched'] = True
            report['authenticatedPresentation'] = dev.js(PATH_STATE)

            def send(point, event='mouseMoved', drag=False):
                if not windows_guard() or not safe_geometry() or not fixture.text_focus():
                    raise RuntimeError('A test-window scope changed before targeted input')
                report['lastRequestedInput'] = [event,point,drag]

                def guarded_hit():
                    valid = probe(point)
                    report['lastInputGuard'] = ({'hitRfb':valid['hitRfb'],'hitKind':valid['hitKind'],
                                                 'visualReceipt':valid['receipt']} if valid else None)
                    return valid if valid and (valid['hitRfb'] or
                        (drag or event=='mouseReleased') and valid['hitKind']=='rfb-drag-proxy') else None

                valid = wait_for(guarded_hit,.6,'The point did not hit the authenticated virtual fixture surface')
                x,y = valid['css']
                button = 'left' if drag or event!='mouseMoved' else 'none'
                dev.call('Input.dispatchMouseEvent',type=event,x=x,y=y,button=button,
                         buttons=int(event=='mousePressed' or event=='mouseMoved' and drag),
                         **({'clickCount':1} if event!='mouseMoved' else {}))

            def sample(name,point,delay):
                start=time.perf_counter()
                time.sleep(delay)
                metric=probe(point,pixels=True)
                if not metric:
                    raise RuntimeError('The authenticated synthetic flat strip could not be read')
                if not safe_geometry() or not fixture.text_focus():
                    raise RuntimeError('A guarded test window changed before accepting pixel metrics')
                metric.update(stage=name,requestedBacking=point,minimumWaitMs=round(delay*1000),
                              sampledAfterMs=round((time.perf_counter()-start)*1000),
                              cursorShapeCount=len(metric['cursorShapes']))
                samples.append(metric)

            send(coords[0]); sample('parkA',coords[0],.35)
            for point in coords[1:]:
                send(point); sample('moveAB',point,.025)
            sample('stopB80',coords[-1],.08); sample('parkB',coords[-1],.35)
            send(coords[0]); sample('stopA80',coords[0],.08); sample('parkA2',coords[0],.35)
            before = fixture.input_state()
            old_motion = fixture.motion_state()
            current = coords[0]
            send(current,event='mousePressed')
            try:
                wait_for(lambda:(s if (s:=fixture.input_state())['clicks']==before['clicks']+1 else None),
                         2,'The guarded Mac NSView did not receive the mouse-down')
                for current in coords[1:]:
                    send(current,drag=True); sample('dragAB',current,.025)
                sample('dragHeldB',current,.25)
            finally:
                send(current,event='mouseReleased')
            sample('dragReleasedB',current,.30)
            down = fixture.input_state()
            motion = fixture.motion_state()
            report['macInputEvidence'] = {'mouseDown':[down['x'],down['y']], 'mouseDownExpected':coords[0],
                'dragEndpoint':[motion['dragX'],motion['dragY']], 'dragEndpointExpected':coords[-1],
                'dragCount':motion['dragCount']-old_motion['dragCount'],'finalVisualReceipt':samples[-1]['receipt']}
            if codec == 'h264':
                start=probe()
                at=time.perf_counter()
                time.sleep(3)
                end=probe()
                elapsed=time.perf_counter()-at
                if not start or not end:
                    raise RuntimeError('The authenticated surface was not readable across the update interval')
                report['animatedFixtureUpdates'] = {'seconds':round(elapsed,3),'startCommits':start['commits'],
                    'endCommits':end['commits'],'commitsPerSecond':round((end['commits']-start['commits'])/elapsed,2),
                    'cadenceLayer':'viewer commits while the fixture lower third changes; one ROI guard at each endpoint'}
            report['desktopGuardRemained'] = windows_guard()
            receipts_match = samples[-1]['receipt']==[down['clicks']%16,motion['dragCount']%16]
            down_error = max(abs(a-b) for a,b in zip(coords[0],[down['x'],down['y']]))
            drag_error = max(abs(a-b) for a,b in zip(coords[-1],[motion['dragX'],motion['dragY']]))
            report['passed'] = (report['desktopGuardRemained'] and receipts_match and max(down_error,drag_error)<=4 and
                                report['macInputEvidence']['dragCount']>=1 and bool(samples[-1]['flags']) and
                                (not codec or all(s['codec']==codec for s in samples)))
            if expect_single:
                report['singleCursorChecks'] = checks = {
                    'negotiatedBigEndianFlag5':all(sample['flags'] and all(f['big']==5 for f in sample['flags']) for sample in samples),
                    'videoHadNoCursor':all(not sample['cursorShapes'] for sample in samples),
                    'localCursorStayedConfigured':all(sample['local']['css'] not in ('none','auto') or
                        (sample['local']['softwareVisible'] and (sample['local']['softwarePixels'] or 0)>0) for sample in samples),
                    'captureWithoutCursorApplied':all(sample['local']['captureWithoutCursor'] is True for sample in samples),
                }
                report['passed'] = report['passed'] and all(checks.values())
            if toggle_cursor:
                report['settingsControl'] = setting_results=[]
                for checked in (False,True):
                    setting = {'requestedLocalCursor':checked}
                    setting_results.append(setting)
                    if not windows_guard() or not safe_geometry() or not fixture.text_focus() or not probe(coords[-1]):
                        raise RuntimeError('The guarded test window changed before exercising cursor preference')
                    action = """(()=>{
                        const checkbox=document.querySelector('#noVNC_setting_ardHpShowLocalCursor');
                        if (!checkbox||checkbox.disabled||checkbox.checked===WANTED) return false;
                        window.qaCursorPrevious=window.qaCursorBinding;
                        checkbox.click();
                        return checkbox.checked===WANTED;
                    })()""".replace('WANTED', json.dumps(checked))
                    if not dev.js(action):
                        raise RuntimeError('The regular high-performance cursor checkbox was unavailable')
                    expect_flag = 5 if checked else 1

                    def setting_revealed():
                        info = dev.js("""(()=>{
                            const {rfb,hp,initial}=qaCursorPrevious;
                            return {sameSession:rfb._ardHp===hp,active:hp?.state==='streaming',
                                newSink:!!hp?._sink&&hp._sink!==initial,
                                ready:hp?._sink?._fullShown===true,captureWithout:rfb._ardHpCursorCaptureWithout??null,
                                offer:window.qaCursorOffer?.at(-1)??null};
                        })()""")
                        setting['negotiation'] = info
                        return (info['sameSession'] and info['active'] and info['newSink'] and info['ready'] and
                                info['captureWithout'] is checked and (info['offer'] or {}).get('big')==expect_flag)

                    wait_for(setting_revealed,7,'The cursor preference did not switch the same virtual media session')
                    if fixture_display_id(dev)!=fixture.audit['targetDisplay']:
                        raise RuntimeError('The control changed the virtual display identity')
                    dev.js(PROBE)
                    wait_for(probe,4,'The new media surface did not authenticate the original synthetic window')
                    send(coords[-2]); send(coords[-1]); time.sleep(.35)
                    observed = probe(coords[-1],pixels=True)
                    if not observed:
                        raise RuntimeError('The cursor preference surface could not be authenticated and read')
                    setting['observation'] = observed
                    shape_count=len(observed['cursorShapes'])
                    local=observed['local']
                    local_visible=local['css'] not in ('none','auto') or (local['softwarePixels'] or 0)>0
                    setting['passed'] = ((shape_count==0 and local_visible) if checked else
                        (shape_count==1 and not local_visible and abs(observed['cursorShapes'][0]['x']-coords[-1][0])<=12))
                report['passed'] = report['passed'] and all(setting['passed'] for setting in setting_results)


def summarize(samples):
    def stage_group(stage):
        if stage.startswith('move'):
            return 'move'
        if stage=='dragAB':
            return 'drag'
        return 'parkOrStop'

    phase = {}
    previous = None
    for sample in samples:
        group = phase.setdefault(stage_group(sample['stage']), dict(samples=0, samplesWithBakedShape=0,
            maxBakedShapes=0, configuredLocalCursor=0, softwareLocalCursor=0, bakedNearRequested=0,
            bakedNearPreviousStep=0))
        group['samples'] += 1
        local = sample['local']
        group['configuredLocalCursor'] += local['css'] not in ('none','auto') or local['softwareVisible']
        group['softwareLocalCursor'] += local['softwareVisible']
        shapes = sample['cursorShapes']
        group['samplesWithBakedShape'] += bool(shapes)
        group['maxBakedShapes'] = max(group['maxBakedShapes'],len(shapes))
        position = sample['requestedBacking'][0]
        group['bakedNearRequested'] += any(abs(shape['x']-position)<=12 for shape in shapes)
        if previous is not None and previous!=position:
            group['bakedNearPreviousStep'] += any(abs(shape['x']-previous)<=12 for shape in shapes)
        previous = position
    return phase


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--preflight', action='store_true')
    mode.add_argument('--live-mac', action='store_true')
    parser.add_argument('--codec', choices=['h264','hevc'])
    parser.add_argument('--native-gpu', choices=['0','auto'], default='0')
    parser.add_argument('--expect-single', action='store_true', help='require the fixed offer and local-only cursor for every sample')
    parser.add_argument('--toggle-cursor', action='store_true', help='exercise the real cursor preference OFF and ON on the same session')
    parser.add_argument('--offer-override', choices=['le','be'], help='diagnostic only: send fixed bit mask 5 in this byte order')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    if (args.offer_override or args.codec or args.expect_single or args.native_gpu!='0') and not args.live_mac:
        parser.error('cursor and codec options require --live-mac')
    if args.expect_single and args.offer_override:
        parser.error('--expect-single must run the unmodified offer')
    if args.toggle_cursor and not args.expect_single:
        parser.error('--toggle-cursor requires --expect-single')
    report = {'buildSha256':studio_release_hash(EXE)}
    try:
        if args.preflight:
            preflight(report)
        else:
            live(report,args.offer_override,args.codec,args.expect_single,args.toggle_cursor,args.native_gpu)
    except Exception as error:
        # DevTools exceptions may contain evaluated parameters. Keep them out
        # of the report and console. Locally authored guard failures are safe.
        report['failure'] = str(error) if type(error) is RuntimeError and 'DevTools' not in str(error) and not str(error).startswith('{') else type(error).__name__
        report['passed'] = False
    finally:
        if report.get('samples'):
            report['stages'] = summarize(report['samples'])
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    raise SystemExit(0 if report.get('passed') else 1)
