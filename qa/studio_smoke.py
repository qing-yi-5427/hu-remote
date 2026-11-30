"""Exercise the packaged WebView and Rust transport against a local protocol fixture."""
import argparse
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
from urllib.request import build_opener, ProxyHandler
from urllib.parse import parse_qs, urlsplit
from urllib.error import HTTPError
from websockets.sync.client import connect
from legacy_session import DevTools, wait_for


def capture(dev, folder, name):
    if folder is None:
        return
    dev.js("document.fonts.ready.then(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r(true)))))")
    result = dev.call("Page.captureScreenshot", format="png", fromSurface=True)
    folder.mkdir(parents=True, exist_ok=True)
    (folder / name).write_bytes(base64.b64decode(result["data"],validate=True))


def run(binary, captures=None, language="zh-CN", check_locale=False):
    catalog = {}
    if check_locale and language != "zh-CN":
        catalog_path = Path(__file__).resolve().parents[1] / "vendor" / "viewer" / "locale" / f"studio-{language}.json"
        catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
    def expected(label):
        return catalog.get(label, label)
    with socket.socket() as reserve:
        reserve.bind(('127.0.0.1', 0))
        debug = reserve.getsockname()[1]
    with socket.socket() as mock, tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as data:
        mock.bind(('127.0.0.1', 0))
        mock.listen()
        mock.settimeout(20)
        banner = []
        def server():
            with mock.accept()[0] as stream:
                stream.settimeout(8)
                stream.sendall(b'RFB 003.889\n')
                with stream.makefile('rb') as recv:
                    banner.append(recv.read(12))
                    stream.sendall(bytes([1, 30]))
                    banner.append(recv.read(1))
        t = threading.Thread(target=server,daemon=True)
        t.start()
        env = {**os.environ, 'LOCALAPPDATA':data, 'WEBVIEW2_USER_DATA_FOLDER':data, 'PERCHDESK_LANGUAGE':language,
               'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={debug} --remote-debugging-address=127.0.0.1'}
        child = subprocess.Popen([binary,'--host','127.0.0.1','--port',str(mock.getsockname()[1])],env=env)
        http=build_opener(ProxyHandler({}))
        try:
            def page():
                try:
                    with http.open(f'http://127.0.0.1:{debug}/json/list',timeout=.4) as res:
                        return next((p for p in json.load(res) if urlsplit(p['url']).path.endswith('/start.html')
                                     and parse_qs(urlsplit(p['url']).query).get('mac') == ['127.0.0.1']), None)
                except OSError:
                    return None
            p=wait_for(page,15,'Studio did not show its launch page')
            base=p['url'].split('/start.html')[0]
            for path in ['start.html','studio.css','studio.js','ard.html','perchdesk.png',
                         'noVNC/core/rfb.js','app/locale/zh_CN.json']:
                with http.open(base+'/'+path,timeout=2) as res: assert res.status==200
            try: http.open(base.rsplit('/',1)[0]+'/ard.html',timeout=2)
            except HTTPError as err: assert err.code==404
            else: raise AssertionError("Viewer outside session path")
            with connect(p['webSocketDebuggerUrl'],proxy=None) as ws:
                dev=DevTools(ws)
                assert dev.js("""(async () => {
                    const icon = document.querySelector('#deskBar .deskMark');
                    await icon.decode();
                    return !!window.ipc && icon.naturalWidth === 256 &&
                        document.querySelector('#deskBar strong').textContent === '\u4e92';
                })()""")
                if check_locale:
                    wait_for(lambda: dev.js("document.querySelector('h1').textContent") == expected("会话设置"),
                             3, f"Launcher heading did not use {language}")
                    assert dev.js("document.querySelector('#start .primary').textContent") == expected("连接")
                    assert dev.js("document.querySelector('#server').textContent") == "127.0.0.1"
                    assert dev.js("document.documentElement.lang") == language
                capture(dev, captures, "studio-settings.png")
                dev.js("document.querySelector('#start .primary').click()")
                t.join(timeout=12)
                assert banner==[b'RFB 003.889\n',bytes([30])],banner
                assert dev.js("typeof window.mirraWinPanel === 'function'")
                if captures or check_locale:
                    dev.js("document.querySelector('#deskBar [aria-haspopup=menu]').click()")
                    capture(dev, captures, "studio-menu.png")
                if check_locale:
                    menus = dev.js("[...document.querySelectorAll('#deskTools [role=menuitem]')].map(x => x.textContent)")
                    for key in ("剪贴板", "输入与后台", "发送文件", "接收文件"):
                        assert any(expected(key) in item for item in menus), (language, key)
                    dev.js("document.querySelectorAll('#deskTools [role=menuitem]')[2].click()")
                    assert dev.js("document.querySelector('#mirraWinPanelLabel').textContent") == expected("剪贴板")
                    assert dev.js("document.querySelector('#desk-clipboard-read-panel').textContent") == expected("读取到面板")
                dev.js("window.ipc.postMessage('close')")
            child.wait(timeout=5)
            print("PASS: packaged studio, window commands, guarded assets, ARD negotiation over Rust relay")
            return {"language":language, "launcher":True, "menu":True, "clipboardPanel":True, "fixture":"loopback"}
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait()
            time.sleep(.5)

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument("binary",nargs="?",default="target/release/perchdesk-studio.exe")
    parser.add_argument("--captures",type=Path)
    parser.add_argument("--check-languages", action="store_true")
    parser.add_argument("--report", type=Path)
    args=parser.parse_args()
    binary = str(Path(args.binary).resolve())
    if args.check_languages:
        languages = ("zh-CN", "zh-TW", "en", "de", "fr", "es", "ja", "ko")
        rows = [run(binary, args.captures if tag == "zh-CN" else None, tag, True) for tag in languages]
        if args.report:
            args.report.write_text(json.dumps(rows, indent=2) + "\n", encoding="utf-8")
    else:
        run(binary,args.captures)
