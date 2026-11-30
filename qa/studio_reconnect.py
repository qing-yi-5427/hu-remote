"""Use the Studio Connect and Disconnect controls on one read-only Mac viewer."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
from time import monotonic, sleep

from legacy_session import wait_for
from mac_fixture import credential_file
from studio_display import viewer, window_handle


STATE = """(async () => {
    if (!location.pathname.endsWith('/ard.html')) return null;
    const {default:ui} = await import('./noVNC/app/ui.js');
    const rfb = ui.rfb, hp = rfb?._ardHp;
    const connect = document.querySelector('#noVNC_connect_dlg');
    const clipboard = document.querySelector('#noVNC_clipboard_sync_button');
    if (!connect || !clipboard) return null;
    const launch = new URLSearchParams(location.search);
    return {connected:!!ui.connected, encrypted:!!rfb?._ardEncryptionEnabled,
        readOnly:rfb ? rfb.viewOnly : launch.get('deskReadOnly') === '1',
        clipboardDisabled:launch.get('deskClipboard') === '0' && !clipboard.classList.contains('noVNC_selected'),
        virtualDisplay:!!rfb?.ardOnVirtualDisplay?.(), highPerformance:hp?.state === 'streaming',
        decodedFrames:hp?._sink?.stats?.decoded ?? 0, nativeMedia:!!hp?._nativeMedia,
        connectDialog:connect.classList.contains('noVNC_open'),
        credentialsPrompt:!!document.querySelector('#noVNC_credentials_dlg.noVNC_open'),
        sameViewerDocument:!!window.qaReconnectFirstSession,
        newRemoteSession:!!rfb && rfb !== window.qaReconnectFirstSession?.rfb,
        cleanDisconnect:window.qaReconnectFirstSession?.clean ?? null};
})()"""


def click(dev, selector):
    expression = f"""(() => {{
        const button = document.querySelector({json.dumps(selector)});
        if (!button || button.disabled || !button.getClientRects().length ||
            getComputedStyle(button).visibility !== 'visible') return false;
        button.click(); return true;
    }})()"""
    wait_for(lambda: dev.js(expression), 3, "The normal Studio control was not available")


def guard_minimized(hwnd):
    if not ctypes.windll.user32.IsIconic(hwnd):
        raise RuntimeError("The private viewer window did not stay minimized")


def submit_login(dev):
    username, password = credential_file().read_text(encoding="utf-8-sig").splitlines()[:2]
    dev.js(f"""(() => {{
        const [username,password] = {json.dumps([username, password])};
        document.querySelector('#noVNC_username_input').value = username;
        document.querySelector('#noVNC_password_input').value = password;
        document.querySelector('#noVNC_credentials_button').click();
    }})()""")


def connection(dev, hwnd, reconnect_report=None):
    def ready():
        guard_minimized(hwnd)
        state = dev.js(STATE)
        if state is None:
            return None
        failed_guards = [name for name in ("readOnly", "clipboardDisabled") if not state[name]]
        if failed_guards:
            raise RuntimeError("The session did not satisfy these privacy guards: " + ", ".join(failed_guards))
        if state["credentialsPrompt"] and reconnect_report is not None and not reconnect_report.get("loginPromptReentered"):
            submit_login(dev)
            reconnect_report["loginPromptReentered"] = True
        if state["connected"] and state["encrypted"] and state["highPerformance"] and state["decodedFrames"] > 0:
            if not state["virtualDisplay"]:
                raise RuntimeError("The viewer did not establish a virtual display")
            return state

    return wait_for(ready, 30, "Encrypted high-performance virtual display did not become ready")


def disconnect(dev):
    if not dev.js("document.body.classList.contains('deskShowControls')"):
        click(dev, "#deskBar button[aria-haspopup=menu]")
        if not dev.js("""(async () => {
            const {t} = await import('./locale/studio.js');
            const label = t('显示与音频设置');
            const item = [...document.querySelectorAll('#deskTools button[role=menuitem]')]
                .find(button => button.getAttribute('aria-label') === label);
            if (!item || !item.getClientRects().length) return false;
            item.click(); return true;
        })()"""):
            raise RuntimeError("The Studio Display & Audio tool was unavailable")
    click(dev, "#noVNC_disconnect_button")

    def idle():
        state = dev.js(STATE)
        return state if state and not state["connected"] and state["connectDialog"] else None

    return wait_for(idle, 8, "The viewer did not return to its disconnected Connect dialog")


def run(report):
    with viewer("highperf", "4k", mute_audio=True, autostart=False) as (dev, pid):
        hwnd = window_handle(pid)
        # SW_MINIMIZE. Do this on the Start page, before any display is connected.
        ctypes.windll.user32.ShowWindow(hwnd, 6)
        wait_for(lambda: ctypes.windll.user32.IsIconic(hwnd), 2, "Could not minimize the private viewer window")
        report["windowMinimizedBeforeConnection"] = True
        click(dev, "#start .primary")
        report["initialConnection"] = connection(dev, hwnd)
        dev.js("""(async () => {
            const {default:ui} = await import('./noVNC/app/ui.js');
            const first = window.qaReconnectFirstSession = {rfb:ui.rfb, clean:null};
            ui.rfb.addEventListener('disconnect', event => { first.clean = !!event.detail.clean; }, {once:true});
        })()""")

        ended = report["manualDisconnect"] = disconnect(dev)
        if not ended["cleanDisconnect"] or not ended["sameViewerDocument"]:
            raise RuntimeError("The first session did not disconnect cleanly in the same viewer")

        # A virtual display needs time to be removed by macOS before creating
        # another. Mirror the viewer's own minimum automatic-retry delay.
        idle_start = monotonic()
        while monotonic() - idle_start < 6.1:
            guard_minimized(hwnd)
            idle = dev.js(STATE)
            if not idle or idle["connected"] or not idle["connectDialog"]:
                raise RuntimeError("The viewer did not remain manually disconnected")
            sleep(.2)
        report["manualIdleSeconds"] = round(monotonic() - idle_start, 2)

        started = monotonic()
        click(dev, "#noVNC_connect_button")
        again = report["manualReconnect"] = connection(dev, hwnd, report)
        report["manualReconnectMilliseconds"] = round((monotonic() - started) * 1000)
        if not again["sameViewerDocument"] or not again["newRemoteSession"]:
            raise RuntimeError("Connect did not establish a fresh session in the same viewer")
        disconnect(dev)
        guard_minimized(hwnd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    with Path("target/release/perchdesk-studio.exe").open("rb") as exe:
        digest = hashlib.file_digest(exe, "sha256").hexdigest()
    report = {"releaseSha256": digest, "flow": "Start, Connect, Disconnect, Connect in the same viewer",
              "capturedRemotePixels": False, "passed": False}
    try:
        run(report)
    except RuntimeError as error:
        report["reason"] = str(error)
    else:
        report["passed"] = True
    result = json.dumps(report, ensure_ascii=False, indent=2)
    if args.report:
        args.report.write_text(result + "\n", encoding="utf-8")
    print(result)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
