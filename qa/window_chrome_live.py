"""Exercise real release window chrome on an isolated Windows desktop."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
import ipaddress
import json
import os
from pathlib import Path
import re
import socket
import tempfile
from threading import Thread
import time
from types import SimpleNamespace
from uuid import uuid4

import pythoncom
from websockets.sync.client import connect
import win32api
import win32con
import win32cred
import win32gui
import win32process
from win32com.client import GetObject

from hp_cursor_ghost import (EXE, desktop_name, input_name, isolated_desktop, launch, set_thread_desktop,
                             thread_desktop, valid_window)
from launcher_live import session_credential, studio_child
from legacy_session import DevTools, viewer_endpoint, wait_for
from mac_fixture import credential_file, saved_mac
from native_render import serve_transient_ard
from saved_mac_direct import host_kind, original_session, stop_child, tcp_states
from studio_display import snapshot, studio_release_hash


USER = c.WinDLL('user32',use_last_error=True)
USER.SetThreadDpiAwarenessContext.argtypes=[c.c_void_p]
USER.SetThreadDpiAwarenessContext.restype=c.c_void_p
USER.GetDpiForWindow.argtypes=[w.HWND]
USER.GetDpiForWindow.restype=w.UINT
USER.IsZoomed.argtypes=[w.HWND]
USER.IsZoomed.restype=w.BOOL
USER.MapVirtualKeyW.argtypes=[w.UINT,w.UINT]
USER.MapVirtualKeyW.restype=w.UINT
USER.GetDoubleClickTime.argtypes=[]
USER.GetDoubleClickTime.restype=w.UINT
USER.AttachThreadInput.argtypes=[w.DWORD,w.DWORD,w.BOOL]
USER.AttachThreadInput.restype=w.BOOL
USER.PeekMessageW.argtypes=[c.POINTER(w.MSG),w.HWND,w.UINT,w.UINT,w.UINT]
USER.PeekMessageW.restype=w.BOOL
for _api in (USER.SetFocus,USER.SetActiveWindow):
    _api.argtypes=[w.HWND]
    _api.restype=w.HWND
for _api in (USER.GetFocus,USER.GetActiveWindow):
    _api.argtypes=[]
    _api.restype=w.HWND


@contextmanager
def physical_coordinates():
    previous=USER.SetThreadDpiAwarenessContext(c.c_void_p(-4))
    if not previous:
        raise c.WinError(c.get_last_error())
    try:
        yield
    finally:
        USER.SetThreadDpiAwarenessContext(previous)


def state(hwnd):
    left,top,right,bottom=win32gui.GetWindowRect(hwnd)
    _,_,width,height=win32gui.GetClientRect(hwnd)
    dpi=USER.GetDpiForWindow(hwnd)
    if not dpi:
        raise RuntimeError('The isolated window had no measurable DPI')
    monitor=win32api.GetMonitorInfo(win32api.MonitorFromWindow(hwnd,win32con.MONITOR_DEFAULTTONEAREST))
    return {'zoomed':bool(USER.IsZoomed(hwnd)),'minimized':bool(win32gui.IsIconic(hwnd)),
            'outer':[left,top,right,bottom],'physicalClient':[width,height],
            'logicalClient':[round(width*96/dpi,2),round(height*96/dpi,2)],'dpi':dpi,
            'monitorBounds':list(monitor['Monitor']),'workArea':list(monitor['Work'])}


@contextmanager
def local_service(*, original=False):
    listener=socket.socket()
    listener.bind(('127.0.0.1',0)); listener.listen(1); listener.settimeout(40)
    event={'mode':'Original' if original else 'Dynamic'}
    def receive():
        while True:
            try:
                conn,peer=listener.accept()
            except OSError:
                return
            try:
                if event['mode']=='Original':
                    accepted=SimpleNamespace(accept=lambda:(conn,peer))
                    serve_transient_ard(accepted,'initial',event)
                else:
                    with conn as stream:
                        event['loopbackConnection']=True
                        stream.settimeout(12)
                        stream.sendall(b'RFB 003.889\n')
                        if stream.recv(12):
                            stream.sendall(b'\x01\x1e')
                        while stream.recv(4096):
                            pass
            except (OSError,AssertionError,EOFError):
                # HEVC media isn't part of this loopback title-bar fixture.
                pass
    worker=Thread(target=receive,daemon=True)
    worker.start()
    try:
        yield listener.getsockname()[1],event
    finally:
        listener.close()
        worker.join(timeout=.3)


@contextmanager
def configs(directory, endpoint_ports, *, host='127.0.0.1', user='fixture', password='fixture'):
    folder=Path(directory,'PerchDesk')
    folder.mkdir()
    (folder/'language.json').write_text('"en"',encoding='utf-8')
    profiles={}
    targets=[]
    try:
        for label,port in endpoint_ports.items():
            for mode in ('Dynamic','Original'):
                identifier='qa-window-'+uuid4().hex
                key='PerchDesk/Profile/'+identifier
                session_credential(key,password)
                targets.append(key)
                profiles[label,mode]={'id':identifier,'name':f'Window test {label}', 'host':host,
                    'port':str(port),'screen':mode,'username':user,'remember':True,'read_only':True,
                    'clipboard':False,'reconnect':False}
        (folder/'profiles.json').write_text(json.dumps(list(profiles.values())),encoding='utf-8')
        yield profiles
    finally:
        for key in targets:
            win32cred.CredDelete(key,win32cred.CRED_TYPE_GENERIC)


@contextmanager
def release_window(directory, arguments, *, mode='Dynamic'):
    with socket.socket() as reserve:
        reserve.bind(('127.0.0.1',0)); debug=reserve.getsockname()[1]
    with (isolated_desktop() as (desktop,name,active), physical_coordinates(),
          tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as web):
        env={**os.environ,'LOCALAPPDATA':str(directory),'PERCHDESK_LANGUAGE':'en','WEBVIEW2_USER_DATA_FOLDER':web,
             'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={debug} '
                                                      '--remote-debugging-address=127.0.0.1 --mute-audio --disable-audio-output'}
        pythoncom.CoInitialize()
        try:
            with launch(EXE,name,arguments,env,studio=False) as child:
                def owned(pid):
                    hwnd=valid_window(desktop,name,active,pid)
                    return hwnd if hwnd and min(state(hwnd)['physicalClient'])>=240 else None
                main=None
                pid=None
                try:
                    main=wait_for(lambda:owned(child.pid),8,'The isolated launcher did not create its main HWND')
                    if mode!='Dynamic':
                        yield main,lambda:owned(child.pid)==main,None,(desktop,name,active)
                        return
                    pid,_=wait_for(lambda:studio_child(child.pid,EXE),9,'The real launcher did not start Studio')
                    hwnd=None
                    try:
                        hwnd=wait_for(lambda:owned(pid),9,'The isolated Studio window did not appear')
                        url=wait_for(lambda:viewer_endpoint(debug),13,'The isolated Studio viewer did not start')
                        with connect(url,proxy=None) as websocket:
                            dev=DevTools(websocket)
                            try:
                                yield hwnd,lambda:owned(pid)==hwnd,dev,(desktop,name,active)
                            finally:
                                try:
                                    dev.js("window.ipc.postMessage('close')",timeout=2)
                                except Exception:
                                    pass
                    finally:
                        try:
                            stop_child(pid,hwnd or owned(pid))
                        except win32api.error:
                            pass
                finally:
                    if mode=='Dynamic' and pid is None and (retrieved:=studio_child(child.pid,EXE)):
                        try:
                            stop_child(retrieved[0],owned(retrieved[0]))
                        except win32api.error:
                            pass
                    if main:
                        win32gui.PostMessage(main,win32con.WM_CLOSE,0,0)
        finally:
            pythoncom.CoUninitialize()


def require_window(guard):
    if not guard():
        raise RuntimeError('The test HWND was not on its non-input desktop')


def mouse(dev,x,y,click_count=None):
    if click_count is None:
        dev.call('Input.dispatchMouseEvent',type='mouseMoved',x=x,y=y,button='none',timeout=3)
        return
    for kind,buttons in (('mousePressed',1),('mouseReleased',0)):
        dev.call('Input.dispatchMouseEvent',type=kind,x=x,y=y,button='left',buttons=buttons,clickCount=click_count,timeout=3)


def studio_title_point(dev):
    return dev.js("""(()=>{
        const h=document.querySelector('#deskBar'); if(!h) return null;
        const r=h.getBoundingClientRect(), x=r.left+r.width*.34, y=r.top+r.height/2;
        const hit=document.elementFromPoint(x,y);
        return hit?.closest('#deskBar')===h && !hit.closest('button') ? [x,y] : null;
    })()""",timeout=3)


def studio_double_click(dev, guard):
    require_window(guard)
    x,y=wait_for(lambda:studio_title_point(dev),4,'No unoccupied area in the isolated Studio title bar')
    mouse(dev,x,y)
    mouse(dev,x,y,1)
    time.sleep(.05)
    mouse(dev,x,y,2)


def native_title_button_center(hwnd,guard):
    from pywinauto.uia_element_info import UIAElementInfo

    require_window(guard)
    buttons=UIAElementInfo(hwnd).descendants(control_type='Button')
    match=[button for button in buttons if button.enabled and
           (button.name.endswith('Maximize') or button.name.endswith('Restore window'))]
    if len(match)!=1:
        raise RuntimeError('The active native caption button geometry was unavailable')
    rectangle=match[0].rectangle
    return win32gui.ScreenToClient(hwnd,((rectangle.left+rectangle.right)//2,(rectangle.top+rectangle.bottom)//2))


def native_window_clicks(hwnd,guard,x,y,count,interval=.1):
    require_window(guard)
    width,height=state(hwnd)['physicalClient']
    if not 4<x<width-4 or not 4<y<height-4:
        raise RuntimeError('The intended caption click was outside the verified window')

    def send(kind,buttons,location):
        win32gui.SendMessageTimeout(hwnd,kind,buttons,location,win32con.SMTO_ABORTIFHUNG,500)

    for step in range(count):
        xy=(x+step*2)|(y<<16)
        send(win32con.WM_MOUSEMOVE,0,xy)
        send(win32con.WM_LBUTTONDOWN,win32con.MK_LBUTTON,xy)
        time.sleep(.047)
        send(win32con.WM_MOUSEMOVE,win32con.MK_LBUTTON,xy+1)
        send(win32con.WM_LBUTTONUP,0,xy+1)
        if step+1<count:
            time.sleep(max(.015,interval-.047))


def with_private_focus(hwnd,guard,scope,action):
    desktop,name,active=scope
    result={}

    def invoke():
        own_tid=win32api.GetCurrentThreadId()
        original=thread_desktop(own_tid)
        if name==active or input_name()!=active or not set_thread_desktop(desktop):
            result['bound']=False
            return
        try:
            result['bound']=desktop_name(thread_desktop(own_tid))==name and input_name()==active
            require_window(guard)
            if not result['bound']:
                return
            target_tid,_=win32process.GetWindowThreadProcessId(hwnd)
            # Create only this worker's message queue. The target is already
            # verified in the same non-input desktop and belongs to this run.
            message=w.MSG()
            USER.PeekMessageW(c.byref(message),None,0,0,0)
            result['attached']=bool(USER.AttachThreadInput(own_tid,target_tid,True))
            if not result['attached']:
                result['attachWinError']=c.get_last_error()
                return
            try:
                USER.SetActiveWindow(hwnd)
                USER.SetFocus(hwnd)
                result['activeOnPrivateQueue']=USER.GetActiveWindow()==hwnd
                result['focusedOnPrivateQueue']=USER.GetFocus()==hwnd
                if result['activeOnPrivateQueue'] and result['focusedOnPrivateQueue'] and input_name()==active:
                    action()
                    result['actionSent']=True
            finally:
                USER.AttachThreadInput(own_tid,target_tid,False)
        finally:
            result['inputDesktopUnchanged']=input_name()==active
            set_thread_desktop(original)

    with ThreadPoolExecutor(max_workers=1) as worker:
        worker.submit(invoke).result()
    if not result.get('actionSent'):
        require_window(guard)
        action()
    return result


def native_double_click(hwnd,guard,scope):
    _,y=native_title_button_center(hwnd,guard)
    x=round(state(hwnd)['physicalClient'][0]*.33)
    configured=USER.GetDoubleClickTime()
    interval=min(.4,configured*.0008)
    result=with_private_focus(hwnd,guard,scope,lambda:native_window_clicks(hwnd,guard,x,y,2,interval=interval))
    result.update(configuredDoubleClickMs=configured,requestedReleaseIntervalMs=round(interval*1000))
    return result


def studio_caption_state(dev):
    return dev.js("""(()=>{
        const labels=[...document.querySelectorAll('#deskBar button')].map(b=>b.getAttribute('aria-label'));
        return {maximizeLabel:labels.find(x=>x&&/maximiz|restore/i.test(x))??null,
            fullLabel:labels.find(x=>x&&/full.?screen/i.test(x))??null,
            fullClass:document.documentElement.classList.contains('deskFullscreen')};
    })()""")


def full_point(dev):
    return dev.js("""(()=>{
        const actual=[...document.querySelectorAll('#deskBar button')].find(b=>/full.?screen/i.test(b.getAttribute('aria-label')||''));
        if (!actual) return null;
        const r=actual.getBoundingClientRect(), x=(r.left+r.right)/2, y=(r.top+r.bottom)/2;
        return document.elementFromPoint(x,y)?.closest('button')===actual?[x,y]:null;
    })()""")


def fullscreen_control(hwnd, guard, dev, entering):
    require_window(guard)
    if not entering:
        width=dev.js('innerWidth')
        mouse(dev,width*.34,.5)
    x,y=wait_for(lambda:full_point(dev),4,'Studio title-bar fullscreen control could not be hit')
    mouse(dev,x,y)
    mouse(dev,x,y,1)
    def changed():
        current=state(hwnd)
        caption=studio_caption_state(dev)
        return {**current,'caption':caption} if caption['fullClass']==entering and (current['outer']==current['monitorBounds'])==entering else None
    return wait_for(changed,4,'Studio did not apply the fullscreen control to its real HWND')


def same_size(left,right,tolerance=2):
    return all(abs(a-b)<=tolerance for a,b in zip(left,right))


def settle(hwnd, predicate, label, timeout=3):
    previous=None
    def unchanged():
        nonlocal previous
        current=state(hwnd)
        passed=predicate(current) and previous==current
        previous=current
        return current if passed else None
    return wait_for(unchanged,timeout,label)


def native_caption(hwnd, guard, names):
    from comtypes import COMError
    from pywinauto.controls.uiawrapper import UIAWrapper
    from pywinauto.uia_element_info import UIAElementInfo

    require_window(guard)
    def invoke():
        require_window(guard)
        root=UIAElementInfo(hwnd)
        try:
            candidates=[node for node in root.descendants(control_type='Button') if node.enabled and
                        any(node.name.casefold().endswith(name.casefold()) for name in names)]
            if len(candidates)!=1:
                return None
            UIAWrapper(candidates[0]).invoke()
            return True
        except COMError:
            return None
    wait_for(invoke,2,'The native viewer has no available accessible control for '+names[0])


def native_exit_button_visible(hwnd):
    from comtypes import COMError
    from pywinauto.uia_element_info import UIAElementInfo

    try:
        return any(node.enabled and node.name.endswith('Exit full screen') and not node.element.CurrentIsOffscreen
                   for node in UIAElementInfo(hwnd).descendants(control_type='Button'))
    except COMError:
        return False


def hover_reveal_native_toolbar(hwnd,guard,scope,report):
    require_window(guard)
    width=state(hwnd)['physicalClient'][0]
    def move():
        for step in range(10):
            xy=(width//3+step)|(1<<16)
            win32gui.SendMessageTimeout(hwnd,win32con.WM_MOUSEMOVE,0,xy,win32con.SMTO_ABORTIFHUNG,500)
            time.sleep(.055)
    report['nativeTopEdgeFocus']=with_private_focus(hwnd,guard,scope,move)
    return native_exit_button_visible(hwnd)


def measure(label, report, func):
    try:
        report[label]=func()
    except (OSError,RuntimeError,ValueError) as error:
        report[label]={'error':str(error)}


def native_fullscreen_size(current):
    left,top,right,bottom=current['monitorBounds']
    return current['physicalClient']==[right-left,bottom-top] and not current['zoomed']


def native_key(hwnd,guard,key):
    require_window(guard)
    payload=1|(USER.MapVirtualKeyW(key,0)<<16)
    for kind,flags in ((win32con.WM_KEYDOWN,0),(win32con.WM_KEYUP,0xC0000000)):
        win32gui.SendMessageTimeout(hwnd,kind,key,payload|flags,win32con.SMTO_ABORTIFHUNG,500)
        time.sleep(.05)


def exercise_chrome(hwnd,guard,dev,scope,report,connection=None):
    report['start']=state(hwnd)
    if dev:
        report['start']['caption']=studio_caption_state(dev)
    def observe(label, action):
        measure(label,report,action)
        if connection and 'error' not in report[label]:
            report[label]['connection']=connection()

    def double_click():
        if dev:
            studio_double_click(dev,guard)
        else:
            report['nativeDoubleClickFocus']=native_double_click(hwnd,guard,scope)
    def zoom(want, action=double_click):
        action()
        current=settle(hwnd,lambda s:s['zoomed']==want and
            (not same_size(s['logicalClient'],report['start']['logicalClient']) if want else
             same_size(s['logicalClient'],report['start']['logicalClient'])),
            'The window did not settle after the requested maximization change')
        if dev:
            current['caption']=studio_caption_state(dev)
        return current
    observe('doubleClickMaximize',lambda:zoom(True))
    if state(hwnd)['zoomed']:
        observe('doubleClickRestore',lambda:zoom(False))
    if dev and not state(hwnd)['zoomed']:
        observe('titleBarEnterFullscreen',lambda:fullscreen_control(hwnd,guard,dev,True))
        if studio_caption_state(dev)['fullClass']:
            observe('titleBarExitFullscreen',lambda:fullscreen_control(hwnd,guard,dev,False))
    elif not dev:
        if not state(hwnd)['zoomed'] and 'error' in report['doubleClickMaximize']:
            def direct_button_click():
                x,y=native_title_button_center(hwnd,guard)
                report['nativeClickControlFocus']=with_private_focus(hwnd,guard,scope,
                    lambda:native_window_clicks(hwnd,guard,x,y,1))
            observe('nativeDirectedClickControl',lambda:zoom(True,direct_button_click))
            if not state(hwnd)['zoomed']:
                observe('nativeMaximizeButton',lambda:zoom(True,lambda:native_caption(hwnd,guard,['Maximize'])))
        if state(hwnd)['zoomed']:
            observe('nativeRestoreButton',lambda:zoom(False,lambda:native_caption(hwnd,guard,['Restore window','Restore'])))

        def native_fullscreen(entering):
            names=['Enter full screen','Full screen'] if entering else ['Exit full screen']
            reveal=None
            if not entering:
                # The original-screen toolbar starts hidden in full screen.
                if native_exit_button_visible(hwnd):
                    reveal='already visible'
                elif hover_reveal_native_toolbar(hwnd,guard,scope,report):
                    reveal='top-edge HWND pointer movement'
                else:
                    native_key(hwnd,guard,win32con.VK_F10)
                    reveal='targeted F10'
                report['nativeFullscreenExitReveal']=reveal
            native_caption(hwnd,guard,names)
            result=settle(hwnd,lambda s:native_fullscreen_size(s)==entering and
                          (entering or same_size(s['logicalClient'],report['start']['logicalClient'])),
                          'Native fullscreen control did not settle to its intended window size')
            return result

        if not state(hwnd)['zoomed']:
            observe('nativeFullscreenEnter',lambda:native_fullscreen(True))
            if native_fullscreen_size(state(hwnd)):
                observe('nativeFullscreenExit',lambda:native_fullscreen(False))
                if native_fullscreen_size(state(hwnd)) and 'error' in report['nativeFullscreenExit']:
                    def exit_shortcut():
                        native_key(hwnd,guard,win32con.VK_F11)
                        return settle(hwnd,lambda s:not native_fullscreen_size(s),
                                      'The isolated native viewer did not respond to its F11 shortcut')
                    observe('nativeFullscreenExitShortcut',exit_shortcut)
    report['isolatedDesktopRemained']=guard()


def chrome(directory, profiles, expected, chrome_report):
    for mode in ('Dynamic','Original'):
        report=chrome_report.setdefault(mode,{})
        with release_window(directory,['--profile',profiles['A',mode]['id']],mode=mode) as (hwnd,guard,dev,scope):
            if dev:
                wait_for(lambda:studio_title_point(dev),5,'Studio title bar did not become visible')
            else:
                wait_for(lambda:'phaseAcknowledgedAt' in expected,6,'The loopback original-screen viewer did not authenticate')
            exercise_chrome(hwnd,guard,dev,scope,report)


def run_chrome(report):
    # A uses a real local original-screen handshake, B only for the application's local Studio page.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory, local_service(original=True) as (original,expected), local_service() as (studio,_):
        with configs(directory,{'A':studio,'B':original}) as profiles:
            profiles['A','Original']=profiles['B','Original']
            chrome(directory,profiles,expected,report)


def resize_normal(hwnd,guard,size):
    require_window(guard)
    before=state(hwnd)
    scale=before['dpi']/96
    delta=[round(n*scale)-old for n,old in zip(size,before['physicalClient'])]
    left,top,right,bottom=before['outer']
    win32gui.SetWindowPos(hwnd,0,0,0,right-left+delta[0],bottom-top+delta[1],
                         win32con.SWP_NOMOVE|win32con.SWP_NOACTIVATE|win32con.SWP_NOZORDER)
    return settle(hwnd,lambda now:not now['zoomed'] and same_size(now['logicalClient'],size),
                  'The isolated viewer did not settle to the requested normal size')


def studio_mini(dev,guard):
    require_window(guard)
    point=dev.js("""(()=>{
        const target=[...document.querySelectorAll('#deskBar button')].find(b=>/mini window/i.test(b.getAttribute('aria-label')||''));
        if(!target)return null;
        const r=target.getBoundingClientRect(),x=(r.left+r.right)/2,y=(r.top+r.bottom)/2;
        return document.elementFromPoint(x,y)?.closest('button')===target?[x,y]:null;
    })()""")
    if not point:
        raise RuntimeError('The isolated Studio mini-window control could not be hit')
    mouse(dev,*point,1)


def window_sizes(report):
    targets={'A':[1296,804],'B':[996,618]}
    report['savedTargetsLogical']=targets
    with (tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory,
          local_service() as (port_a,event_a),local_service() as (port_b,event_b)):
        events={'A':event_a,'B':event_b}
        with configs(directory,{'A':port_a,'B':port_b}) as profiles:
            def open_same(label,mode):
                result=events[label]
                result.pop('phaseAcknowledgedAt',None)
                result['mode']=mode
                return release_window(directory,['--profile',profiles[label,mode]['id']],mode=mode)

            def connected(label,mode,dev):
                if mode=='Original':
                    wait_for(lambda:'phaseAcknowledgedAt' in events[label],5,'No loopback authentication in the original-screen viewer')
                elif dev:
                    wait_for(lambda:studio_title_point(dev),4,'Studio did not show its real title bar')

            with open_same('A','Original') as (hwnd,guard,dev,_):
                connected('A','Original',dev)
                report['machineAWrite']=resize_normal(hwnd,guard,targets['A'])
                time.sleep(.25)

            with open_same('B','Dynamic') as (hwnd,guard,dev,_):
                connected('B','Dynamic',dev)
                report['machineBBeforeAnyWrite']=settle(hwnd,lambda _:True,'Second saved Mac did not open')
                report['machineBWrite']=resize_normal(hwnd,guard,targets['B'])
                time.sleep(.25)
                measure('machineBCloseMaximized',report,lambda:close_state(hwnd,guard,dev,'maximized'))

            with open_same('A','Dynamic') as (hwnd,guard,dev,_):
                connected('A','Dynamic',dev)
                report['machineACrossModeAfterB']=settle(hwnd,lambda _:True,'The first saved Mac did not reopen')
                measure('machineACloseFullscreen',report,lambda:close_state(hwnd,guard,dev,'fullscreen'))

            with open_same('B','Dynamic') as (hwnd,guard,dev,_):
                connected('B','Dynamic',dev)
                report['machineBReopenFromMaximized']=settle(hwnd,lambda _:True,'The second saved Mac did not reopen')
                measure('machineBCloseMini',report,lambda:close_state(hwnd,guard,dev,'mini'))

            for label in ('A','B'):
                with open_same(label,'Original') as (hwnd,guard,dev,_):
                    connected(label,'Original',dev)
                    report['machine'+label+'OriginalReopen']=settle(hwnd,lambda _:True,'The original-screen viewer did not reopen')

            report['checks']={
                'machineBInitiallyDidNotInheritA':not same_size(report['machineBBeforeAnyWrite']['logicalClient'],targets['A']),
                'machineASharesSizeAcrossModes':same_size(report['machineACrossModeAfterB']['logicalClient'],targets['A']),
                'machineBRestoresNormalAfterMaximized':same_size(report['machineBReopenFromMaximized']['logicalClient'],targets['B'])
                    and 'error' not in report['machineBCloseMaximized'] and not report['machineBReopenFromMaximized']['zoomed'],
                'machineARestoresNormalAfterFullscreen':same_size(report['machineAOriginalReopen']['logicalClient'],targets['A'])
                    and 'error' not in report['machineACloseFullscreen'] and not report['machineAOriginalReopen']['zoomed'],
                'machineBRestoresNormalAfterMini':same_size(report['machineBOriginalReopen']['logicalClient'],targets['B'])
                    and 'error' not in report['machineBCloseMini'] and not report['machineBOriginalReopen']['zoomed'],
            }
            report['passed']=all(report['checks'].values())


def close_state(hwnd,guard,dev,kind):
    if kind=='fullscreen':
        return fullscreen_control(hwnd,guard,dev,True)
    before=state(hwnd)
    if kind=='maximized':
        studio_double_click(dev,guard)
        return settle(hwnd,lambda s:s['zoomed'] and s['physicalClient']!=before['physicalClient'],
                      'The window did not settle to maximized before close')
    studio_mini(dev,guard)
    return settle(hwnd,lambda s:not s['zoomed'] and all(a<b for a,b in zip(s['logicalClient'],before['logicalClient'])),
                  'The window did not settle to API mini-window mode before close')


def updates_on_home(report):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        conf=Path(directory,'PerchDesk')
        conf.mkdir()
        (conf/'language.json').write_text('"en"',encoding='utf-8')
        with release_window(directory,[],mode='Home') as (hwnd,guard,_,_):
            from pywinauto.uia_element_info import UIAElementInfo

            require_window(guard)
            root=UIAElementInfo(hwnd)
            wait_for(lambda:root.descendants(control_type='Button',title='Connect'),5,'The isolated Home view was unavailable')
            buttons=root.descendants(control_type='Button')
            report['updateButtonOnHome']=any(b.enabled and b.name.endswith('Check for updates') for b in buttons)
            report['oldSettingsButtonOnHome']=any(b.enabled and b.name.endswith('Settings') for b in buttons)
            report['visibleAppVersions']=sorted({match for node in root.descendants(control_type='Text')
                for match in re.findall(r'(?<![\d.])0\.2\.\d+(?![\d.])',node.name)})


def check_no_user_windows(report):
    pythoncom.CoInitialize()
    try:
        entries=GetObject('winmgmts:').ExecQuery("SELECT ExecutablePath FROM Win32_Process WHERE Name='hu-remote.exe'")
        report['otherApplicationProcessesAtLaunch']=sum(not node.ExecutablePath or Path(node.ExecutablePath).resolve()!=EXE
                                                        for node in entries)
    finally:
        pythoncom.CoUninitialize()
    if report['otherApplicationProcessesAtLaunch']:
        raise RuntimeError('An existing user instance may have a Mac session; real Mac test skipped')


def live_mac(report):
    location=Path(os.environ['LOCALAPPDATA'],'PerchDesk','profiles.json')
    source=location.read_bytes()
    rows=json.loads(source)
    matches=[item for item in rows if host_kind(item.get('host',''))=='local-hostname' and not item.get('ssh') and
             item.get('auth','Mac')=='Mac' and item.get('remember')]
    if len(matches)!=1:
        raise RuntimeError('A unique saved direct test Mac could not be selected safely')
    host=matches[0]['host']
    port=int(matches[0]['port'])
    expected=ipaddress.ip_address(saved_mac()['Host'])
    user,password=credential_file().read_text(encoding='utf-8-sig').splitlines()[:2]
    size=[1260,786]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        with configs(directory,{'A':port},host=host,user=user,password=password) as profiles:
            for mode in ('Dynamic','Original'):
                result=report[mode]={}
                with ThreadPoolExecutor(max_workers=1) as monitor:
                    monitor.submit(check_no_user_windows,result).result()
                with release_window(directory,['--profile',profiles['A',mode]['id']],mode=mode) as (hwnd,guard,dev,scope):
                    _,pid=win32process.GetWindowThreadProcessId(hwnd)
                    if dev:
                        def ready():
                            require_window(guard)
                            viewer=snapshot(dev)
                            details=dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
                                const r=ui.rfb,s=r?._ardHp,sink=s?._sink;
                                if (!ui.connected||!r?.ardOnVirtualDisplay?.()||!r.viewOnly||
                                    new URLSearchParams(location.search).get('deskClipboard')!=='0'||
                                    !sink?._fullShown) return null;
                                if (!window.__qaChromeFirstRfb) window.__qaChromeFirstRfb=r;
                                return {sameSession:window.__qaChromeFirstRfb===r,virtual:true,readOnly:true,
                                    commits:sink.stats.commits,renderer:sink.stats.renderer??null};})""",timeout=3)
                            if not viewer['encrypted'] or not viewer['streaming'] or viewer['decoded']<=0 or not details:
                                return None
                            window=state(hwnd)['logicalClient']
                            if not same_size([viewer['viewport'][0]],[window[0]]):
                                return None
                            if not details['sameSession'] or not tcp_states(pid,port,expected)[1]:
                                raise RuntimeError('The encrypted session no longer matched the original test Mac')
                            return {**viewer,**details,'tcpPeerMatchesFixture':True}

                        def connection():
                            return wait_for(ready,12,'The same encrypted read-only virtual screen did not resume')

                        result['initialConnection']=connection()
                    else:
                        if not original_session(result,SimpleNamespace(pid=pid),hwnd,port,guard,expected):
                            raise RuntimeError('The physical-screen viewer could not be verified at the target Mac')

                        def connection():
                            require_window(guard)
                            if not tcp_states(pid,port,expected)[1]:
                                raise RuntimeError('The original-screen TCP peer changed')
                            return {'tcpPeerMatchesFixture':True}

                    exercise_chrome(hwnd,guard,dev,scope,result,connection)
                    if dev and not state(hwnd)['zoomed'] and not studio_caption_state(dev)['fullClass']:
                        result['normalSizeSaved']=resize_normal(hwnd,guard,size)
                        result['sizedConnection']=connection()
                    elif not dev:
                        result['crossModeRestoredSameMac']=same_size(result['start']['logicalClient'],size)
    report['savedProfileFileUnchanged']=source==location.read_bytes()


def verified(suite, report, expected_version):
    if report.get('failure'):
        return False
    tests=report['tests']
    if suite=='sizes':
        return tests.get('passed') is True
    if suite=='updates':
        return (tests.get('updateButtonOnHome') is True and tests.get('oldSettingsButtonOnHome') is False and
                expected_version in tests.get('visibleAppVersions',[]))
    dynamic=tests.get('Dynamic',{})
    original=tests.get('Original',{})
    def done(section,name):
        return bool(section.get(name)) and 'error' not in section[name]
    report['checks']={
        'studioDirectedDoubleClick':all(done(dynamic,name) for name in ('doubleClickMaximize','doubleClickRestore')),
        'studioFullscreenButton':all(done(dynamic,name) for name in ('titleBarEnterFullscreen','titleBarExitFullscreen')),
        'originalDirectedDoubleClick':all(done(original,name) for name in ('doubleClickMaximize','doubleClickRestore')),
        'originalCaptionMaximization':any(done(original,name) for name in ('doubleClickMaximize','nativeMaximizeButton',
                                                                            'nativeDirectedClickControl')) and
            (done(original,'doubleClickRestore') or done(original,'nativeRestoreButton')),
        'originalFullscreenButton':all(done(original,name) for name in ('nativeFullscreenEnter','nativeFullscreenExit')),
        'originalTopEdgeReveal':original.get('nativeFullscreenExitReveal')=='top-edge HWND pointer movement',
        'isolatedDesktopRemained':all(section.get('isolatedDesktopRemained') is True for section in (dynamic,original)),
    }
    if suite=='live':
        report['checks']['sameMacSharedNormalSize']=original.get('crossModeRestoredSameMac') is True
    return all(report['checks'].values())


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--suite',choices=('chrome','sizes','updates','live'),default='chrome')
    parser.add_argument('--verify',action='store_true',help='return nonzero if any required behavior was not confirmed')
    parser.add_argument('--version',default='0.2.9',help='expected version on the home screen')
    args=parser.parse_args()
    source='real read-only Mac' if args.suite=='live' else 'loopback fixture'
    report={'releaseSha256':studio_release_hash(EXE),'test':f'isolated non-input desktop; {source}',
            'globalInputUsed':False,'tests':{}}
    try:
        cases={'chrome':run_chrome,'sizes':window_sizes,'updates':updates_on_home,'live':live_mac}
        with ThreadPoolExecutor(max_workers=1) as worker:
            worker.submit(cases[args.suite],report['tests']).result()
    except (RuntimeError,OSError,ValueError) as error:
        report['failure']=str(error)
    finally:
        report['overallPass']=verified(args.suite,report,args.version)
        args.report.parent.mkdir(parents=True,exist_ok=True)
        args.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    if args.verify and not report['overallPass']:
        raise SystemExit(1)


if __name__=='__main__':
    main()
