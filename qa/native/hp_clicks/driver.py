"""Post paired button messages only to our private desktop and child job."""

import ctypes
import threading
import time

import pywintypes
import win32con as con
import win32gui as gui
import win32job as job
import win32process as process


class Clicks:
    def __init__(self, count, build, hz, *, first=False):
        self.count = count
        self.first = first
        self.reference = build in ("reference", "release")
        self.hz = hz
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.thread = None
        self.mask = 0
        self.target_class = None
        self.data = {
            k: [] for k in ("posted_ns", "down_ns", "up_ns", "latch_ns", "markers", "errors")
        }

    def latch(self):
        with self.lock:
            marker = len(self.data["down_ns"])
            self.data["latch_ns"].append(time.perf_counter_ns())
            self.data["markers"].append(marker)
        return marker

    def pointer(self, message):
        with self.lock:
            mask = message[1]
            if mask == self.mask:
                return
            if mask > 1:
                self.data["errors"].append("unexpected button")
                return
            self.mask = mask
            self.data["down_ns" if mask else "up_ns"].append(time.perf_counter_ns())

    def observe(self, desktop, group, pid, signals):
        if self.thread is not None:
            return
        if self.first:
            if "picture_ns" not in self.data:
                return
        elif len(self.data["markers"]) < self.hz:
            return
        handles = [int(s[7:]) for s in signals if s.startswith("WINDOW:")]
        if len(handles) != 1 or "AUTHENTICATED" not in signals:
            return
        self.thread = threading.Thread(
            target=self.drive, args=(desktop, group, pid, handles[0]), daemon=True
        )
        self.thread.start()

    def finish(self):
        self.stop.set()
        if self.thread is not None:
            self.thread.join(timeout=2)
            if self.thread.is_alive():
                self.data["errors"].append("driver did not exit")
        self.data.update(expected=self.count, target_class=self.target_class)
        return self.data

    def drive(self, desktop, group, pid, hwnd):
        try:
            desktop.SetThreadDesktop()
            # Scope DPI to this thread. Do not switch desktops, set the active
            # window, move the system cursor or call a global input API.
            dpi = ctypes.windll.user32.SetThreadDpiAwarenessContext
            dpi.argtypes = [ctypes.c_void_p]
            dpi.restype = ctypes.c_void_p
            if not dpi(-4):
                raise OSError("thread DPI")
            target = select_window(group, pid, hwnd, self.reference)
            self.target_class = gui.GetClassName(target)
            for i in range(self.count):
                # Stagger relative to 60 and 120 Hz; allow down/up to coalesce
                # in the same UI frame, as a real short click can.
                if self.first:
                    delay = max(0, (self.data["picture_ns"] - time.perf_counter_ns()) / 1e9 + 0.12)
                else:
                    delay = 0.078 + ((i * 7) % 17) * 0.001
                if self.stop.wait(delay):
                    return
                self.post(group, pid, hwnd, target, i)
        except (OSError, ValueError, pywintypes.error) as exc:
            self.data["errors"].append(type(exc).__name__)

    def post(self, group, pid, hwnd, target, i):
        validate(group, pid, hwnd, target)
        _, _, width, height = gui.GetClientRect(target)
        if min(width, height) < 300 or max(width, height) > 32000:
            raise ValueError("unexpected window bounds")
        if i == 0 and not self.reference:
            # winit gates egui pointer processing on active + focused flags.
            # Deliver notifications once, without activating the desktop.
            gui.PostMessage(target, con.WM_NCACTIVATE, 1, -1)
            gui.PostMessage(target, con.WM_SETFOCUS, 0, 0)
            self.data["focus_notifications"] = True
        # Both builds get the same alternating pixels to avoid duplicate
        # moves being coalesced on the inactive desktop.
        pos = (height // 2) << 16 | (width // 2 + (i % 2))
        gui.PostMessage(target, con.WM_MOUSEMOVE, 0, pos)
        self.data["posted_ns"].append(time.perf_counter_ns())
        gui.PostMessage(target, con.WM_LBUTTONDOWN, con.MK_LBUTTON, pos)
        gui.PostMessage(target, con.WM_LBUTTONUP, 0, pos)


def validate(group, pid, root, hwnd):
    pids = job.QueryInformationJobObject(group, job.JobObjectBasicProcessIdList)
    if (
        not gui.IsWindow(root)
        or process.GetWindowThreadProcessId(root)[1] != pid
        or pid not in pids
        or (hwnd != root and not gui.IsChild(root, hwnd))
        or process.GetWindowThreadProcessId(hwnd)[1] not in pids
        or not gui.IsWindowVisible(hwnd)
    ):
        raise ValueError("unverified test window")


def select_window(group, pid, root, reference):
    validate(group, pid, root, root)
    if not reference:
        return root
    children = []

    def visit(hwnd, _):
        if gui.GetClassName(hwnd) == "Chrome_RenderWidgetHostHWND" and gui.IsWindowVisible(hwnd):
            children.append(hwnd)
        return True

    gui.EnumChildWindows(root, visit, None)
    if len(children) != 1:
        raise ValueError("ambiguous WebView test window")
    validate(group, pid, root, children[0])
    return children[0]
