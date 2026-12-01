"""Check Windows session and clipboard availability without accessing clipboard contents."""
import argparse
import ctypes as c
from ctypes import wintypes as w
import json
from pathlib import Path


class SessionPrefix(c.Structure):
    _fields_ = [("session", w.DWORD), ("state", c.c_int), ("flags", w.LONG)]


class LevelData(c.Union):
    # WTSINFOEX_LEVEL1_W contains LARGE_INTEGER members after its string fields.
    _fields_ = [("level1", SessionPrefix), ("alignment", c.c_int64)]


class SessionInfo(c.Structure):
    _fields_ = [("level", w.DWORD), ("data", LevelData)]


def session_state():
    wts = c.WinDLL("wtsapi32", use_last_error=True)
    ptr, length = c.c_void_p(), w.DWORD()
    state = "unknown"
    if wts.WTSQuerySessionInformationW(None, w.DWORD(0xffffffff), 25, c.byref(ptr), c.byref(length)):
        try:
            if length.value >= c.sizeof(SessionInfo):
                info = c.cast(ptr, c.POINTER(SessionInfo)).contents
                if info.level == 1:
                    state = {0: "locked", 1: "unlocked"}.get(info.data.level1.flags, "unknown")
        finally:
            wts.WTSFreeMemory(ptr)
    return state


def check():
    state = session_state()
    user = c.WinDLL("user32", use_last_error=True)
    opened = bool(user.OpenClipboard(None))
    error = 0 if opened else c.get_last_error()
    if opened:
        user.CloseClipboard()
    return {"sessionState":state, "systemClipboardOpened":opened, "win32Error":error,
            "clipboardContentsAccessed":False}


def require_clipboard_desktop():
    status = check()
    if status["sessionState"] == "locked" and not status["systemClipboardOpened"]:
        raise RuntimeError(f"Windows desktop is locked and OpenClipboard failed with Win32 {status['win32Error']}. "
                           "The system clipboard test did not start.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    output = json.dumps(check(), indent=2)
    if args.report:
        args.report.write_text(output + "\n", encoding="utf-8")
    print(output)
