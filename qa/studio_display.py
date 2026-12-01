"""Verify the public launcher's encrypted session choices on the actual Mac."""
import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time

from websockets.exceptions import ConnectionClosed
from websockets.sync.client import connect
from app_executable import app_executable, studio_command
from legacy_session import DevTools, viewer_endpoint, wait_for
from mac_fixture import credential_file, saved_mac


def studio_release_hash(executable=None):
    with app_executable(executable).open("rb") as binary:
        return hashlib.file_digest(binary, "sha256").hexdigest()


@contextmanager
def viewer(session, density, control=False, *, mute_audio=False, ctrl_command=None, autostart=True,
           executable=None, codec=None, native_gpu=False):
    target = saved_mac()
    user, password = credential_file().read_text(encoding="utf-8-sig").splitlines()[:2]
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        browser_args = f"--remote-debugging-port={port} --remote-debugging-address=127.0.0.1"
        if mute_audio:
            browser_args += " --mute-audio --disable-audio-output"
        env = {**os.environ, "WEBVIEW2_USER_DATA_FOLDER": folder,
               "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS": browser_args}
        arguments = [*studio_command(executable), "--host", target["Host"],
            "--port", str(target["Port"]), "--autostart", "1" if autostart else "0", "--session", session, "--density", density,
            "--credentials-stdin", "1", "--view-only", "0" if control else "1", "--clipboard", "0"]
        if native_gpu:
            arguments.extend(('--native-gpu', 'auto' if native_gpu == 'auto' else '1'))
        if ctrl_command is not None:
            arguments.extend(("--ctrl-command", "1" if ctrl_command else "0"))
        if codec is not None:
            if codec not in ('h264', 'hevc'):
                raise ValueError('Unknown video codec')
            arguments.extend(('--codec', codec))
        child = subprocess.Popen(arguments, stdin=subprocess.PIPE, env=env)
        try:
            child.stdin.write(json.dumps({"username": user, "password": password}).encode())
            child.stdin.close()
            page_name = "ard.html" if autostart else "start.html"
            address = wait_for(lambda: viewer_endpoint(port, page_name), 20, "Studio did not open")
            with connect(address, proxy=None) as ws:
                dev = DevTools(ws)
                try:
                    yield dev, child.pid
                finally:
                    if child.poll() is None:
                        try:
                            dev.js("window.ipc.postMessage('close')", timeout=2)
                            child.wait(timeout=5)
                        except (RuntimeError, OSError, ConnectionClosed, subprocess.TimeoutExpired):
                            pass
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=5)
            time.sleep(.4)


def window_handle(pid):
    found = []
    api = ctypes.windll.user32
    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def check(window, _):
        owner = wintypes.DWORD()
        api.GetWindowThreadProcessId(window, ctypes.byref(owner))
        if owner.value == pid and api.IsWindowVisible(window):
            bounds = wintypes.RECT()
            if api.GetClientRect(window, ctypes.byref(bounds)) and bounds.right > 0 and bounds.bottom > 0:
                found.append(window)
        return True
    api.EnumWindows(check, 0)
    if not found:
        raise RuntimeError("Viewer window not found")
    return wintypes.HWND(found[0])


def snapshot(dev):
    return dev.js("""(async()=>{
        const {default:ui}=await import('./noVNC/app/ui.js');
        const r=ui.rfb, h=r?._ardHp, box=document.querySelector('#noVNC_container');
        return {encrypted:!!r?._ardEncryptionEnabled,connected:!!ui.connected,
            viewport:[box.clientWidth,box.clientHeight],dpi:devicePixelRatio,
            framebuffer:[r?._fbWidth||0,r?._fbHeight||0],
            media:[h?.video?.width||0,h?.video?.height||0],streaming:h?.state==='streaming',
            decoded:h?._sink?.stats?.decoded||0,nativeMedia:!!h?._nativeMedia};
    })()""")


def check(mode, executable=None):
    with viewer(mode, "physical", executable=executable) as (dev, pid):
        def ready():
            s = snapshot(dev)
            return s if s["encrypted"] and s["connected"] and (s["decoded"] > 0 if mode == "highperf" else s["framebuffer"][0] > 0) else None
        first = wait_for(ready, 35, "Default session failed to display an encrypted desktop")
        hwnd = window_handle(pid)
        api = ctypes.windll.user32
        bounds = wintypes.RECT()
        if not api.GetWindowRect(hwnd, ctypes.byref(bounds)):
            raise RuntimeError("Could not measure the viewer window")
        if not api.SetWindowPos(hwnd, None, 0, 0, bounds.right-bounds.left+160, bounds.bottom-bounds.top+100, 0x16):
            raise RuntimeError("Could not resize the viewer window")
        def resized():
            s = ready()
            if s and s['viewport'] != first['viewport'] and (mode == "share" or s['media'] != first['media']):
                return s
        second = wait_for(resized, 22, "Mac did not answer the window resize")
        time.sleep(1.2)
        second = snapshot(dev)
        def physical_match(s):
            return s["framebuffer"] == s["media"] and all(abs(p - css * s["dpi"]) <= 2 for p,css in zip(s["media"],s["viewport"]))
        passed = (physical_match(first) and physical_match(second)) if mode == "highperf" else first["framebuffer"] == second["framebuffer"]
        return {"mode": mode, "releaseSha256": studio_release_hash(executable), "defaultCredentialPipe": True,
                "before": first, "after": second, "pass": passed}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--mode",choices=["highperf","share"],required=True)
    parser.add_argument("--report",type=Path)
    parser.add_argument("--exe",type=Path)
    options = parser.parse_args()
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    result = check(options.mode, options.exe)
    output = json.dumps(result, ensure_ascii=False, indent=2)
    if options.report:
        options.report.write_text(output, encoding="utf-8")
    print(output)
    if not result["pass"]:
        raise SystemExit(1)
