"""Read-only F11 probe. Run on Windows and optionally on the Mac at the same time."""
import argparse
import ctypes as c
import json
import sys
import time
from datetime import datetime, timezone


def windows_reader():
    from ctypes import wintypes as w

    user = c.WinDLL("user32", use_last_error=True)
    shcore = c.WinDLL("shcore")

    def bind(name, result, *args):
        fn = getattr(user, name)
        fn.argtypes, fn.restype = args, result
        return fn

    def check(result):
        if not result:
            raise c.WinError(c.get_last_error())
        return result

    class Info(c.Structure):
        _fields_ = [("size", w.DWORD), ("bounds", w.RECT), ("work", w.RECT),
                    ("flags", w.DWORD), ("device", w.WCHAR * 32)]

    class Mode(c.Structure):
        # DEVMODEW through dmDisplayFrequency, then the remaining 8 DWORDs.
        _fields_ = [("name", w.WCHAR * 32), ("spec", w.WORD), ("driver", w.WORD),
                    ("size", w.WORD), ("extra", w.WORD), ("fields", w.DWORD),
                    ("position", w.POINT), ("orientation", w.DWORD), ("fixed", w.DWORD),
                    ("printer", w.SHORT * 5), ("form", w.WCHAR * 32), ("log_pixels", w.WORD),
                    ("bpp", w.DWORD), ("width", w.DWORD), ("height", w.DWORD),
                    ("flags", w.DWORD), ("hz", w.DWORD), ("rest", w.DWORD * 8)]

    assert c.sizeof(Mode) == 220 and Mode.hz.offset == 184
    check(bind("SetThreadDpiAwarenessContext", w.HANDLE, w.HANDLE)(-4))
    hwnd = check(bind("GetForegroundWindow", w.HWND)())
    rect = bind("GetWindowRect", w.BOOL, w.HWND, c.POINTER(w.RECT))
    zoomed = bind("IsZoomed", w.BOOL, w.HWND)
    dpi = bind("GetDpiForWindow", w.UINT, w.HWND)
    nearest = bind("MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
    info = bind("GetMonitorInfoW", w.BOOL, w.HANDLE, c.POINTER(Info))
    settings = bind("EnumDisplaySettingsW", w.BOOL, w.LPCWSTR, w.DWORD, c.POINTER(Mode))
    callback = c.WINFUNCTYPE(w.BOOL, w.HANDLE, w.HDC, c.POINTER(w.RECT), w.LPARAM)
    enum = bind("EnumDisplayMonitors", w.BOOL, w.HDC, c.POINTER(w.RECT), callback, w.LPARAM)
    get_dpi = shcore.GetDpiForMonitor
    get_dpi.argtypes = [w.HANDLE, c.c_int, c.POINTER(w.UINT), c.POINTER(w.UINT)]
    get_dpi.restype = w.LONG

    def edges(r):
        return [r.left, r.top, r.right, r.bottom]

    def read():
        handles, displays = [], {}
        visit = callback(lambda handle, *_: handles.append(handle) is None)
        check(enum(None, None, visit, 0))
        current = check(nearest(hwnd, 2))
        target = None
        for handle in handles:
            monitor, mode = Info(), Mode()
            monitor.size, mode.size = c.sizeof(Info), c.sizeof(Mode)
            check(info(handle, c.byref(monitor)))
            check(settings(monitor.device, -1, c.byref(mode)))
            x, y = w.UINT(), w.UINT()
            if get_dpi(handle, 0, c.byref(x), c.byref(y)) != 0:
                raise RuntimeError("GetDpiForMonitor failed")
            if current == handle:
                target = monitor.device
            displays[monitor.device] = dict(
                bounds=edges(monitor.bounds), primary=bool(monitor.flags & 1),
                pixels=[mode.width, mode.height], hz=mode.hz, dpi=x.value)
        if target is None:
            raise RuntimeError("Target monitor disappeared")
        bounds = w.RECT()
        check(rect(hwnd, c.byref(bounds)))
        return dict(displays=displays, window=dict(
            display=target, bounds=edges(bounds), maximized=bool(zoomed(hwnd)), dpi=check(dpi(hwnd))))

    return read


def mac_reader():
    cg = c.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    uid, ptr = c.c_uint32, c.c_void_p
    cg.CGGetActiveDisplayList.argtypes = [uid, c.POINTER(uid), c.POINTER(uid)]
    cg.CGDisplayCopyDisplayMode.argtypes = [uid]
    cg.CGDisplayCopyDisplayMode.restype = ptr
    cg.CGDisplayModeRelease.argtypes = [ptr]
    cg.CGDisplayModeRelease.restype = None
    getters = {}
    for key in ("Width", "Height", "PixelWidth", "PixelHeight", "RefreshRate"):
        fn = getattr(cg, "CGDisplayModeGet" + key)
        fn.argtypes = [ptr]
        fn.restype = c.c_double if key == "RefreshRate" else c.c_size_t
        getters[key] = fn

    def read():
        ids, count, displays = (uid * 32)(), uid(), {}
        if cg.CGGetActiveDisplayList(len(ids), ids, c.byref(count)) or not count.value:
            raise RuntimeError("Cannot enumerate Mac displays")
        for display in ids[:count.value]:
            mode = cg.CGDisplayCopyDisplayMode(display)
            if not mode:
                raise RuntimeError("Cannot read Mac display mode")
            try:
                displays[str(display)] = {key: fn(mode) for key, fn in getters.items()}
            finally:
                cg.CGDisplayModeRelease(mode)
        return dict(displays=displays)

    return read


def verdict(samples):
    """Compare every output, including transitions which later revert."""
    first, last = samples[0], samples[-1]
    window = first["window"]
    display = window["display"]
    failures = []
    for sample in samples:
        if sample["displays"] != first["displays"]:
            failures.append("Windows display mode, DPI or topology changed")
            break
    if any(s["window"]["display"] != display for s in samples):
        failures.append("window changed monitor")
    if last["window"] != window:
        failures.append("window bounds, DPI or maximization did not restore")
    full = first["displays"][display]["bounds"]
    if window["bounds"] == full or not any(s["window"]["bounds"] == full for s in samples):
        failures.append("inconclusive: no distinct fullscreen entry on the original monitor")
    if any(d["hz"] <= 1 for d in first["displays"].values()):
        failures.append("inconclusive: Windows did not report a refresh rate")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=20)
    parser.add_argument("--out", required=True, help="new JSONL file")
    args = parser.parse_args()
    if sys.platform not in ("win32", "darwin") or args.seconds < 5:
        parser.error("run on Windows or macOS for at least five seconds")
    windows = sys.platform == "win32"
    if windows:
        print("Focus the windowed Hu Remote within 5 s. Toggle F11 twice during capture.", flush=True)
        time.sleep(5)
    read = windows_reader() if windows else mac_reader()
    samples = []
    with open(args.out, "x", encoding="utf-8") as out:
        start = time.monotonic()
        while True:
            sample = read()
            if not samples or sample != samples[-1]:
                stamp = datetime.now(timezone.utc).isoformat(timespec="milliseconds")
                print(json.dumps(dict(utc=stamp, platform=sys.platform, **sample)), file=out, flush=True)
                samples.append(sample)
            if time.monotonic() - start >= args.seconds:
                break
            time.sleep(0.1)
    if windows:
        failures = verdict(samples)
        if failures:
            sys.exit("\n".join(failures))
        print("PASS: sampled Windows modes and window restore. Mac not assessed.")
    else:
        print("Mac trace only. Compare display IDs, mode pixels and logical dimensions.")


if __name__ == "__main__":
    main()
