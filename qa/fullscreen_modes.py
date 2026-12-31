"""Read-only F11 probe. Run on Windows and optionally on the Mac at the same time."""
import argparse
import ctypes as c
import json
import math
import sys
import time
from datetime import datetime, timezone
from fractions import Fraction


def _mode_index(packed, flags):
    # DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE packs the real mode in the
    # upper 16 bits. The low half is a clone group or a desktop-image index.
    return packed >> 16 if flags & 8 else packed


def _active_paths(bind, w):
    """Map active CCD source/target pairs to GDI names, not enumeration order."""
    u32 = w.DWORD
    count = c.POINTER(u32)

    class Luid(c.Structure):
        _fields_ = [("low", u32), ("high", w.LONG)]

        def key(self):
            return f"{self.high & 0xffffffff:08x}:{self.low:08x}"

    class Source(c.Structure):
        _fields_ = [("adapter", Luid), ("id", u32), ("index", u32), ("status", u32)]

    class Target(c.Structure):
        _fields_ = [("adapter", Luid), ("id", u32), ("index", u32),
                    ("output", u32), ("rotation", u32), ("scaling", u32),
                    ("refresh", u32 * 2), ("scan", u32), ("available", w.BOOL),
                    ("status", u32)]

    class Path(c.Structure):
        _fields_ = [("source", Source), ("target", Target), ("flags", u32)]

    class Signal(c.Structure):
        _fields_ = [("pixelRate", c.c_uint64), ("hSync", u32 * 2), ("vSync", u32 * 2),
                    ("active", u32 * 2), ("total", u32 * 2), ("standard", u32), ("scan", u32)]

    class Desktop(c.Structure):
        _fields_ = [("pixels", u32 * 2), ("format", u32), ("pos", w.POINT)]

    class Contents(c.Union):
        _fields_ = [("desktop", Desktop), ("signal", Signal)]

    class Mode(c.Structure):
        _fields_ = [("kind", u32), ("id", u32), ("adapter", Luid), ("data", Contents)]

    class SourceName(c.Structure):
        _fields_ = [("kind", u32), ("size", u32), ("adapter", Luid), ("id", u32),
                    ("name", w.WCHAR * 32)]

    assert (c.sizeof(Path), c.sizeof(Mode), c.sizeof(SourceName)) == (72, 64, 84)
    sizes = bind("GetDisplayConfigBufferSizes", w.LONG, u32, count, count)
    query = bind("QueryDisplayConfig", w.LONG, u32, count, c.POINTER(Path),
                 count, c.POINTER(Mode), c.c_void_p)
    device = bind("DisplayConfigGetDeviceInfo", w.LONG, c.POINTER(SourceName))
    # QDC_ONLY_ACTIVE_PATHS | QDC_VIRTUAL_MODE_AWARE; ask Windows 11 to
    # distinguish the virtual path refresh rate from physical vSync.
    options = 0x12 | (0x40 if sys.getwindowsversion().build >= 22000 else 0)

    def read():
        n, m = u32(), u32()
        code = sizes(options, c.byref(n), c.byref(m))
        if code:
            raise c.WinError(code)
        paths, modes = (Path * n.value)(), (Mode * m.value)()
        code = query(options, c.byref(n), paths, c.byref(m), modes, None)
        if code:
            # Even ERROR_INSUFFICIENT_BUFFER can signal a topology change
            # between these calls. Log the missed sample rather than hiding it.
            raise c.WinError(code)

        def checked_mode(endpoint, flags, kind):
            index = _mode_index(endpoint.index, flags)
            if index >= m.value:
                raise RuntimeError("Missing active display mode index")
            mode = modes[index]
            if (mode.kind, mode.id, mode.adapter.key()) != (kind, endpoint.id, endpoint.adapter.key()):
                raise RuntimeError("Display mode does not match active endpoint")
            return mode.data

        result = {}
        for path in paths[:n.value]:
            src, dst = path.source, path.target
            name = SourceName(1, c.sizeof(SourceName), src.adapter, src.id)
            code = device(c.byref(name))
            if code:
                raise c.WinError(code)
            desktop = checked_mode(src, path.flags, 1).desktop
            signal = checked_mode(dst, path.flags, 2).signal
            result.setdefault(name.name, []).append(dict(
                adapter=dst.adapter.key(), targetId=dst.id, sourceAdapter=src.adapter.key(),
                sourceId=src.id, sourcePixels=list(desktop.pixels),
                pixels=list(signal.active), hz=list(signal.vSync), pathHz=list(dst.refresh),
                rotation=dst.rotation, scan=signal.scan, scaling=dst.scaling,
                boost=bool(path.flags & 0x10), available=bool(dst.available)))
        for targets in result.values():
            targets.sort(key=lambda t: (t["adapter"], t["targetId"]))
        return result

    return read


def windows_reader(hwnd=None):
    """Pin a window once. Pass hwnd=0 to sample outputs independently of any window."""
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

    class Placement(c.Structure):
        _fields_ = [("length", w.UINT), ("flags", w.UINT), ("show", w.UINT),
                    ("minimum", w.POINT), ("maximum", w.POINT), ("normal", w.RECT)]

    class Mode(c.Structure):
        # DEVMODEW through dmDisplayFrequency, then the remaining 8 DWORDs.
        _fields_ = [("name", w.WCHAR * 32), ("spec", w.WORD), ("driver", w.WORD),
                    ("size", w.WORD), ("extra", w.WORD), ("fields", w.DWORD),
                    ("position", w.POINT), ("orientation", w.DWORD), ("fixed", w.DWORD),
                    ("printer", w.SHORT * 5), ("form", w.WCHAR * 32), ("log_pixels", w.WORD),
                    ("bpp", w.DWORD), ("width", w.DWORD), ("height", w.DWORD),
                    ("flags", w.DWORD), ("hz", w.DWORD), ("rest", w.DWORD * 8)]

    assert c.sizeof(Mode) == 220 and Mode.hz.offset == 184
    context = bind("SetThreadDpiAwarenessContext", w.HANDLE, w.HANDLE)
    paths = _active_paths(bind, w)
    if hwnd is None:
        hwnd = check(bind("GetForegroundWindow", w.HWND)())
    window_pid = bind("GetWindowThreadProcessId", w.DWORD, w.HWND, c.POINTER(w.DWORD))
    owner = w.DWORD()
    if hwnd:
        check(window_pid(hwnd, c.byref(owner)))
    rect = bind("GetWindowRect", w.BOOL, w.HWND, c.POINTER(w.RECT))
    client = bind("GetClientRect", w.BOOL, w.HWND, c.POINTER(w.RECT))
    to_screen = bind("ClientToScreen", w.BOOL, w.HWND, c.POINTER(w.POINT))
    style = bind("GetWindowLongW", w.LONG, w.HWND, c.c_int)
    placement = bind("GetWindowPlacement", w.BOOL, w.HWND, c.POINTER(Placement))
    iconic = bind("IsIconic", w.BOOL, w.HWND)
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

    def sample():
        handles, displays = [], {}
        visit = callback(lambda handle, *_: handles.append(handle) is None)
        check(enum(None, None, visit, 0))
        current = check(nearest(hwnd, 2)) if hwnd else None
        signals = paths()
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
                bounds=edges(monitor.bounds), work=edges(monitor.work), primary=bool(monitor.flags & 1),
                pixels=[mode.width, mode.height], hz=mode.hz, dpi=x.value,
                signals=signals.get(monitor.device, []))
        if not displays or displays.keys() != signals.keys():
            raise RuntimeError("Active display paths and desktop monitors disagree")
        if not hwnd:
            return dict(displays=displays)
        if target is None:
            raise RuntimeError("Target monitor disappeared")
        bounds, area, pid = w.RECT(), w.RECT(), w.DWORD()
        check(rect(hwnd, c.byref(bounds)))
        check(client(hwnd, c.byref(area)))
        origin = w.POINT()
        check(to_screen(hwnd, c.byref(origin)))
        window_style = style(hwnd, -16) & 0xffffffff  # GWL_STYLE
        saved = Placement(length=c.sizeof(Placement))
        check(placement(hwnd, c.byref(saved)))
        check(window_pid(hwnd, c.byref(pid)))
        if pid.value != owner.value:
            raise RuntimeError("Window owner changed")
        # A maximized HWND can look correct while restoring to another screen.
        # Keep these workspace coordinates separate from the visible screen bounds.
        return dict(displays=displays, normalWorkspace=edges(saved.normal),
                    windowStyle=window_style, clientOrigin=[origin.x, origin.y], window=dict(
            hwnd=hwnd, pid=pid.value, display=target, bounds=edges(bounds), client=[area.right, area.bottom],
            maximized=bool(zoomed(hwnd)), minimized=bool(iconic(hwnd)), dpi=check(dpi(hwnd))))

    def read():
        previous = check(context(-4))  # Per-monitor aware v2, on this thread only.
        try:
            return sample()
        finally:
            check(context(previous))

    return read


def mac_reader(*, allow_inactive=False):
    # Kept self-contained so the same reader can run via a fresh SSH process.
    import ctypes as c

    cg = c.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    uid, ptr = c.c_uint32, c.c_void_p
    cg.CGGetActiveDisplayList.argtypes = [uid, c.POINTER(uid), c.POINTER(uid)]
    cg.CGGetOnlineDisplayList.argtypes = cg.CGGetActiveDisplayList.argtypes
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

    def unavailable(reason):
        # A process started before the virtual display existed may only see
        # its online ID. That ID alone is not a reading of the display mode.
        ids, count = (uid * 32)(), uid()
        code = cg.CGGetOnlineDisplayList(len(ids), ids, c.byref(count))
        detail = f"CGGetOnlineDisplayList error {code}" if code else f"online IDs {ids[:count.value]}"
        raise RuntimeError(
            f"{reason} ({detail}). After the virtual display is streaming, start a fresh SSH "
            "session and Python process in the same Mac login, then capture again.")

    def read():
        ids, count, displays = (uid * 32)(), uid(), {}
        code = cg.CGGetActiveDisplayList(len(ids), ids, c.byref(count))
        if code:
            unavailable(f"CGGetActiveDisplayList error {code}")
        if not count.value and not allow_inactive:
            unavailable("CGGetActiveDisplayList returned no active displays")
        for display in ids[:count.value]:
            mode = cg.CGDisplayCopyDisplayMode(display)
            if not mode:
                unavailable(f"CGDisplayCopyDisplayMode returned no mode for display {display}")
            try:
                result = {key: fn(mode) for key, fn in getters.items()}
                if min(result[k] for k in ("Width", "Height", "PixelWidth", "PixelHeight")) <= 0:
                    unavailable(f"Missing Mac display dimensions for display {display}")
                displays[str(display)] = result
            finally:
                cg.CGDisplayModeRelease(mode)
        if allow_inactive:
            online = uid()
            code = cg.CGGetOnlineDisplayList(len(ids), ids, c.byref(online))
            if code:
                unavailable(f"CGGetOnlineDisplayList error {code}")
            return dict(displays=displays, online=online.value)
        return dict(displays=displays)

    return read


def _displays(sample):
    displays = sample.get("displays") if isinstance(sample, dict) else None
    return displays if isinstance(displays, dict) else {}


def _quality(samples, max_gap_ms):
    failures = []
    if len(samples) < 2 or any(not _displays(s) or s.get("error") for s in samples):
        failures.append("inconclusive: missing or failed display sample")
    if max_gap_ms is not None:
        previous = None
        for sample in samples:
            if not isinstance(sample, dict):
                continue
            now, duration = sample.get("elapsedMs"), sample.get("readMs")
            if (any(type(t) not in (int, float) or not math.isfinite(t) or t < 0
                    for t in (now, duration)) or duration > max_gap_ms or
                    (previous is not None and not 0 < now - previous <= max_gap_ms)):
                failures.append("inconclusive: invalid or excessive sampling gap")
                break
            previous = now
    return failures


def _positive_pair(pair):
    return (isinstance(pair, (list, tuple)) and len(pair) == 2 and
            all(type(value) is int and value > 0 for value in pair))


def _rect(bounds):
    return (isinstance(bounds, (list, tuple)) and len(bounds) == 4 and
            all(type(value) is int for value in bounds) and
            bounds[2] > bounds[0] and bounds[3] > bounds[1])


def _signal_key(signal):
    # Keep both raw fractions in the trace, but compare rates numerically.
    for field in ("pixels", "sourcePixels", "hz", "pathHz"):
        if not _positive_pair(signal[field]):
            raise ValueError("invalid signal dimensions or rate")
    if signal["available"] is False:
        raise ValueError("active target unavailable")
    if (signal["available"] is not True
            or any(not isinstance(signal[k], str) or not signal[k] for k in ("adapter", "sourceAdapter"))
            or type(signal["boost"]) is not bool
            or any(type(signal[k]) is not int or signal[k] < 0
                   for k in ("sourceId", "targetId", "rotation", "scan", "scaling"))):
        raise ValueError("invalid signal metadata")
    return {**signal, "hz": Fraction(*signal["hz"]), "pathHz": Fraction(*signal["pathHz"])}


def _desktop_state(display):
    desktop = {k: display[k] for k in ("pixels", "hz", "bounds", "primary", "dpi")}
    if (not _positive_pair(desktop["pixels"]) or not _rect(desktop["bounds"])
            or type(desktop["primary"]) is not bool
            or type(desktop["dpi"]) is not int or desktop["dpi"] <= 0
            or type(desktop["hz"]) is not int or desktop["hz"] <= 1):
        raise ValueError("unknown desktop mode")
    return desktop


def _target_states(display):
    targets = {}
    for raw in display["signals"]:
        signal = _signal_key(raw)
        key = signal["adapter"], signal["targetId"]
        if key in targets:
            raise ValueError("duplicate target")
        targets[key] = signal
    if not targets:
        raise ValueError("missing signal")
    return targets


def _value(value):
    if isinstance(value, Fraction):
        hz = f"{float(value):.3f}".removesuffix("0")
        return f"{hz} Hz ({value.numerator}/{value.denominator})"
    if isinstance(value, (list, tuple)) and len(value) == 2:
        return f"{value[0]}x{value[1]}"
    return str(value)


def _target_changes(targets, paths):
    # Compare each layer with its own baseline. Rotation, scaling and a
    # virtual refresh rate can all make adjacent layers differ legitimately.
    for adapter, target in sorted(targets.keys() ^ paths.keys()):
        event = "removed" if (adapter, target) in targets else "added"
        yield f"active signal target {adapter}/{target} {event}"
    for key, old in targets.items():
        if key not in paths or paths[key] == old:
            continue
        new = paths[key]
        for field, label in (
            ("sourcePixels", "CCD source pixels"), ("pixels", "active signal pixels"),
            ("hz", "active signal vSync"), ("pathHz", "CCD path refresh"),
            ("sourceAdapter", "CCD source adapter"), ("sourceId", "CCD source ID"),
            ("rotation", "active signal path rotation"), ("scaling", "CCD path scaling"),
            ("scan", "active signal scan"), ("boost", "CCD path refresh boost"),
        ):
            if old[field] != new[field]:
                change = f"{label} {_value(old[field])} -> {_value(new[field])}"
                if field == "sourcePixels" and old["pixels"] == new["pixels"]:
                    change += f" (active signal pixels unchanged at {_value(new['pixels'])})"
                if field == "pathHz" and old["hz"] == new["hz"]:
                    change += f" (active signal vSync unchanged at {_value(new['hz'])})"
                yield f"target {key[0]}/{key[1]} {change}"


def display_verdict(samples, *, max_gap_ms=None):
    """Compare outputs independently of window movement and taskbar work-area changes."""
    failures = _quality(samples, max_gap_ms)
    desktops, targets, topology = {}, {}, None
    incomplete, first_seen = {}, {}
    for number, sample in enumerate(samples, 1):
        displays = _displays(sample)
        if not displays:
            continue
        if topology is None:
            topology = set(displays)
        where = f"sample {number}"
        if "elapsedMs" in sample:
            where += f" at {sample['elapsedMs']} ms"
        if displays.keys() != topology:
            first_seen.setdefault("Windows display mode: topology changed", where)
        for name, d in displays.items():
            # Keep valid GDI changes even when the CCD target is unavailable
            # during a mode switch. Never count an incomplete sample as a pass.
            try:
                desktop = _desktop_state(d)
                initial = desktops.setdefault(name, desktop)
                role = "primary" if initial["primary"] else "secondary"
                prefix = f"Windows display mode: {name} ({role}) "
                if desktop != initial:
                    for key, old in initial.items():
                        if desktop[key] != old:
                            change = f"GDI desktop {key} {_value(old)} -> {_value(desktop[key])}"
                            first_seen.setdefault(prefix + change, where)
                paths = _target_states(d)
            except (KeyError, TypeError, ValueError) as error:
                reason = str(error) if isinstance(error, ValueError) else "missing desktop mode or active signal"
                incomplete.setdefault(f"inconclusive: {reason} on {name}", where)
                continue
            original = targets.setdefault(name, paths)
            if paths != original:
                for change in _target_changes(original, paths):
                    first_seen.setdefault(prefix + change, where)
    for change, where in (incomplete | first_seen).items():
        failures.append(f"{change} (first seen in {where})")
    return failures


def _window_recorded(sample):
    window = sample.get("window") if isinstance(sample, dict) else None
    return (isinstance(window, dict) and _rect(window.get("bounds")) and _positive_pair(window.get("client"))
            and _rect(sample.get("normalWorkspace")) and isinstance(window.get("display"), str)
            and isinstance(_displays(sample).get(window["display"]), dict)
            and all(type(window.get(k)) is int and window[k] > 0 for k in ("hwnd", "pid", "dpi"))
            and all(type(window.get(k)) is bool for k in ("maximized", "minimized")))


def windowed_frame(full, others):
    """Only the outer frame may extend one pixel, on the first clear edge."""
    l, t, r, b = full
    for frame in ([l, t, r, b + 1], [l, t - 1, r, b], [l, t, r + 1, b], [l - 1, t, r, b]):
        if not any(frame[0] < x1 and x0 < frame[2] and frame[1] < y1 and y0 < frame[3]
                   for x0, y0, x1, y1 in others):
            return frame
    return full


def verdict(samples, *, cycles=1, max_gap_ms=None, native_border=False, windowed=False, margin=False):
    """Require a distinct fullscreen entry and full restoration for each requested cycle."""
    failures = display_verdict(samples, max_gap_ms=max_gap_ms)
    if not samples or not all(_window_recorded(s) for s in samples):
        return failures + ["inconclusive: missing or invalid window, client or normal placement sample"]
    window = samples[0]["window"]
    display = window["display"]
    if any(s["window"][k] != window[k] for s in samples for k in ("hwnd", "pid")):
        failures.append("inconclusive: window handle or owner changed")
    if any(s["window"]["display"] != display for s in samples):
        failures.append("window changed monitor")
    if any(s["window"].get("minimized") for s in samples):
        failures.append("window minimized during capture")
    if samples[-1]["window"] != window:
        failures.append("window bounds, DPI or maximization did not restore")
    monitor = samples[0]["displays"][display]
    full = monitor.get("bounds")
    if not _rect(full) or (window["bounds"] == full and not window["maximized"]):
        return failures + ["inconclusive: no distinct fullscreen entry on the original monitor"]
    # Win+Shift+Arrow can leave an unchanged normal rectangle entirely on
    # a previous screen. Account for a taskbar on the left or top first.
    work = monitor.get("work")
    if window["maximized"] and not _rect(work):
        failures.append("inconclusive: missing work area for maximized window")
    elif window["maximized"]:
        x, y, r, b = samples[0]["normalWorkspace"]
        dx, dy = work[0] - full[0], work[1] - full[1]
        if r + dx <= full[0] or b + dy <= full[1] or x + dx >= full[2] or y + dy >= full[3]:
            failures.append("inconclusive: saved normal bounds on another screen, unmaximize to check monitor and size")
    size = [full[2] - full[0], full[3] - full[1]]
    outer = full
    if margin:
        windowed = True
        others = [v.get("bounds") for k, v in samples[0]["displays"].items() if k != display]
        if not all(_rect(rect) for rect in others):
            return failures + ["inconclusive: missing neighbouring display bounds"]
        outer = windowed_frame(full, others)
    completed = 0
    start = None
    guarded = False

    def check_exit(start, end):
        nonlocal completed
        # A maximized window can briefly show its normal frame on the way
        # into the next fullscreen. Do not count that as another cycle, or
        # accept a single correct frame followed by a wrong settled window.
        if end < len(samples) and samples[end - 1]["window"] != window:
            end -= 1
            if end == start:
                return
        tail = samples[max(start, end - 2):end]
        if window["maximized"] and any(
                s["window"] == window and s["normalWorkspace"] != samples[0]["normalWorkspace"] for s in tail):
            # Moving a maximized HWND across screens can legitimately rebase
            # the saved workspace. Its visible bounds alone cannot certify it.
            failures.append("inconclusive: saved normal bounds changed, unmaximize to check monitor and size")
        elif len(tail) < 2 or any(s["window"] != window for s in tail):
            failures.append("inconclusive: window did not settle at its original bounds for two samples")
        elif native_border and not guarded:
            failures.append("inconclusive: missing native fullscreen WS_BORDER or aligned client origin")
        elif windowed and not guarded:
            failures.append("inconclusive: missing normal window style or aligned client origin")
        else:
            completed += 1

    for index, sample in enumerate(samples):
        current = sample["window"]
        if (current != window and current["display"] == display and current["bounds"] == outer and
                current["dpi"] == monitor.get("dpi") and current["client"] == size and
                (window["bounds"] != full or not current["maximized"])):
            if start is not None and start < index:
                check_exit(start, index)
            if start != index:
                guarded = False
            # Style and bounds change in separate Win32 messages. Require
            # one matching sample in *each* run, without counting transitions
            # to a different style as separate fullscreen entries.
            style = sample.get("windowStyle")
            # Windowed mode keeps WS_OVERLAPPEDWINDOW. The default winit
            # path retains only WS_BORDER. Neither should be a popup/child.
            expected = 0x00cf0000 if windowed else 0x00800000
            if (type(style) is int and (style & 0xc0cf0000) == expected
                    and not (windowed and current["maximized"])
                    and sample.get("clientOrigin") == full[:2]):
                guarded = True
            start = index + 1
    if start is not None:
        check_exit(start, len(samples))
    if cycles < 1 or completed < cycles:
        failures.append(f"inconclusive: observed {completed} of {cycles} requested fullscreen cycles")
    return list(dict.fromkeys(failures))


def capture(read, seconds, interval_ms):
    """Always preserve timestamps, including unchanged samples and failed reads."""
    start = time.monotonic()
    while True:
        now = time.monotonic()
        stamp = datetime.now(timezone.utc).isoformat(timespec="milliseconds")
        try:
            sample = read()
        except (OSError, RuntimeError) as exc:
            sample = dict(error=str(exc))
        yield dict(utc=stamp, platform=sys.platform, elapsedMs=round((now - start) * 1000, 3),
                   readMs=round((time.monotonic() - now) * 1000, 3), **sample)
        if now - start >= seconds:
            return
        time.sleep(max(0, now + interval_ms / 1000 - time.monotonic()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=20)
    logs = parser.add_mutually_exclusive_group(required=True)
    logs.add_argument("--out", help="capture to a new JSONL file")
    logs.add_argument("--replay", help="check an existing Windows JSONL file offline, with the original --interval-ms")
    parser.add_argument("--interval-ms", type=int, default=50, help="target sampling period")
    parser.add_argument("--cycles", type=int, default=1, help="minimum complete F11 cycles on Windows")
    style = parser.add_mutually_exclusive_group()
    style.add_argument("--native-border", action="store_true",
                       help="also verify the default fullscreen style and client origin")
    style.add_argument("--windowed", action="store_true",
                       help="verify Windowed full screen keeps the normal window style and aligned origin")
    style.add_argument("--windowed-margin", action="store_true",
                       help="also require the offscreen frame pixel and exact monitor-sized client")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--hwnd", type=lambda value: int(value, 0), help="pin a Windows HWND, decimal or hex")
    target.add_argument("--displays-only", action="store_true", help="skip the Windows window check")
    args = parser.parse_args()
    if args.replay is None and (sys.platform not in ("win32", "darwin") or args.seconds < 5):
        parser.error("run on Windows or macOS for at least five seconds")
    windows = args.replay is not None or sys.platform == "win32"
    if args.cycles < 1 or not 5 <= args.interval_ms <= 1000:
        parser.error("use a positive cycle count and a sampling period of 5 to 1000 ms")
    if args.hwnd is not None and args.hwnd <= 0:
        parser.error("use a positive window handle")
    if not windows and (args.hwnd is not None or args.displays_only):
        parser.error("--hwnd and --displays-only are for Windows")
    if args.cycles != 1 and (not windows or args.displays_only):
        parser.error("--cycles requires a Windows window")
    if (args.native_border or args.windowed or args.windowed_margin) and (not windows or args.displays_only):
        parser.error("fullscreen style checks require a Windows window")
    samples = []
    if args.replay is not None:
        if args.hwnd is not None:
            parser.error("--replay uses the HWND recorded in the file")
        with open(args.replay, encoding="utf-8-sig") as log:
            for number, line in enumerate(log, 1):
                try:
                    sample = json.loads(line)
                except json.JSONDecodeError:
                    parser.error(f"invalid JSON at line {number}")
                if not isinstance(sample, dict) or sample.get("platform") != "win32":
                    parser.error(f"expected a Windows sample at line {number}")
                samples.append(sample)
    else:
        if windows and not args.displays_only and args.hwnd is None:
            print("Focus the windowed Hu Remote within 5 s. Toggle F11 twice per cycle.", flush=True)
            time.sleep(5)
        read = windows_reader(0 if args.displays_only else args.hwnd) if windows else mac_reader()
        with open(args.out, "x", encoding="utf-8") as out:
            for sample in capture(read, args.seconds, args.interval_ms):
                print(json.dumps(sample), file=out, flush=True)
                samples.append(sample)
    gap = max(50, args.interval_ms * 3)
    if windows:
        failures = (display_verdict(samples, max_gap_ms=gap) if args.displays_only else
                    verdict(samples, cycles=args.cycles, max_gap_ms=gap,
                            native_border=args.native_border, windowed=args.windowed, margin=args.windowed_margin))
        if failures:
            sys.exit("\n".join(failures))
        scope = "outputs only" if args.displays_only else "outputs and window restore"
        count = len(samples[0]["displays"])
        action = "replayed" if args.replay is not None else "sampled"
        print(f"PASS: {action} Windows {scope} ({count} desktop sources). Mac not assessed.")
        if count < 2:
            print("Only one desktop source captured. Extended dual-screen operation not verified.")
    else:
        failures = _quality(samples, gap)
        if failures:
            first_error = next((s["error"] for s in samples if s.get("error")), None)
            if first_error:
                failures.append(first_error)
            sys.exit("\n".join(failures))
        if any(d["RefreshRate"] <= 0 for s in samples for d in s["displays"].values()):
            print("Some Mac modes have unknown refresh rates. Do not interpret them as 0 Hz.")
        print("Mac trace only. Compare display IDs, mode pixels and logical dimensions.")


if __name__ == "__main__":
    main()
