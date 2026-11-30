"""Exercise the visible clipboard panel on the authorized Mac without using the Windows clipboard."""
import argparse
import hashlib
import json
from pathlib import Path
import tempfile

from legacy_session import wait_for
from studio_display import viewer, snapshot
from studio_text import TO_MAC, TO_WINDOWS, mac_clipboard, mac_clipboard_guard, set_mac_clipboard
from studio_transfers import SSH


def test():
    result = {"windowsClipboardSync": False}
    with tempfile.TemporaryDirectory() as directory, viewer("highperf", "physical", control=True) as (dev, _):
        wait_for(lambda: snapshot(dev)["streaming"], 25, "Encrypted Mac virtual desktop unavailable")
        ssh = SSH(Path(directory))
        guard = mac_clipboard_guard(ssh)
        try:
            if guard.stdout.readline().strip() != b"READY":
                raise RuntimeError("Could not preserve the existing Mac pasteboard")
            dev.js("document.querySelector('#deskBar [aria-label=会话工具]').click()")
            dev.js("document.querySelector('#deskTools [aria-label=剪贴板]').click()")
            dev.js("document.querySelector('#desk-clipboard-compose').open = true")
            value = json.dumps(TO_MAC)
            dev.js(f"(() => {{ const e=document.querySelector('#desk-clipboard-input'); e.value={value}; "
                   "e.dispatchEvent(new Event('input',{bubbles:true})); document.querySelector('#desk-clipboard-send-text').click(); })()")
            wait_for(lambda: mac_clipboard(ssh) == TO_MAC, 6, "Mac did not receive the typed UTF-8 text")
            result["windowsPanelToMacPasteboard"] = True
            set_mac_clipboard(ssh, TO_WINDOWS)
            if mac_clipboard(ssh) != TO_WINDOWS:
                raise RuntimeError("Mac fixture was not installed")
            dev.js("document.querySelector('#desk-clipboard-read-panel').click()")
            expected = json.dumps(TO_WINDOWS)
            wait_for(lambda: dev.js(f"document.querySelector('#desk-clipboard-preview')?.value === {expected}"),
                     6, "Mac text did not appear in the visible panel")
            result["macPasteboardToWindowsPanel"] = True
            result["utf8Sha256"] = dev.js("""(async () => {
                let saved;
                const makeUrl = URL.createObjectURL;
                URL.createObjectURL = blob => {
                    saved = blob.arrayBuffer();
                    return makeUrl.call(URL, blob);
                };
                function capture(event) {
                    const link = event.target.closest('a[download]');
                    if (!link) return;
                    event.preventDefault();
                }
                document.addEventListener('click', capture, true);
                try {
                    document.querySelector('#desk-clipboard-save-text').click();
                    if (!saved) return null;
                    const digest = await crypto.subtle.digest('SHA-256', await saved);
                    return Array.from(new Uint8Array(digest), n => n.toString(16).padStart(2, '0')).join('');
                } finally { URL.createObjectURL = makeUrl; document.removeEventListener('click', capture, true); }
            })()""")
            if result["utf8Sha256"] != hashlib.sha256(TO_WINDOWS.encode()).hexdigest():
                raise RuntimeError("UTF-8 export did not preserve the Mac text")
            dev.js("window.qaPreviousPreview = document.querySelector('#desk-clipboard-preview');"
                   "document.querySelector('#mirraWinPanel > .mirraWinButtons > button').click()")
            wait_for(lambda: dev.js("!document.querySelector('#mirraWinPanel').open && qaPreviousPreview.value === ''"),
                     3, "Closing did not clear temporary text")
            result["clearOnClose"] = True
            result["encrypted"] = snapshot(dev)["encrypted"]
        finally:
            output, _ = guard.communicate(b"done\n", timeout=12)
            result["macClipboardRestored"] = guard.returncode == 0 and (
                b"MAC_RESTORED" in output or b"MAC_UNCHANGED" in output
            )
            if not result["macClipboardRestored"]:
                raise RuntimeError("Mac pasteboard restoration was not confirmed")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    data = json.dumps(test(), indent=2)
    if args.report:
        args.report.write_text(data + "\n", encoding="utf-8")
    print(data)
