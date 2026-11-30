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
from app_executable import studio_command
from legacy_session import DevTools, wait_for


def capture(dev, folder, name):
    if folder is None:
        return
    dev.js("document.fonts.ready.then(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r(true)))))")
    result = dev.call("Page.captureScreenshot", format="png", fromSurface=True)
    folder.mkdir(parents=True, exist_ok=True)
    (folder / name).write_bytes(base64.b64decode(result["data"],validate=True))


def verify_overview(dev, expected):
    dev.js("document.querySelector('#deskLicenseOpen').click()")
    count = wait_for(lambda: dev.js("document.querySelectorAll('.deskLicenseOverview li').length"), 4,
                     "The packaged license overview was not displayed")
    assert dev.js("document.querySelector('#deskLicenseHeading').textContent") == expected("开源许可")
    assert dev.js("document.querySelector('#deskLicenses footer button').textContent") == expected("完整许可")
    assert dev.js("!performance.getEntriesByType('resource').some(entry=>entry.name.endsWith('/licenses/catalog.json'))")
    dev.js("document.querySelector('#deskLicenses header button').click()")
    assert dev.js("!document.querySelector('#deskLicenses').open && document.activeElement.id==='deskLicenseOpen'")
    return {"items": count, "completeActionVisible": True, "loadedCatalogOnOpen": False}


def run(binary, captures=None, language="zh-CN", check_locale=False, check_licenses=False):
    catalog = {}
    if (check_locale or check_licenses) and language != "zh-CN":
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
        overview = None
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
        child = subprocess.Popen([*studio_command(binary),'--host','127.0.0.1','--port',str(mock.getsockname()[1]),
                                  '--clipboard','0'],env=env)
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
                    const brand = document.querySelector('#deskBar strong').textContent;
                    return !!window.ipc && icon.naturalWidth > 0 && (brand === '\u4e92' || brand.includes('PerchDesk'));
                })()""")
                if check_locale:
                    wait_for(lambda: dev.js("document.querySelector('h1').textContent") == expected("会话设置"),
                             3, f"Launcher heading did not use {language}")
                    assert dev.js("document.querySelector('#start .primary').textContent") == expected("连接")
                    assert dev.js("document.querySelector('#server').textContent") == "127.0.0.1"
                    assert dev.js("document.documentElement.lang") == language
                capture(dev, captures, "studio-settings.png")
                if check_licenses:
                    overview = verify_overview(dev, expected)
                dev.js("document.querySelector('#start .primary').click()")
                t.join(timeout=12)
                assert banner==[b'RFB 003.889\n',bytes([30])],banner
                assert dev.js("typeof window.mirraWinPanel === 'function'")
                assert dev.js("document.querySelector('#deskBar [aria-haspopup=menu]').click(); !document.querySelector('#deskTools').hidden")
                capture(dev, captures, "studio-menu.png")
                if check_locale:
                    menus = dev.js("[...document.querySelectorAll('#deskTools [role=menuitem]')].map(x => x.textContent)")
                    for key in ("剪贴板", "输入与后台", "发送文件", "接收文件"):
                        assert any(expected(key) in item for item in menus), (language, key)
                    label = json.dumps(expected("剪贴板"), ensure_ascii=False)
                    dev.js(f"[...document.querySelectorAll('#deskTools [role=menuitem]')].find(item=>item.getAttribute('aria-label')==={label}).click()")
                    assert dev.js("document.querySelector('#mirraWinPanelLabel').textContent") == expected("剪贴板")
                    assert dev.js("document.querySelector('#desk-clipboard-read-panel').textContent") == expected("读取到面板")
                    assert dev.js("document.querySelector('#mirraWinPanel input[type=checkbox]').checked") is False
                dev.js("window.ipc.postMessage('close')")
            child.wait(timeout=5)
            print("PASS: packaged studio, window commands, guarded assets, ARD negotiation over Rust relay")
            result = {"language": language, "launcher": True, "menu": True, "clipboardPanel": check_locale,
                      "fixture": "loopback"}
            if overview is not None:
                result['licenseOverview'] = overview
            return result
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait()
            time.sleep(.5)

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument("binary", nargs="?")
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--captures",type=Path)
    parser.add_argument("--check-languages", action="store_true")
    parser.add_argument("--check-licenses", action="store_true")
    parser.add_argument("--report", type=Path)
    args=parser.parse_args()
    binary = args.exe or args.binary
    if args.check_languages:
        languages = ("zh-CN", "zh-TW", "en", "de", "fr", "es", "ja", "ko")
        result = [run(binary, args.captures if tag == "zh-CN" else None, tag, True, args.check_licenses)
                  for tag in languages]
    else:
        result = run(binary, args.captures, check_licenses=args.check_licenses)
    if args.report:
        args.report.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
