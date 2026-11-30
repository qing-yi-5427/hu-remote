"""Check native file and image pasteboard transfers on the supplied Mac, using disposable QA data."""
import argparse
import base64
from contextlib import contextmanager
import hashlib
import io
import json
import os
import shlex
import socket
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.request import build_opener,ProxyHandler
from PIL import Image
from websockets.sync.client import connect
from app_executable import studio_command
from legacy_session import DevTools,wait_for
from mac_fixture import saved_mac,credential_file
from studio_display import studio_release_hash


class SSH:
    def __init__(self,folder):
        self.host=saved_mac()['Host']
        helper=folder/'askpass.cmd'
        helper.write_text('@echo off\npowershell.exe -NoProfile -NonInteractive -Command "(Get-Content -LiteralPath $env:MACDESK_QA_FILE)[1]"\n',encoding='ascii')
        self.env={**os.environ,'SSH_ASKPASS_REQUIRE':'force','SSH_ASKPASS':str(helper),'MACDESK_QA_FILE':str(credential_file())}
        self.args=['ssh.exe','-o','ConnectTimeout=5','-o','StrictHostKeyChecking=accept-new','-o',
                   f'UserKnownHostsFile={folder/"hosts"}','-o','NumberOfPasswordPrompts=1','-l',
                   credential_file().read_text(encoding='utf-8-sig').splitlines()[0],self.host]
    def start(self,cmd):
        return subprocess.Popen([*self.args,cmd],env=self.env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,
                                creationflags=subprocess.CREATE_NO_WINDOW)
    def cmd(self,cmd):
        with self.start(cmd) as p:
            output,_=p.communicate(timeout=35)
            if p.returncode:raise RuntimeError('Test Mac scratch-directory operation failed')
            return output.strip().decode()


# Save item representations only in memory in this Mac process. Restore only when
# the currently visible contents are the QA image, so a later unrelated copy survives.
PASTEBOARD=r'''
import AppKit
let board=NSPasteboard.general
var copies=[NSPasteboardItem]()
let items=board.pasteboardItems ?? []
for item in items {
    let copy=NSPasteboardItem()
    for t in item.types {
        guard let data=item.data(forType:t),data.count<32*1024*1024 else {exit(2)}
        copy.setData(data,forType:t)
    }
    copies.append(copy)
}
print("READY");fflush(stdout)
_ = readLine()
if let data=board.data(forType:.png),data.base64EncodedString()==CommandLine.arguments.last {
    board.clearContents()
    if !copies.isEmpty { board.writeObjects(copies) }
}
'''


@contextmanager
def setup(ssh,image):
    scratch=ssh.cmd('mktemp -d "$HOME/Downloads/macdesk-qa.XXXXXXXX"')
    if not scratch.startswith('/') or not Path(scratch).name.startswith('macdesk-qa.'):
        raise RuntimeError('Unexpected remote scratch directory')
    # Swift command-line tools are optional. The file round trip does not depend on them.
    hold=None
    try:
        has_swift=image is not None and ssh.cmd('if /usr/bin/xcode-select -p >/dev/null 2>&1; then echo yes; else echo no; fi')=='yes'
        if has_swift:
            hold=ssh.start('swift -e '+shlex.quote(PASTEBOARD)+' '+shlex.quote(image))
            if hold.stdout.readline().strip()!=b'READY':
                hold.communicate();hold=None
        yield scratch,hold is not None
    finally:
        if hold is not None:hold.communicate(b'done\n',timeout=10)
        quoted=shlex.quote(scratch)
        ssh.cmd(f'test -d {quoted} && rm -f {quoted}/macdesk-probe.txt && rmdir {quoted}')


def test(mode, report, mebibytes=0, files_only=False):
    data = (hashlib.shake_256(b'PerchDesk LAN transfer sample').digest(mebibytes * 1024 * 1024)
            if mebibytes else 'PerchDesk · 文件往返\n'.encode()+bytes(range(251))*80)
    digest=hashlib.sha256(data).hexdigest()
    raw=io.BytesIO()
    img=Image.new('RGB',(3,2));img.putdata([(80,7,21),(0,1,3),(38,141,0),(21,31,41),(64,77,87),(90,107,200)])
    img.save(raw,format='PNG')
    png=base64.b64encode(raw.getvalue()).decode()
    target=saved_mac()
    with socket.socket() as tmp:
        tmp.bind(('127.0.0.1',0));debug=tmp.getsockname()[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as data_dir:
        folder=Path(data_dir)
        env={**os.environ,'WEBVIEW2_USER_DATA_FOLDER':str(folder/'profile'),'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={debug} --remote-debugging-address=127.0.0.1'}
        ssh=SSH(folder)
        creds=credential_file().read_text(encoding='utf-8-sig').splitlines()
        child=subprocess.Popen([*studio_command(),'--host',target['Host'],'--port',str(target['Port']),'--clipboard','0'],env=env)
        http=build_opener(ProxyHandler({}))
        try:
            def page():
                try:
                    with http.open(f'http://127.0.0.1:{debug}/json/list',timeout=.5) as r:
                        return next((p for p in json.load(r) if '/start.html?' in p['url']),None)
                except OSError:return None
            page=wait_for(page,15,'No advanced launcher')
            with connect(page['webSocketDebuggerUrl'],proxy=None) as ws:
                dev=DevTools(ws)
                dev.js("document.querySelector('#session').value="+json.dumps(mode)+";document.querySelector('#start .primary').click()")
                wait_for(lambda:dev.js("!!document.querySelector('#noVNC_credentials_dlg.noVNC_open')"),20,'No login prompt')
                dev.js("(()=>{const v="+json.dumps(creds)+";document.querySelector('#noVNC_username_input').value=v[0];document.querySelector('#noVNC_password_input').value=v[1];document.querySelector('#noVNC_credentials_button').click()})()")
                wait_for(lambda:dev.js("(async()=>{window.ui=(await import('./noVNC/app/ui.js')).default;return !!ui.rfb?._ardEncryptionEnabled})()"),30,'Encryption did not finish')
                if mode=='highperf':
                    wait_for(lambda:dev.js("ui.rfb?._ardHp?._sink?.stats?.decoded > 0"),25,'Video decoder never produced a stripe')
                with setup(ssh,None if files_only else png) as (scratch,safe_image):
                    dev.js("(async()=>{window.transfer=await import('./ard/mirra-transfer.js');return true;})()")
                    file64=base64.b64encode(data).decode()
                    upload=dev.js("""(async()=>{try{const bytes=Uint8Array.from(atob(FILE64),c=>c.charCodeAt(0));
                        const f=new File([bytes],'macdesk-probe.txt');const t=performance.now();
                        await transfer.uploadFile(ui.rfb,f,FOLDER);window.qaUploadMs=performance.now()-t;return 'ok';}catch(e){return e.message;}})()""".replace("FILE64",json.dumps(file64)).replace("FOLDER",json.dumps(scratch)), timeout=90)
                    check=ssh.cmd(f'test ! -f {shlex.quote(scratch)}/macdesk-probe.txt || shasum -a 256 < {shlex.quote(scratch)}/macdesk-probe.txt').split()
                    if not check:
                        with ssh.start(f"cat > {shlex.quote(scratch)}/macdesk-probe.txt") as writer:
                            writer.communicate(data, timeout=60)
                            if writer.returncode:
                                raise RuntimeError("Could not stage independent download sample")
                    download=dev.js("""(async()=>{try{const t=performance.now();const {blob}=await transfer.downloadFile(ui.rfb,FILE);
                        window.qaDownloadMs=performance.now()-t;
                        const h=await crypto.subtle.digest('SHA-256',await blob.arrayBuffer());return Array.from(new Uint8Array(h),b=>b.toString(16).padStart(2,'0')).join('');}catch(e){return e.message;}})()""".replace('FILE',json.dumps(scratch+'/macdesk-probe.txt')), timeout=90)
                    result={'mode':mode,'fileBytes':len(data),'sha256':digest,'upload':upload,'remoteHashMatches':bool(check and check[0]==digest),'downloadHashMatches':download==digest,
                            'releaseSha256':studio_release_hash()}
                    if mebibytes:
                        result.update(dev.js("({uploadMs:Math.round(window.qaUploadMs),downloadMs:Math.round(window.qaDownloadMs)})"))
                        result['macHardware']=ssh.cmd('sysctl -n hw.model')
                        result['macOS']=ssh.cmd('sw_vers -productVersion')
                    if download!=digest:result['downloadStatus']=download
                    if safe_image:
                        result['imageRoundTrip']=dev.js("""(async()=>{try{const original=atob(PNG);
                            const b=Uint8Array.from(original,c=>c.charCodeAt(0));await transfer.sendClipboardImage(ui.rfb,new Blob([b],{type:'image/png'}));
                            await new Promise(r=>setTimeout(r,350));const got=await transfer.receiveClipboardImage(ui.rfb);
                            return {format:got.type,sameBytes:got.size===b.length && new Uint8Array(await got.arrayBuffer()).every((x,i)=>x===b[i])};}catch(e){return e.message;}})()""".replace('PNG',json.dumps(png)))
                    elif files_only:
                        result['pasteboardAccessedByFileTest']=False
                    else:result['imageRoundTrip']='Skipped: could not preserve original Mac pasteboard'
                    if report:
                        report.write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding="utf-8")
                    print(json.dumps(result,ensure_ascii=False),flush=True)
                dev.js("window.ipc.postMessage('close')")
            child.wait(8)
            if result.get('upload') != 'ok' or not result['remoteHashMatches'] or not result['downloadHashMatches']:
                raise RuntimeError('File transfer did not match the source on both endpoints; see the saved report')
        finally:
            if child.poll() is None:child.terminate();child.wait()
            time.sleep(.4)

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--mode',choices=['share','highperf'],default='share')
    parser.add_argument('--report',type=Path)
    parser.add_argument('--mib',type=int, choices=range(1, 33), default=0)
    parser.add_argument('--files-only',action='store_true')
    options=parser.parse_args()
    test(options.mode,options.report,options.mib,options.files_only)
