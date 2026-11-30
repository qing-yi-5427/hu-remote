"""Open a real saved profile through the selected production launcher."""
import argparse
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
        if image.resolve() == launcher and re.search(r'(?:^|\s)--studio(?:\s|$)', child.CommandLine or ''):
            return {"sameExecutablePath": True, "studioFlag": True}
        if image.name.casefold() in STANDALONE_STUDIO and image.parent.resolve() == launcher.parent:
            return {"sameExecutablePath": False, "studioFlag": False}
    raise RuntimeError("The viewer was not opened by a recognized Studio child of the release launcher")


def run(executable, *, require_single=False):
    executable = app_executable(executable)
    identifier = "qa-" + uuid.uuid4().hex
    credential_target = "PerchDesk/Profile/" + identifier
    mac = saved_mac()
    user, password = credential_file().read_text(encoding="utf-8-sig").splitlines()
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        folder = Path(directory)
        profile = folder / "PerchDesk" / "profiles.json"
        profile.parent.mkdir()
        language = "zh-TW"
        profile.with_name("language.json").write_text(json.dumps(language), encoding="utf-8")
        profile.write_text(json.dumps([{"id":identifier, "host":mac["Host"], "port":str(mac["Port"]),
                                       "username":user, "remember":True, "clipboard":False,
                                       "reconnect":False, "read_only":True}]),
                           encoding="utf-8")
        env = {**os.environ, "LOCALAPPDATA":directory, "WEBVIEW2_USER_DATA_FOLDER":str(folder/"web"),
               "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS":f"--remote-debugging-port={port} --remote-debugging-address=127.0.0.1"}
        session_credential(credential_target, password)
        try:
            child = subprocess.Popen([str(executable), "--profile", identifier], env=env)
            try:
                url = wait_for(lambda: viewer_endpoint(port), 25, "Production launcher did not start the session viewer")
                with connect(url, proxy=None) as ws:
                    dev = DevTools(ws)
                    try:
                        def ready():
                            state = snapshot(dev)
                            if state["encrypted"] and state["streaming"] and state["decoded"] > 0:
                                return state
                        result = wait_for(ready, 28, "Real saved shortcut did not open an encrypted desktop")
                        result["viewerLanguage"] = dev.js("document.documentElement.lang")
                        if result["viewerLanguage"] != language:
                            raise RuntimeError("The real viewer did not inherit the launcher's saved language")
                        result.update(studio_child(child.pid, executable))
                        if require_single and not result['sameExecutablePath']:
                            raise RuntimeError("The high-performance child did not use the isolated release executable")
                        with executable.open('rb') as binary:
                            result["releaseSha256"] = hashlib.file_digest(binary, "sha256").hexdigest()
                    finally:
                        dev.js("window.ipc.postMessage('close')")
            finally:
                if child.poll() is None:
                    try:
                        win32gui.PostMessage(window_handle(child.pid).value, 0x0010, 0, 0)
                        child.wait(timeout=5)
                    except (RuntimeError, subprocess.TimeoutExpired):
                        child.terminate()
                        child.wait(timeout=5)
        finally:
            win32cred.CredDelete(credential_target, win32cred.CRED_TYPE_GENERIC)
        return {"entry":f"{executable.name} --profile","temporaryCredentialRemoved":True, **result}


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
