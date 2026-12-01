"""Open a real saved profile through the selected production launcher."""
import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import uuid

import win32cred
import win32gui
from win32com.client import GetObject
from websockets.exceptions import ConnectionClosed
from websockets.sync.client import connect
from app_executable import app_executable, STANDALONE_STUDIO
from legacy_session import DevTools, viewer_endpoint, wait_for
from mac_fixture import credential_file, saved_mac
from studio_display import snapshot, window_handle


class NativeCredential(ctypes.Structure):
    _fields_ = [("flags", wintypes.DWORD), ("kind", wintypes.DWORD), ("target", wintypes.LPWSTR),
                ("comment", wintypes.LPWSTR), ("written", wintypes.FILETIME), ("size", wintypes.DWORD),
                ("blob", wintypes.LPBYTE), ("persist", wintypes.DWORD), ("attribute_count", wintypes.DWORD),
                ("attributes", ctypes.c_void_p), ("alias", wintypes.LPWSTR), ("username", wintypes.LPWSTR)]


def session_credential(target, password):
    # The production application's generic credential blob contains UTF-8 bytes.
    data = bytearray(password.encode("utf-8"))
    native = (wintypes.BYTE * len(data)).from_buffer(data)
    credential = NativeCredential(kind=win32cred.CRED_TYPE_GENERIC, target=target, size=len(data), blob=native,
                                  persist=win32cred.CRED_PERSIST_SESSION)
    api = ctypes.WinDLL("advapi32", use_last_error=True)
    try:
        if not api.CredWriteW(ctypes.byref(credential), 0):
            raise ctypes.WinError(ctypes.get_last_error())
    finally:
        ctypes.memset(native, 0, len(data))


def studio_child(parent, launcher):
    children = GetObject("winmgmts:").ExecQuery(
        f"SELECT ProcessId, ExecutablePath, CommandLine FROM Win32_Process WHERE ParentProcessId={parent}")
    for child in children:
        if not child.ExecutablePath:
            continue
        image = Path(child.ExecutablePath)
        command = child.CommandLine or ''
        if image.resolve() == launcher and re.search(r'(?:^|\s)--studio(?:\s|$)', command):
            return child.ProcessId, {"sameExecutablePath": True, "studioFlag": True,
                "autoHighPerformance": all(re.search(fr'\s--{flag}\s+{value}(?:\s|$)', command)
                                            for flag, value in [('session', 'highperf'), ('density', 'auto'),
                                                                ('native-gpu', 'auto')]) and
                                       not re.search(r'\s--codec(?:\s|$)', command)}
        if image.name.casefold() in STANDALONE_STUDIO and image.parent.resolve() == launcher.parent:
            return child.ProcessId, {"sameExecutablePath": False, "studioFlag": False}
    return None


@contextmanager
def launcher_viewer(executable, *, require_single=False, mute_audio=False):
    executable = app_executable(executable)
    identifier = "qa-" + uuid.uuid4().hex
    credential_target = "PerchDesk/Profile/" + identifier
    mac = saved_mac()
    user, password = credential_file().read_text(encoding="utf-8-sig").splitlines()[:2]
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        folder = Path(directory)
        profile = folder / "PerchDesk" / "profiles.json"
        profile.parent.mkdir()
        language = "en"
        profile.with_name("language.json").write_text(json.dumps(language), encoding="utf-8")
        profile.write_text(json.dumps([{"id":identifier, "host":mac["Host"], "port":str(mac["Port"]),
                                       "username":user, "remember":True, "clipboard":False,
                                       "reconnect":False, "read_only":True,
                                       "virtual_resolution":"auto", "video_codec":"auto"}]),
                           encoding="utf-8")
        browser_args = f"--remote-debugging-port={port} --remote-debugging-address=127.0.0.1"
        if mute_audio:
            browser_args += " --mute-audio --disable-audio-output"
        env = {**os.environ, "LOCALAPPDATA":directory, "WEBVIEW2_USER_DATA_FOLDER":str(folder/"web"),
               "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS":browser_args}
        session_credential(credential_target, password)
        try:
            child = subprocess.Popen([str(executable), "--profile", identifier], env=env)
            studio_pid = None
            try:
                studio_pid, entry = wait_for(lambda: studio_child(child.pid, executable), 15,
                                             "The launcher did not start a recognized Studio child")
                url = wait_for(lambda: viewer_endpoint(port), 25, "Production launcher did not start the session viewer")
                with connect(url, proxy=None) as ws:
                    dev = DevTools(ws)
                    try:
                        if require_single and not entry['sameExecutablePath']:
                            raise RuntimeError("The high-performance child did not use the isolated release executable")
                        actual_language = wait_for(
                            lambda: dev.js("document.querySelector('#deskBar') && document.documentElement.lang"),
                            10, "The real viewer did not set its language")
                        if actual_language != language:
                            raise RuntimeError("The real viewer did not inherit the launcher's saved language")
                        with executable.open('rb') as binary:
                            digest = hashlib.file_digest(binary, "sha256").hexdigest()
                        yield dev, studio_pid, {
                            **entry, "viewerLanguage": actual_language, "releaseSha256": digest,
                            "entry": f"{executable.name} --profile",
                        }
                    finally:
                        try:
                            dev.js("window.ipc.postMessage('close')", timeout=2)
                            studio_pid = None
                        except (RuntimeError, OSError, ConnectionClosed):
                            pass
            finally:
                if studio_pid is not None:
                    try:
                        win32gui.PostMessage(window_handle(studio_pid).value, 0x0010, 0, 0)
                    except (RuntimeError, OSError, win32gui.error):
                        pass
                if child.poll() is None:
                    try:
                        win32gui.PostMessage(window_handle(child.pid).value, 0x0010, 0, 0)
                        child.wait(timeout=5)
                    except (RuntimeError, subprocess.TimeoutExpired):
                        child.terminate()
                        child.wait(timeout=5)
        finally:
            win32cred.CredDelete(credential_target, win32cred.CRED_TYPE_GENERIC)


def run(executable, *, require_single=False):
    with launcher_viewer(executable, require_single=require_single) as (dev, _, entry):
        def ready():
            state = snapshot(dev)
            if state["encrypted"] and state["streaming"] and state["decoded"] > 0:
                return state
        result = wait_for(ready, 28, "Real saved shortcut did not open an encrypted desktop")
    return {"temporaryCredentialRemoved":True, **result, **entry}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path)
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--require-single", action="store_true")
    args = parser.parse_args()
    output = json.dumps(run(args.exe, require_single=args.require_single), indent=2)
    if args.report:
        args.report.write_text(output + "\n", encoding="utf-8")
    print(output)
