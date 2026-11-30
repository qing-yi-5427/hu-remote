"""Round-trip test for independently accessed Windows and Mac text pasteboards."""

import base64
import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import tempfile
import time

import win32clipboard
import win32con
import win32gui
import pywintypes
from websockets.sync.client import connect

from legacy_session import DevTools, viewer_endpoint, wait_for
from app_executable import studio_command
from mac_fixture import credential_file, saved_mac
from studio_transfers import SSH

TO_MAC = 'PerchDesk QA · Windows 往 Mac\n测试 🪺 0417'
TO_WINDOWS = 'PerchDesk QA · Mac 往 Windows\n测试 🪺 2921'
KEY_MARKER = 'PerchDesk QA Command keyboard marker 5531'
MARKERS = {TO_MAC, TO_WINDOWS, KEY_MARKER}

USER32 = ctypes.WinDLL('user32')
OLE32 = ctypes.WinDLL('ole32')
USER32.SetClipboardData.argtypes = [wintypes.UINT, wintypes.HANDLE]
USER32.SetClipboardData.restype = wintypes.HANDLE
OLE32.OleDuplicateData.argtypes = [wintypes.HANDLE, wintypes.WORD, wintypes.UINT]
OLE32.OleDuplicateData.restype = wintypes.HANDLE


@contextmanager
def open_windows(hwnd=0):
    def open_once():
        try:
            win32clipboard.OpenClipboard(hwnd)
            return True
        except (OSError, pywintypes.error):
            return None
    wait_for(open_once, 1.5, 'Windows clipboard stayed busy')
    try:
        yield
    finally:
        win32clipboard.CloseClipboard()


def windows_text():
    with open_windows():
        try:
            return win32clipboard.GetClipboardData(win32con.CF_UNICODETEXT).replace('\r\n', '\n')
        except (TypeError, OSError, pywintypes.error):
            return None


def windows_signature():
    with open_windows():
        for fmt in (win32con.CF_DIBV5, win32con.CF_DIB, win32con.CF_UNICODETEXT):
            if win32clipboard.IsClipboardFormatAvailable(fmt):
                value = win32clipboard.GetClipboardData(fmt)
                if isinstance(value, str):
                    value = value.encode()
                if isinstance(value, bytes):
                    return (fmt, hashlib.sha256(value).digest())
    return None


@contextmanager
def preserve_windows():
    # Duplicate every existing native representation before changing anything.
    # Skip testing if original clipboard ownership cannot be safely restored.
    hwnd = win32gui.CreateWindowEx(0, 'STATIC', 'PerchDesk Clipboard QA', 0, 0, 0, 0, 0, 0, 0, 0, None)
    saved = []
    try:
        with open_windows(hwnd):
            fmt = win32clipboard.EnumClipboardFormats(0)
            while fmt:
                handle = win32clipboard.GetClipboardDataHandle(fmt)
                duplicate = OLE32.OleDuplicateData(handle, fmt, 0) if handle else 0
                if not duplicate:
                    raise RuntimeError('Could not safely snapshot the Windows clipboard')
                saved.append((fmt, duplicate))
                fmt = win32clipboard.EnumClipboardFormats(fmt)
        original_sequence = win32clipboard.GetClipboardSequenceNumber()
        def write(text):
            with open_windows(hwnd):
                if win32clipboard.GetClipboardSequenceNumber() != original_sequence:
                    raise RuntimeError('Windows clipboard changed during the test setup')
                win32clipboard.EmptyClipboard()
                win32clipboard.SetClipboardText(text, win32con.CF_UNICODETEXT)
        yield write
    finally:
        with open_windows(hwnd):
            try:
                current = win32clipboard.GetClipboardData(win32con.CF_UNICODETEXT).replace('\r\n', '\n')
            except (TypeError, OSError, pywintypes.error):
                current = None
            if current in MARKERS:
                win32clipboard.EmptyClipboard()
                for fmt, duplicate in saved:
                    if not USER32.SetClipboardData(fmt, duplicate):
                        raise RuntimeError('Could not restore a Windows clipboard format')
        win32gui.DestroyWindow(hwnd)


MAC_FIXTURE = r'''
import AppKit
@MainActor
final class KeyWindow: NSWindow {
    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyDown && event.charactersIgnoringModifiers?.lowercased() == "c",
           event.modifierFlags.contains(.command) && !event.modifierFlags.contains(.control) {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString("PerchDesk QA Command keyboard marker 5531", forType:.string)
            return
        }
        super.sendEvent(event)
    }
}
@MainActor
func run() {
let board = NSPasteboard.general
var originals = [NSPasteboardItem]()
var total = 0
for item in board.pasteboardItems ?? [] {
    let copy = NSPasteboardItem()
    for type in item.types {
        guard let data = item.data(forType:type) else { exit(2) }
        total += data.count
        if total > 32*1024*1024 { exit(2) }
        copy.setData(data,forType:type)
    }
    originals.append(copy)
}
let marks = Set(CommandLine.arguments.dropFirst().compactMap {
    Data(base64Encoded:$0).flatMap { String(data:$0,encoding:.utf8) }
})
func restore() {
    if let current = board.string(forType:.string), marks.contains(current) {
        board.clearContents()
        if !originals.isEmpty && !board.writeObjects(originals) { exit(5) }
        print("MAC_RESTORED")
    } else {
        print("MAC_UNCHANGED")
    }
    fflush(stdout)
}
print("READY"); fflush(stdout)
let app = NSApplication.shared
let before = NSWorkspace.shared.frontmostApplication
var keyWindow: KeyWindow?
func finish() {
    restore()
    if keyWindow?.isKeyWindow == true { _ = before?.activate(options:[]) }
    keyWindow?.close()
    exit(0)
}
DispatchQueue.global().async {
    while let line = readLine(), line != "done" {
        if line == "probe" {
            DispatchQueue.main.async {
                let value = board.string(forType:.string)
                let marker = marks.first(where:{ $0.hasSuffix("2921") })
                print("BOARD \(value != nil && value == marker ? 1 : 0) \(board.changeCount)")
                fflush(stdout)
            }
        } else if line == "keyboard" {
            DispatchQueue.main.async {
                guard let screen = NSScreen.screens.first(where: {
                    $0.localizedName.localizedCaseInsensitiveContains("Screen Sharing Virtual Display")
                }) else { print("KEY_UNAVAILABLE"); fflush(stdout); return }
                let origin = CGPoint(x:screen.frame.midX-190, y:screen.frame.midY-50)
                let frame = CGRect(origin:origin, size:CGSize(width:380,height:100))
                let window = KeyWindow(contentRect:frame, styleMask:[.titled,.closable], backing:.buffered, defer:false, screen:screen)
                window.title = "PerchDesk keyboard QA"
                window.setFrame(frame, display:true)
                window.contentView = NSTextView(frame:CGRect(origin:.zero, size:frame.size))
                window.makeKeyAndOrderFront(nil)
                app.activate(ignoringOtherApps:true)
                keyWindow = window
                print("KEY_READY"); fflush(stdout)
            }
        }
    }
    DispatchQueue.main.async { finish() }
}
app.setActivationPolicy(.accessory)
DispatchQueue.main.asyncAfter(deadline:.now()+50) { finish() }
app.run()
}
MainActor.assumeIsolated { run() }
'''


def mac_clipboard_guard(ssh):
    markers = ' '.join(shlex.quote(base64.b64encode(marker.encode()).decode()) for marker in MARKERS)
    return ssh.start('swift -swift-version 5 -e ' + shlex.quote(MAC_FIXTURE) + ' ' + markers)


def exercise_ctrl_copy(dev):
    dev.js("textQaUi.rfb.focus()")
    for kind, key, code, vk, modifiers in [
        ('rawKeyDown', 'Control', 'ControlLeft', 17, 2),
        ('rawKeyDown', 'c', 'KeyC', 67, 2),
        ('keyUp', 'c', 'KeyC', 67, 2),
        ('keyUp', 'Control', 'ControlLeft', 17, 0),
    ]:
        dev.call('Input.dispatchKeyEvent', type=kind, key=key, code=code, modifiers=modifiers,
                 windowsVirtualKeyCode=vk, nativeVirtualKeyCode=vk)


def mac_clipboard(ssh):
    return ssh.cmd('LC_CTYPE=en_US.UTF-8 /usr/bin/pbpaste')


def set_mac_clipboard(ssh, text):
    marker = shlex.quote(base64.b64encode(text.encode()).decode())
    ssh.cmd(f"printf '%s' {marker} | /usr/bin/base64 -D | LC_CTYPE=en_US.UTF-8 /usr/bin/pbcopy")


def probe_appkit_board(guard):
    guard.stdin.write(b'probe\n')
    guard.stdin.flush()
    reply = guard.stdout.readline().decode('ascii', errors='replace').strip().split()
    if len(reply) != 3 or reply[0] != 'BOARD':
        return None
    return {'matched':reply[1] == '1', 'changeCount':int(reply[2])}


def wait_test(predicate, seconds):
    try:
        return bool(wait_for(predicate, seconds, 'clipboard marker did not arrive'))
    except RuntimeError:
        return False


def test(binary):
    from clipboard_preflight import require_clipboard_desktop
    require_clipboard_desktop()
    result = {}
    target = saved_mac()
    user, password = credential_file().read_text(encoding='utf-8-sig').splitlines()
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        debug = probe.getsockname()[1]
    with tempfile.TemporaryDirectory(prefix='perchdesk-text-qa-', ignore_cleanup_errors=True) as path:
        folder = Path(path)
        ssh = SSH(folder)
        env = {**os.environ, 'WEBVIEW2_USER_DATA_FOLDER': str(folder/'profile'),
               'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS': f'--remote-debugging-port={debug} --remote-debugging-address=127.0.0.1'}
        original = windows_signature()
        with preserve_windows() as windows_write:
            child = subprocess.Popen(
                [*studio_command(binary), '--host', target['Host'], '--port', str(target['Port']),
                 '--session', 'highperf', '--density', 'physical', '--autostart', '1', '--credentials-stdin', '1',
                 '--clipboard', '0'],
                env=env, stdin=subprocess.PIPE,
            )
            guard = None
            try:
                child.stdin.write(json.dumps({'username': user, 'password': password}).encode())
                child.stdin.close()
                uri = wait_for(lambda: viewer_endpoint(debug), 12, 'Studio viewer unavailable')
                with connect(uri, proxy=None) as ws:
                    dev = DevTools(ws)
                    dev.js("import('./noVNC/app/ui.js').then(module => {window.textQaUi=module.default})")
                    wait_for(lambda: dev.js("!!textQaUi.rfb?.ardHighPerformanceActive && !!textQaUi.rfb?._ardEncryptionEnabled"), 25,
                             'High Performance encrypted session unavailable')
                    result['highPerformance'] = True
                    guard = mac_clipboard_guard(ssh)
                    if guard.stdout.readline().strip() != b'READY':
                        raise RuntimeError('Could not safely snapshot the Mac clipboard')
                    windows_write(TO_MAC)
                    dev.call('Emulation.setFocusEmulationEnabled', enabled=True)
                    dev.js((r"""(() => {
                        const r = textQaUi.rfb;
                        const request = r.requestRemoteClipboard.bind(r), write = r._writeClipboard.bind(r);
                        const image = r._perchRemoteImage;
                        window.textQaStats = {requests:0, writes:0, targetWrites:0, images:0, outcomes:{}};
                        window.perchDeskClipboardWriteStatus = status => {
                            textQaStats.outcomes[status] = (textQaStats.outcomes[status] || 0)+1;
                        };
                        r.requestRemoteClipboard = () => {textQaStats.requests++; return request();};
                        r._writeClipboard = text => {
                            textQaStats.writes++;
                            if (text.replaceAll('\r\n','\n') === QA_MARKER) textQaStats.targetWrites++;
                            return write(text);
                        };
                        if (image) r._perchRemoteImage = blob => {textQaStats.images++; return image(blob);};
                    })()""").replace('QA_MARKER',json.dumps(TO_WINDOWS)))
                    dev.js("document.getElementById('noVNC_clipboard_sync_button').click()")
                    result['windowsToMacAutomatic'] = wait_test(lambda: mac_clipboard(ssh) == TO_MAC, 5)
                    if not result['windowsToMacAutomatic']:
                        dev.js("document.getElementById('noVNC_clipboard_send_button').click()")
                        result['windowsToMacExplicit'] = wait_test(lambda: mac_clipboard(ssh) == TO_MAC, 3)
                    set_mac_clipboard(ssh, TO_WINDOWS)
                    result['macToWindowsAutomatic'] = wait_test(lambda: windows_text() == TO_WINDOWS, 5)
                    result['automaticPath'] = dev.js("({...textQaStats, focused:document.hasFocus()})")
                    if not result['macToWindowsAutomatic']:
                        dev.js("document.getElementById('noVNC_clipboard_get_button').click()")
                        result['macToWindowsExplicit'] = wait_test(lambda: windows_text() == TO_WINDOWS, 3)
                    guard.stdin.write(b'keyboard\n')
                    guard.stdin.flush()
                    if guard.stdout.readline().strip() == b'KEY_READY':
                        time.sleep(.35)
                        exercise_ctrl_copy(dev)
                        result['ctrlCReachedMacAsCommandC'] = wait_test(lambda: mac_clipboard(ssh) == KEY_MARKER, 4)
                    else:
                        result['ctrlCReachedMacAsCommandC'] = None
                    dev.js("window.ipc.postMessage('close')")
                child.wait(7)
            finally:
                if child.poll() is None:
                    child.terminate()
                    child.wait()
                if guard is not None:
                    guard_output, _ = guard.communicate(b'done\n', timeout=10)
                    result['macClipboardRestored'] = guard.returncode == 0 and any(
                        marker in guard_output for marker in (b'MAC_RESTORED', b'MAC_UNCHANGED')
                    )
        result['windowsClipboardRestored'] = windows_signature() == original
    return result


def observe_remote(binary):
    target = saved_mac()
    user, password = credential_file().read_text(encoding='utf-8-sig').splitlines()
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        debug = probe.getsockname()[1]
    with tempfile.TemporaryDirectory(prefix='perchdesk-text-observe-', ignore_cleanup_errors=True) as path:
        folder = Path(path)
        ssh = SSH(folder)
        env = {**os.environ, 'WEBVIEW2_USER_DATA_FOLDER': str(folder/'profile'),
               'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS': f'--remote-debugging-port={debug} --remote-debugging-address=127.0.0.1'}
        child = subprocess.Popen(
            [*studio_command(binary), '--host', target['Host'], '--port', str(target['Port']),
             '--session', 'highperf', '--density', 'physical', '--autostart', '1',
             '--credentials-stdin', '1', '--clipboard', '0', '--qa-clipboard-observer', '1'],
            env=env, stdin=subprocess.PIPE,
        )
        guard = None
        try:
            child.stdin.write(json.dumps({'username':user,'password':password}).encode())
            child.stdin.close()
            uri = wait_for(lambda: viewer_endpoint(debug), 12, 'Studio viewer unavailable')
            with connect(uri, proxy=None) as ws:
                dev = DevTools(ws)
                dev.js("import('./noVNC/app/ui.js').then(module => {window.textQaUi=module.default})")
                wait_for(lambda: dev.js("!!textQaUi.rfb?.ardHighPerformanceActive && !!textQaUi.rfb?._ardEncryptionEnabled"),
                         25, 'High Performance encrypted session unavailable')
                if not dev.js("window.perchDeskQaObserveClipboard === true"):
                    raise RuntimeError('Studio QA clipboard observation is unavailable')
                dev.js("""(() => {
                    window.remoteClipboardEvents = [];
                    window.remoteClipboardStart = performance.now();
                    window.perchDeskQaClipEvent = (matched, explicit) => window.remoteClipboardEvents.push({
                        matched, explicit, ms:Math.round(performance.now() - window.remoteClipboardStart),
                    });
                    const r = textQaUi.rfb;
                    const request = r.requestRemoteClipboard.bind(r);
                    window.remoteRequestCount = 0;
                    r.requestRemoteClipboard = () => {window.remoteRequestCount++; return request();};
                })()""")
                guard = mac_clipboard_guard(ssh)
                if guard.stdout.readline().strip() != b'READY':
                    raise RuntimeError('Could not safely snapshot the Mac clipboard')
                appkit_before = probe_appkit_board(guard)
                dev.call('Emulation.setFocusEmulationEnabled', enabled=True)
                wait_for(lambda: dev.js("!document.getElementById('noVNC_clipboard_sync_button').disabled"), 4,
                         'Clipboard controls did not become ready')
                dev.js("document.getElementById('noVNC_clipboard_sync_button').click()")
                if not dev.js("document.getElementById('noVNC_clipboard_sync_button').classList.contains('noVNC_selected')"):
                    raise RuntimeError('Could not activate clipboard synchronization')
                dev.js("window.remoteClipboardStart = performance.now();")
                marker = shlex.quote(base64.b64encode(TO_WINDOWS.encode()).decode())
                immediate = ssh.cmd(f"printf '%s' {marker} | /usr/bin/base64 -D | LC_CTYPE=en_US.UTF-8 /usr/bin/pbcopy; LC_CTYPE=en_US.UTF-8 /usr/bin/pbpaste")
                result = {'highPerformance':True, 'windowsSystemClipboardAccessed':False,
                          'macMarkerImmediatelyMatched':immediate == TO_WINDOWS,
                          'appKitBefore':appkit_before, 'appKitAfter':probe_appkit_board(guard),
                          'sshMatchesConsoleUid':ssh.cmd('if [ "$(id -u)" = "$(stat -f %u /dev/console)" ]; then echo yes; else echo no; fi') == 'yes'}
                result['automaticMatched'] = wait_test(
                    lambda: dev.js("remoteClipboardEvents.some(e=>e.matched && !e.explicit)"), 5
                )
                if not result['automaticMatched']:
                    dev.js("document.getElementById('noVNC_clipboard_get_button').click()")
                    result['explicitMatched'] = wait_test(
                        lambda: dev.js("remoteClipboardEvents.some(e=>e.matched && e.explicit)"), 3
                    )
                result['receiveEvents'] = dev.js('remoteClipboardEvents')
                result['requests'] = dev.js('remoteRequestCount')
                result['macMarkerStillCurrent'] = mac_clipboard(ssh) == TO_WINDOWS
                dev.js("window.ipc.postMessage('close')")
            child.wait(7)
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait()
            if guard is not None:
                output, _ = guard.communicate(b'done\n', timeout=10)
                if guard.returncode != 0 or not any(marker in output for marker in (b'MAC_RESTORED', b'MAC_UNCHANGED')):
                    raise RuntimeError('Mac clipboard guard did not confirm restoration')
        result['macClipboardRestored'] = True
        return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--exe', '--binary', dest='binary', type=Path)
    parser.add_argument('--observe-remote', action='store_true')
    args = parser.parse_args()
    print(json.dumps((observe_remote if args.observe_remote else test)(args.binary), ensure_ascii=False, indent=2))
