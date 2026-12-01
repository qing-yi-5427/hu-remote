"""Exercise named-window capture on the cursor test's non-input Windows desktop."""

import argparse
import json
import msvcrt
import os
from pathlib import Path
import subprocess
import tempfile

import win32con
import win32event
import win32process

from hp_cursor_ghost import EXE, client_size, studio_on_desktop
from legacy_session import wait_for
from studio_display import studio_release_hash


PROBE = EXE.parents[2] / 'target/wgc-warp-probe/release/hu-present-probe.exe'
PATTERN = """(()=>{
    const canvas=document.createElement('canvas');
    canvas.style='position:fixed;inset:0;width:100vw;height:100vh;z-index:1000000;';
    canvas.width=3840; canvas.height=2160;
    document.body.replaceChildren(canvas);
    const ctx=canvas.getContext('2d',{alpha:false});
    let frame=0;
    const draw=()=>{
        const current=frame++%64;
        for(let stripe=0;stripe<4;stripe++) {
            const y=stripe*544;
            ctx.fillStyle='#071322'; ctx.fillRect(0,y,3840,544);
            const word=4*current+stripe;
            ctx.fillStyle='white';
            for(let bit=0;bit<13;bit++) {
                if (word&(1<<bit)) ctx.fillRect(12+32*bit,y+32,16,20);
            }
            for(let x=0;x<16;x++) {
                ctx.fillStyle=x%2?'#ff001c':'#00f3ff';
                ctx.fillRect(516+x,y+80,1,9);
            }
        }
    };
    draw(); setInterval(draw,100);
    return true;
})()"""


def capture_named_window(probe, hwnd, desktop):
    command = [str(probe),str(hwnd),'2','window-synthetic','64']
    startup = win32process.STARTUPINFO()
    startup.lpDesktop = 'WinSta0\\'+desktop
    startup.dwFlags = win32con.STARTF_USESTDHANDLES
    with open('NUL','rb') as stdin, tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        handles = [msvcrt.get_osfhandle(stream.fileno()) for stream in (stdin,stdout,stderr)]
        startup.hStdInput,startup.hStdOutput,startup.hStdError = handles
        for handle in handles:
            os.set_handle_inheritable(handle,True)
        try:
            process, thread, _, _ = win32process.CreateProcess(str(probe),subprocess.list2cmdline(command),
                None,None,True,subprocess.CREATE_NO_WINDOW,None,str(probe.parent),startup)
        finally:
            for handle in handles:
                os.set_handle_inheritable(handle,False)
        try:
            if win32event.WaitForSingleObject(process,13000)==win32event.WAIT_TIMEOUT:
                win32process.TerminateProcess(process,1)
                win32event.WaitForSingleObject(process,3000)
                raise RuntimeError('Named-window capture process did not exit within 13 seconds')
            code = win32process.GetExitCodeProcess(process)
            stdout.seek(0); stderr.seek(0)
            result = stdout.read(65536)
            status = stderr.read(4096).decode('utf-8',errors='replace').strip()
            parsed = json.loads(result) if result.strip() else None
            return {'exitCode':code,'measurement':parsed,'captureStatus':status or None}
        finally:
            thread.Close()
            process.Close()


def preflight(report, probe):
    args = ['--host','127.0.0.1','--port','5900','--autostart','0','--session','highperf',
            '--density','4k','--view-only','1','--clipboard','0','--native-gpu','auto']
    with studio_on_desktop(args,include_desktop=True) as (dev,_,hwnd,guard,desktop):
        report['nonInputDesktopGuard'] = guard()
        if not report['nonInputDesktopGuard']:
            raise RuntimeError('The synthetic window is not isolated')
        dev.js("window.ipc.postMessage('fullscreen')")
        report['fullscreenBackingPixels'] = wait_for(lambda:dev.js("(()=>{const size=[innerWidth,innerHeight].map(n=>Math.round(n*devicePixelRatio));"
            "return size[0]===3840&&size[1]===2160?size:null;})()"),8,'The isolated window did not open in the expected 4K geometry')
        report['win32ClientPixels'] = client_size(hwnd)
        dev.js(PATTERN)
        if not guard():
            raise RuntimeError('The Windows input desktop changed before named-window capture')
        report['wgc'] = capture_named_window(probe,hwnd,desktop)
        report['nonInputDesktopGuardRemained'] = guard()
        parsed = report['wgc']['measurement'] or {}
        report['passed'] = (report['nonInputDesktopGuardRemained'] and report['wgc']['exitCode']==0 and
                           parsed.get('probeAuthenticated') is True and len(parsed.get('visibleCaptures',[]))>=2)


if __name__=='__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--probe',type=Path,default=PROBE)
    parser.add_argument('--report',type=Path,required=True)
    args = parser.parse_args()
    report = {'buildSha256':studio_release_hash(EXE),'source':'local synthetic fixture, no remote connection',
              'wgcWindowOnly':True,'probe':args.probe.name,'passed':False}
    try:
        preflight(report,args.probe.resolve(strict=True))
    except (RuntimeError,OSError,ValueError) as error:
        report['failure'] = str(error)
    args.report.parent.mkdir(parents=True,exist_ok=True)
    args.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    raise SystemExit(0 if report['passed'] else 1)
