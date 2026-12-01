"""Test production saved profiles without opening the network discovery UI."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes as c
from ctypes import wintypes as w
import ipaddress
import json
import os
from pathlib import Path
import re
import socket
import sys
import tempfile
import time
import traceback
from uuid import uuid4

from websockets.sync.client import connect
import pythoncom
import win32api
import win32con
import win32cred
import win32event
import win32gui
import win32process

from hp_cursor_ghost import EXE, client_size, isolated_desktop, launch, valid_window
from launcher_live import session_credential, studio_child
from legacy_session import DevTools, viewer_endpoint, wait_for
from mac_fixture import credential_file, saved_mac
from studio_display import snapshot, studio_release_hash


def host_kind(value):
    host = value.strip().lower().rstrip('.')
    if not host:
        return 'none'
    try:
        ipaddress.ip_address(host)
    except ValueError:
        return 'local-hostname' if host.endswith('.local') else 'other-hostname'
    return 'literal-ip'


class Tcp4(c.Structure):
    _fields_ = [(key,w.DWORD) for key in ('state','local','localPort','remote','remotePort','pid')]


class Tcp6(c.Structure):
    _fields_ = [('local',c.c_ubyte*16),('localScope',w.DWORD),('localPort',w.DWORD),('remote',c.c_ubyte*16),
                ('remoteScope',w.DWORD),('remotePort',w.DWORD),('state',w.DWORD),('pid',w.DWORD)]


def tcp_states(pid, destination_port, expected):
    table = c.WinDLL('iphlpapi').GetExtendedTcpTable
    table.argtypes = [c.c_void_p,c.POINTER(w.DWORD),w.BOOL,w.ULONG,w.DWORD,w.ULONG]
    table.restype = w.DWORD
    states = set()
    matched = False
    for family,row_type in ((socket.AF_INET,Tcp4),(socket.AF_INET6,Tcp6)):
        length = w.DWORD()
        table(None,c.byref(length),False,family,5,0)
        for _ in range(4):
            buffer = c.create_string_buffer(length.value)
            code = table(buffer,c.byref(length),False,family,5,0)
            if code!=122:
                break
        if code:
            raise OSError(f'Read-only Windows TCP table returned {code}')
        count = w.DWORD.from_buffer_copy(buffer).value
        rows = (row_type*count).from_buffer_copy(buffer,c.sizeof(w.DWORD))
        for row in rows:
            if row.pid!=pid or socket.ntohs(row.remotePort&0xffff)!=destination_port:
                continue
            states.add(row.state)
            if row.state!=5:
                continue
            address=ipaddress.ip_address(row.remote.to_bytes(4,sys.byteorder) if family==socket.AF_INET else bytes(row.remote))
            matched |= (address==expected or getattr(address,'ipv4_mapped',None)==expected)
    return states,matched


def stop_child(pid, hwnd):
    if not pid:
        return
    process = win32api.OpenProcess(win32con.PROCESS_TERMINATE|win32con.SYNCHRONIZE,False,pid)
    try:
        if hwnd:
            win32gui.PostMessage(hwnd,win32con.WM_CLOSE,0,0)
        if win32event.WaitForSingleObject(process,1800)==win32event.WAIT_TIMEOUT:
            win32process.TerminateProcess(process,1)
            win32event.WaitForSingleObject(process,5000)
    finally:
        process.Close()


def child_dialog(hwnd):
    if not hwnd or win32gui.GetClassName(hwnd)!='#32770':
        return None
    text=[]
    api=c.WinDLL('user32').SendMessageTimeoutW
    api.argtypes=[w.HWND,w.UINT,w.WPARAM,w.LPARAM,w.UINT,w.UINT,c.POINTER(c.c_size_t)]
    api.restype=w.LPARAM

    def visit(control,_):
        message=c.create_unicode_buffer(1024)
        result=c.c_size_t()
        if api(control,win32con.WM_GETTEXT,len(message),c.addressof(message),2,150,c.byref(result)):
            text.append(message.value.casefold())
        return True

    win32gui.EnumChildWindows(hwnd,visit,None)
    merged=' '.join(text)
    if any(x in merged for x in ('resolve mac address','resolve the mac address','no such host',
                                 '无法解析 mac 地址','이름을 확인','호스트를','11001')):
        return 'name-resolution'
    return 'other-startup-dialog'


def virtual_session(report, child, port, guard, child_guard, expected, remote_port):
    child_pid = None
    child_hwnd = None
    try:
        child_pid,entry = wait_for(lambda:studio_child(child.pid,EXE),7,'No Studio child reached the production saved-profile entry')
        report['childEntry'] = entry

        def browser_or_error():
            url=viewer_endpoint(port)
            if url:
                return url
            kind=child_dialog(child_guard(child_pid))
            if kind:
                report['isolatedStudioErrorDialog']=kind
                raise RuntimeError('Saved-profile Studio reported a startup error before opening its viewer page')

        url = wait_for(browser_or_error,17,'Saved-profile Studio did not create its viewer page')
        child_hwnd = wait_for(lambda:child_guard(child_pid),4,'The Studio child had no window on the isolated desktop')
        report['childIsolated'] = True
        with connect(url,proxy=None) as ws:
            dev = DevTools(ws)
            try:
                def ready():
                    if not guard() or child_guard(child_pid)!=child_hwnd:
                        raise RuntimeError('The isolated Windows window guard changed')
                    latest=snapshot(dev)
                    meta=dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
                        const r=ui.rfb;
                        return {virtual:!!r?.ardOnVirtualDisplay?.(),lockedToReadOnly:r?.viewOnly===true,
                            clipboardDisabled:new URLSearchParams(location.search).get('deskClipboard')==='0',
                            authPrompt:!!document.querySelector('#noVNC_credentials_dlg.noVNC_open'),
                            chooser:!!document.querySelector('#noVNC_ard_type_dlg.noVNC_open'),
                            connectionState:r?._rfbConnectionState??null};})""")
                    report['viewer'] = state = {**latest,**meta}
                    return state if (state['encrypted'] and state['virtual'] and state['streaming'] and
                                     state['lockedToReadOnly'] and state['clipboardDisabled'] and state['decoded']>0) else None

                wait_for(ready,26,'The saved hostname did not show an encrypted read-only virtual desktop')
                report['tcpPeerMatchesFixture']=tcp_states(child_pid,remote_port,expected)[1]
                return report['tcpPeerMatchesFixture']
            finally:
                try:
                    dev.js("window.ipc.postMessage('close')",timeout=2)
                except Exception:
                    pass
    finally:
        if child_pid:
            try:
                stop_child(child_pid,child_hwnd or child_guard(child_pid))
            except win32api.error:
                pass


def original_session(report, child, hwnd, port, guard, expected):
    from pywinauto.uia_element_info import UIAElementInfo

    started=time.perf_counter()
    seen=set()
    first=None
    root=UIAElementInfo(hwnd)
    while time.perf_counter()-started<17:
        if not guard():
            raise RuntimeError('The original viewer left the isolated Windows desktop')
        current,matched=tcp_states(child.pid,port,expected)
        seen.update(current)
        now=time.perf_counter()
        if matched:
            first=first or now
            if now-first>=3:
                report.update(tcpEstablished=True,tcpPeerMatchesFixture=True,secondsHeld=round(now-first,3),statesObserved=sorted(seen))
                # The toolbar's accessible button title also contains its icon glyph.
                report['nativeViewerToolbar']=any(button.name.endswith('Disconnect')
                    for button in root.descendants(control_type='Button'))
                report['nativeViewOnlyBadge']=bool(root.descendants(title='View only'))
                dimensions=next((item.name for item in root.descendants(control_type='Text')
                                 if re.fullmatch(r'\d+ × \d+',item.name)),None)
                if dimensions:
                    report['nativeNegotiatedFramebuffer']=[int(value) for value in dimensions.split(' × ')]
                if report['nativeViewerToolbar'] and report['nativeViewOnlyBadge']:
                    return True
        else:
            first=None
        time.sleep(.16)
    report.setdefault('tcpPeerMatchesFixture',False)
    report.update(tcpEstablished=5 in seen,statesObserved=sorted(seen))
    return False


def click_home(hwnd, pid, host, guard, report, select_saved):
    from pywinauto.controls.uiawrapper import UIAWrapper
    from pywinauto.uia_element_info import UIAElementInfo

    root=UIAElementInfo(hwnd)

    def find_connect():
        if not guard() or root.process_id!=pid:
            raise RuntimeError('The UI Automation target is not the isolated home window')
        buttons=root.descendants(control_type='Button',title='Connect')
        return buttons[0] if len(buttons)==1 and buttons[0].enabled else None

    button=wait_for(find_connect,5,'Home Connect was unavailable through targeted UI Automation')
    def host_populated():
        for entry in root.descendants(control_type='Edit'):
            if entry.element.CurrentIsPassword:
                continue
            try:
                if UIAWrapper(entry).iface_value.CurrentValue==host:
                    return True
            except Exception:
                continue
        return False

    report['savedHostPopulatedOnOpen']=host_populated()
    if not report['savedHostPopulatedOnOpen'] and select_saved:
        rows=root.descendants(control_type='Button',title='QA saved connection')
        if len(rows)!=1 or not rows[0].enabled or not guard():
            raise RuntimeError('The isolated saved row could not be selected using UI Automation')
        UIAWrapper(rows[0]).invoke()
        report['invokedSavedRowThroughUIA']=True
        wait_for(host_populated,3,'The selected saved row did not populate its stored hostname')
        button=wait_for(find_connect,3,'Home Connect was unavailable after selecting the saved row')
    elif not report['savedHostPopulatedOnOpen']:
        raise RuntimeError('The saved hostname could not be confirmed in Home before invoking Connect')
    if not guard():
        raise RuntimeError('The isolated GUI changed before invoking Connect')
    UIAWrapper(button).invoke()
    report['invokedHomeConnectThroughUIA']=True


def run_profile(mode, saved, user, password, report, expected, gui=False, select_saved=False):
    identifier='qa-direct-'+uuid4().hex
    target='PerchDesk/Profile/'+identifier
    with socket.socket() as reserve:
        reserve.bind(('127.0.0.1',0))
        debug_port=reserve.getsockname()[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp, isolated_desktop() as (desktop,name,active):
        directory=Path(tmp,'PerchDesk')
        directory.mkdir()
        profile=dict(saved,id=identifier,name='QA saved connection',username=user,remember=True,clipboard=False,
                     reconnect=False,read_only=True,screen=mode,wake_mac='')
        directory.joinpath('profiles.json').write_text(json.dumps([profile]),encoding='utf-8')
        directory.joinpath('language.json').write_text('"en"',encoding='utf-8')
        env={**os.environ,'LOCALAPPDATA':tmp,'WEBVIEW2_USER_DATA_FOLDER':str(Path(tmp,'webview')),
             'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={debug_port} '
                                                      '--remote-debugging-address=127.0.0.1 --mute-audio --disable-audio-output'}
        started=time.perf_counter()
        session_credential(target,password)
        try:
            arguments=[] if gui else ['--profile',identifier]
            with launch(EXE,name,arguments,env,studio=False) as child:
                child_guard=lambda pid:valid_window(desktop,name,active,pid)
                def main_window():
                    hwnd=child_guard(child.pid)
                    return hwnd if hwnd and min(client_size(hwnd))>=300 else None
                main=wait_for(main_window,8,'The production launcher had no window on the isolated desktop')
                guard=lambda:child_guard(child.pid)==main
                report['launcherIsolated']=True
                remote_port=int(saved.get('port','5900'))
                try:
                    pythoncom.CoInitialize()
                    try:
                        if gui:
                            click_home(main,child.pid,saved['host'],guard,report,select_saved)
                        if mode=='Dynamic':
                            report['pass']=virtual_session(report,child,debug_port,guard,child_guard,expected,remote_port)
                        else:
                            report['pass']=original_session(report,child,main,remote_port,guard,expected)
                    finally:
                        pythoncom.CoUninitialize()
                finally:
                    win32gui.PostMessage(main,win32con.WM_CLOSE,0,0)
        finally:
            win32cred.CredDelete(target,win32cred.CRED_TYPE_GENERIC)
            report['temporaryCredentialRemoved']=True
            report['durationSeconds']=round(time.perf_counter()-started,2)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--literal-control',action='store_true',help='use the fixture’s saved numeric address, after the hostname attempt')
    parser.add_argument('--gui',action='store_true',help='use the isolated ordinary home window and invoke Connect through UI Automation')
    parser.add_argument('--select-saved',action='store_true',help='allow selecting the saved row explicitly on old releases')
    args=parser.parse_args()
    if args.select_saved and not args.gui:
        parser.error('--select-saved requires --gui')
    report={'buildSha256':studio_release_hash(EXE),'launch':'production Home Connect' if args.gui else 'production --profile',
            'manualServiceBrowseInvoked':False,
            'automatedBrowseObservation':'Launcher source reaches LAN service discovery only from a UI action. Windows DNS operational logging is unavailable; no per-query trace.',
            'tests':{}}
    try:
        path=Path(os.environ['LOCALAPPDATA'],'PerchDesk','profiles.json')
        original_bytes=path.read_bytes()
        rows=json.loads(original_bytes)
        matches=[row for row in rows if row.get('auth','Mac')=='Mac' and row.get('remember') and
                 host_kind(row.get('host',''))=='local-hostname' and not row.get('ssh')]
        report['storedProfileCount']=len(rows)
        if len(matches)!=1:
            raise RuntimeError('Expected exactly one matching saved direct local-hostname profile')
        saved=matches[0]
        user,password=credential_file().read_text(encoding='utf-8-sig').splitlines()[:2]
        report['storedProfileShape']={'hostKind':host_kind(saved['host']),'fallbackKind':host_kind(saved.get('fallback','')),
            'screen':saved.get('screen','Dynamic'),'remembers':True,'configuredUserMatchesFixture':saved.get('username')==user,
            'appDefaultPort':saved.get('port','5900')=='5900','ssh':False}
        fixture=saved_mac()
        expected=ipaddress.ip_address(fixture['Host'])
        if args.literal_control:
            saved=dict(saved,host=fixture['Host'],port=str(fixture['Port']),fallback='')
        report['testHostKind']=host_kind(saved['host'])
        for mode in ('Dynamic','Original'):
            report['tests'][mode]=result={'readOnly':True,'clipboard':False}
            try:
                # Win32 cannot change a thread's desktop while COM owns a window.
                with ThreadPoolExecutor(max_workers=1) as worker:
                    worker.submit(run_profile,mode,saved,user,password,result,expected,args.gui,args.select_saved).result()
            except RuntimeError as error:
                result['failure']=str(error)
            except Exception as error:
                result['failureClass']=type(error).__name__
                result['winError']=getattr(error,'winerror',None)
                result['failureLocation']=[f'{Path(frame.filename).name}:{frame.lineno}' for frame in traceback.extract_tb(error.__traceback__)[-5:]]
            finally:
                args.report.parent.mkdir(parents=True,exist_ok=True)
                args.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
        report['savedProfileFileUnchanged']=path.read_bytes()==original_bytes
        if not args.literal_control:
            try:
                endpoints=socket.getaddrinfo(saved['host'],int(saved.get('port','5900')),type=socket.SOCK_STREAM)
                report['postTestTargetedOsNameResolution']={'addressCount':len(endpoints),
                    'ipFamilies':sorted({'IPv6' if endpoint[0]==socket.AF_INET6 else 'IPv4' for endpoint in endpoints})}
            except socket.gaierror as error:
                report['postTestTargetedOsNameResolution']={'addressCount':0,'socketError':error.errno}
    except RuntimeError as error:
        report['failure']=str(error)
    except Exception as error:
        report['failureClass']=type(error).__name__
        report['winError']=getattr(error,'winerror',None)
    args.report.parent.mkdir(parents=True,exist_ok=True)
    args.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    raise SystemExit(0 if len(report['tests'])==2 and all(x.get('pass') for x in report['tests'].values()) else 1)


if __name__=='__main__':
    main()
