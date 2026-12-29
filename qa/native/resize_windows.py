"""Exercise HP window following against a loopback-only resize peer.

Use the same saved window, drag, pending keyboard and pointer events for
the v0.3.6 Windows binary and a native build. No OS input injection,
desktop activation, remote addresses or real accounts are accepted.
"""

import argparse
import ctypes
import hashlib
import json
import os
import socket
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from pathlib import Path

import pywintypes
import resize_clock
import win32api
import win32con as con
import win32gui as gui
from cryptography.hazmat.primitives.asymmetric import rsa
from hp_clicks.driver import select_window, validate
from lan import ROOT
from process_tree import run
from windows_ab import BASELINE, write

sys.path.insert(0, str(ROOT / "android/tests"))
import hp_fixture as hp
import resize_fixture as rx

# 1536 x 864 maps exactly to 1024 x 576 CSS pixels at the local 150% DPI.
# Keep 1280 x 720 as the default stress case for fractional layout.
TARGETS = {"720p": rx.TARGET, "864p": (1536, 864)}
RATES = (60, 120)
STEPS = (22, 18)


class Peer(rx.ResizePeer):
    def dispatch(self, message):
        if message[0] == 29:
            # Preserve even a rejected size without saving arbitrary wire bytes.
            self.stats.setdefault("requestModes", []).append(rx.request_size(message))
        super().dispatch(message)

    def virtual_request(self, message):
        self.stats.setdefault("launchModes", []).append(rx.request_size(message))


KEY_GROUPS = ("testDown", "testUp", "modifierDown", "modifierUp", "otherDown", "otherUp")


class TimedPeer(Peer):
    """Observe only existing sends and rejected events, with no extra reads or waits."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.answers = []
        self.next_answer = False
        self.extra_keys = dict.fromkeys(KEY_GROUPS, 0)

    def key_event(self, message):
        prior = self.stats["otherKeys"]
        super().key_event(message)
        if self.stats["otherKeys"] == prior:
            return
        # This private desktop emits only F8. Keep anonymous counters for
        # unexpected edges without storing key values, text or timings.
        symbol = hp.number(message[4:8])
        down = message[1] if message[0] == 4 else message[3]
        group = "test" if symbol == rx.F8 else "modifier" if 0xFFE1 <= symbol <= 0xFFEE else "other"
        self.extra_keys[group + ("Down" if down else "Up")] += 1

    def before_answer(self):
        super().before_answer()
        self.next_answer = True

    def send(self, data):
        if not self.next_answer:
            return super().send(data)
        self.next_answer = False
        stats = self.stats
        valid = (
            stats["audioFeedback"] + stats["queuedAudioFeedback"],
            stats["videoFeedback"] + stats["queuedVideoFeedback"],
        )
        start = resize_clock.counter()
        super().send(data)
        end = resize_clock.counter()
        self.answers.append(resize_clock.Answer(start, end, valid))

    def rejected_feedback(self, channel, packet, before_media):
        observed = resize_clock.counter()
        prior = self.stats["rejectedPriorFeedback"]
        super().rejected_feedback(channel, packet, before_media)
        if self.stats["rejectedPriorFeedback"] > prior:
            self.answers[-1].rejected(channel, observed)


@contextmanager
def dpi_context():
    set_thread = ctypes.windll.user32.SetThreadDpiAwarenessContext
    set_thread.argtypes = [ctypes.c_void_p]
    set_thread.restype = ctypes.c_void_p
    before = set_thread(-4)
    if not before:
        raise OSError("thread DPI")
    try:
        yield
    finally:
        set_thread(before)


def caption(dpi):
    return (38 * dpi + 48) // 96


def stage(directory, port):
    """Create a throwaway saved layout in the child's LOCALAPPDATA."""
    with dpi_context():
        monitor = win32api.GetMonitorInfo(win32api.MonitorFromPoint((0, 0), 1))
        dpi = ctypes.windll.user32.GetDpiForSystem()
    if not 48 <= dpi <= 960:
        raise RuntimeError("invalid system DPI")
    width, height = rx.INITIAL
    client = [width, height + caption(dpi)]
    work = monitor["Work"]
    bounds = monitor["Monitor"]
    area = [work[2] - work[0], work[3] - work[1]]
    if any(w < n + 12 for w, n in zip(area, client)):
        raise RuntimeError("the 1080p test window does not fit on the primary display")
    layout = {
        "client": client,
        "maximized": False,
        "dpi": dpi,
        "display": monitor["Device"],
        "offset": [12, 12],
        "work": area,
        "desktop": [bounds[2] - bounds[0], bounds[3] - bounds[1]],
    }
    digest = hashlib.sha256(f"127.0.0.1\0{port}".encode()).hexdigest()
    folder = Path(directory) / "PerchDesk/window-sizes"
    folder.mkdir(parents=True)
    write(folder / f"{digest}.json", layout)
    return client, dpi


def event_point(x, y):
    return (y & 0xFFFF) << 16 | (x & 0xFFFF)


class Driver:
    def __init__(self, fixture, legacy, client, dpi):
        self.fixture, self.legacy = fixture, legacy
        self.client = tuple(client)
        self.dpi = dpi
        self.done = threading.Event()
        self.stop = threading.Event()
        self.thread = None
        self.errors = []
        self.bounds = []
        self.phase = "login"

    def observe(self, desktop, group, pid, signals):
        if self.thread is not None or "AUTHENTICATED" not in signals:
            return
        handles = [int(s[7:]) for s in signals if s.startswith("WINDOW:")]
        if len(handles) != 1 or self.fixture.peer is None:
            return
        self.thread = threading.Thread(
            target=self.drive, args=(desktop, group, pid, handles[0]), daemon=True
        )
        self.thread.start()

    def finish(self):
        self.stop.set()
        if self.thread:
            self.thread.join(2)
            if self.thread.is_alive():
                self.errors.append("driver timeout")

    def until(self, phase, condition, limit=5):
        self.phase = phase
        deadline = time.monotonic() + limit
        while not condition():
            if self.stop.wait(0.01) or self.fixture.ended.is_set() or time.monotonic() >= deadline:
                raise TimeoutError(phase)

    def wait(self, duration):
        if self.stop.wait(duration) or self.fixture.ended.is_set():
            raise TimeoutError(self.phase)

    def drive(self, desktop, group, pid, root):
        try:
            desktop.SetThreadDesktop()
            with dpi_context():
                self.sequence(group, pid, root)
        except (ValueError, RuntimeError, OSError, pywintypes.error) as exc:
            self.errors.append(f"{self.phase}/{type(exc).__name__}")
        finally:
            self.done.set()

    def sequence(self, group, pid, root):
        peer = self.fixture.peer
        s = peer.stats
        self.until("initial-picture", lambda: s["frames"] >= 90)
        target = select_window(group, pid, root, self.legacy)
        get_dpi = ctypes.windll.user32.GetDpiForWindow
        get_dpi.argtypes = [ctypes.c_void_p]
        if get_dpi(root) != self.dpi:
            raise ValueError("DPI mismatch")

        def check():
            validate(group, pid, root, target)

        def post(event, flags, pos):
            check()
            gui.PostMessage(target, event, flags, pos)

        def client():
            check()
            return tuple(gui.GetClientRect(root)[2:])

        def center(width, height, dx=0):
            check()
            x, y = gui.ClientToScreen(root, (width // 2 + dx, caption(self.dpi) + height // 2))
            return event_point(*gui.ScreenToClient(target, (x, y)))

        def resize(width, height):
            size = width, height + caption(self.dpi)
            current = client()
            left, top, right, bottom = gui.GetWindowRect(root)
            gui.SetWindowPos(
                root,
                0,
                0,
                0,
                size[0] + right - left - current[0],
                size[1] + bottom - top - current[1],
                con.SWP_NOACTIVATE | con.SWP_NOMOVE | con.SWP_NOZORDER | 0x4000,  # ASYNCWINDOWPOS
            )
            self.until("window-size", lambda: client() == size)
            self.bounds.append(client())

        self.bounds.append(client())
        if self.bounds[0] != self.client:
            raise ValueError("saved layout not restored")
        if not self.legacy:
            # winit processes pointer and key events only when its window
            # has received both notifications. Do not activate the desktop.
            post(con.WM_NCACTIVATE, 1, -1)
            post(con.WM_SETFOCUS, 0, 0)

        old = center(*rx.INITIAL)
        post(con.WM_MOUSEMOVE, 0, old)
        post(con.WM_LBUTTONDOWN, con.MK_LBUTTON, old)
        self.until("drag-start", lambda: s["dragDown"] == 1)
        width, height = self.fixture.target
        resize(width, height)
        self.wait(0.42)
        point = center(width, height)
        post(con.WM_LBUTTONUP, 0, point)
        self.until("first-reoffer", peer.pending.is_set)

        # Negatives come before F8, the only event that releases the peer's
        # unchanged answer. Keep a button down until that stream is running.
        dx = 5 if self.fixture.motion else 0
        drag = center(width, height, dx)
        post(con.WM_MOUSEMOVE, 0, drag)
        post(con.WM_LBUTTONDOWN, con.MK_LBUTTON, drag)
        wheel = gui.ClientToScreen(root, (width // 2 + dx, height // 2 + caption(self.dpi)))
        post(con.WM_MOUSEWHEEL, 120 << 16 | con.MK_LBUTTON, event_point(*wheel))
        self.wait(0.1)
        key = (win32api.MapVirtualKey(con.VK_F8, 0) << 16) | 1
        post(con.WM_KEYDOWN, con.VK_F8, key)
        self.wait(0.04)
        post(con.WM_KEYUP, con.VK_F8, key | 0xC0000000)
        self.until(
            "unchanged-picture",
            lambda: (
                s["f8WhilePending"] and s["offers"] == 2 and s["frames"] >= s["initialFrames"] + 24
            ),
        )
        if self.fixture.motion:
            # Same buttons and timing, but also exercise movement during the
            # blocked chord. The post-resize click always stays at the center.
            point = center(width, height, 9)
            post(con.WM_MOUSEMOVE, con.MK_LBUTTON, point)
        post(con.WM_RBUTTONDOWN, con.MK_LBUTTON | con.MK_RBUTTON, point)
        post(con.WM_LBUTTONUP, con.MK_RBUTTON, point)
        post(con.WM_RBUTTONUP, 0, point)
        self.until("second-reoffer", peer.resized.is_set)
        before = s["frames"]
        self.until("resized-picture", lambda: s["frames"] >= before + 90)
        self.phase = "center-click"
        point = center(width, height)
        post(con.WM_MOUSEMOVE, 0, point)
        post(con.WM_LBUTTONDOWN, con.MK_LBUTTON, point)
        post(con.WM_LBUTTONUP, 0, point)
        self.until("click-release", peer.clicked.is_set)
        # Both changes are below the 24-device-pixel threshold. Only
        # 18 maps to an even number of CSS pixels at 150% scaling.
        resize(width + self.fixture.step, height)
        self.wait(0.65)
        self.phase = "complete"


class Fixture:
    def __init__(
        self, *, drain_before_answer=False, target="720p", hz=60, motion=False, step=22, trace=False
    ):
        self.peer_class = TimedPeer if trace else Peer
        self.drain_before_answer = drain_before_answer
        self.target = TARGETS[target]
        self.hz = hz
        self.motion = motion
        self.step = step
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.media = rx.streams(self.target)
        self.peer = None
        self.ended = threading.Event()
        self.stop = threading.Event()
        self.errors = []

    @contextmanager
    def listen(self):
        with hp.listen(0) as listener:
            listener.settimeout(0.2)
            worker = threading.Thread(target=self.serve, args=(listener,), daemon=True)
            worker.start()
            try:
                yield listener.getsockname()[1]
            finally:
                self.stop.set()
                worker.join(6)
                if worker.is_alive():
                    self.errors.append("peer cleanup")

    def serve(self, listener):
        try:
            while not self.stop.is_set():
                try:
                    client, _ = listener.accept()
                except TimeoutError:
                    continue
                with client:
                    client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    link = hp.Link(None)
                    try:
                        self.peer = self.peer_class(
                            client,
                            self.key,
                            lambda: None,
                            link,
                            self.media,
                            require_drag=True,
                            require_click=True,
                            drain_before_answer=self.drain_before_answer,
                            target=self.target,
                            video_hz=self.hz,
                        )
                        self.peer.run()
                    finally:
                        link.close()
                    return
        except (hp.ProtocolError, OSError, ValueError, RuntimeError, EOFError) as exc:
            self.errors.append(type(exc).__name__)
        finally:
            self.ended.set()


def verify(row):
    errors = list(row["errors"])
    peer, driver, process = row["peer"], row["driver"], row["process"]
    errors.extend(rx.failures(peer))
    if "diagnosticKeys" in row:
        counts = row["diagnosticKeys"]
        if (
            not isinstance(counts, dict)
            or set(counts) != set(KEY_GROUPS)
            or any(type(x) is not int or x < 0 for x in counts.values())
            or sum(counts.values()) != peer.get("otherKeys")
        ):
            errors.append("keyboard evidence")
    if any(
        peer.get(key, 0) != 0
        for key in (
            "rejectedPriorFeedback",
            "rejectedPriorBeforeMedia",
            "rejectedVideoFeedback",
            "rejectedAudioFeedback",
            "rejectedBeforeRestartMedia",
        )
    ):
        errors.append("feedback")
    if type(peer.get("drainBeforeAnswer")) is not bool:
        errors.append("queue evidence")
    if peer.get("drainBeforeAnswer") is True:
        for key in ("queuedAudioFeedback", "queuedVideoFeedback", "rejectedBeforeAnswer"):
            if type(peer.get(key)) is not int or peer[key] < 0:
                errors.append("queue evidence")
    elif any(peer.get(key, 0) for key in ("queuedAudioFeedback", "queuedVideoFeedback")):
        errors.append("queue evidence")
    if row["launchModes"] != [list(rx.INITIAL)]:
        errors.append("launch mode")
    if driver["phase"] != "complete":
        errors.append("window sequence")
    margin = caption(row["dpi"])
    target = TARGETS.get(row["target"])
    if target is None:
        errors.append("unknown target")
        target = rx.TARGET
    w, h = target
    if row.get("requestModes") != [list(target), list(target)]:
        errors.append("requested size")
    if (
        type(row.get("motion")) is not bool
        or type(row.get("videoHz")) is not int
        or row.get("videoHz") not in RATES
    ):
        errors.append("incomplete driver metadata")
    if peer.get("unchangedFrames", 0) < 24 or peer.get("finalFrames", 0) < 90:
        errors.append("short video phase")
    step = row.get("step")
    if type(step) is not int or step not in STEPS:
        errors.append("incomplete driver metadata")
        step = 22
    if driver["bounds"] != [[x, y + margin] for x, y in (rx.INITIAL, target, (w + step, h))]:
        errors.append("window bounds")
    if peer.get("requireDrag") is not True or peer.get("requireClick") is not True:
        errors.append("disabled interaction")
    if peer.get("centerClick") is not True:
        errors.append("center coordinates")
    if row["exchange"] is not False:
        errors.append("exchange")
    legacy = row["build"] == "release"
    if legacy != (row["sha256"] == BASELINE):
        errors.append("baseline identity")
    if process.get("web") is not legacy:
        errors.append("runtime")
    if not process.get("requested") or any(
        process[k] for k in ("code", "timed_out", "children_left", "worker_failed", "forced")
    ):
        errors.append("shutdown")
    if any(process["events"].count(k) != 1 for k in ("LOGIN", "AUTHENTICATED", "WINDOW")):
        errors.append("login")
    return sorted(set(errors))


def execute(
    exe,
    sha,
    build,
    out,
    *,
    drain_before_answer=False,
    target="720p",
    hz=60,
    motion=False,
    step=22,
    trace=False,
):
    if trace and build != "native":
        raise ValueError("native QA client required")
    fixture = Fixture(
        trace=trace,
        drain_before_answer=drain_before_answer,
        target=target,
        hz=hz,
        motion=motion,
        step=step,
    )
    with tempfile.TemporaryDirectory() as directory, fixture.listen() as port:
        client, dpi = stage(directory, port)
        driver = Driver(fixture, build == "release", client, dpi)
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.upper().startswith(("HU_QA_", "PERCHDESK_QA_"))
        }
        env.update(LOCALAPPDATA=directory, PERCHDESK_LANGUAGE="zh-CN")
        if trace:
            env["HU_QA_RESIZE_CLOCK"] = "1"
        if build == "release":
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = "--mute-audio"
        argv = [
            str(exe),
            "--studio",
            "--login-report",
            "1",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--session",
            "highperf",
            "--density",
            "physical",
            "--native-gpu",
            "1",
            "--codec",
            "h264",
            "--credentials-stdin",
            "1",
            "--autostart",
            "1",
            "--reconnect",
            "0",
            "--clipboard",
            "0",
            "--clipboard-to-mac",
            "0",
            "--clipboard-to-windows",
            "0",
            "--view-only",
            "0",
        ]
        cred = json.dumps({"username": "fixture", "password": "fixture-pass"}).encode()

        def finished(events, _elapsed):
            return (
                driver.done.is_set()
                or fixture.ended.is_set()
                or any(name == "MANUAL" for name, _ in events)
            )

        result, rows = run(
            argv,
            env,
            cred,
            30,
            Path(directory) / "process.log",
            finished,
            sample_ms=200,
            private_driver=driver,
        )
        if trace:
            log = (Path(directory) / "process.log").read_bytes()
            try:
                timing = resize_clock.summarize(
                    log,
                    getattr(fixture.peer, "answers", []),
                    fixture.peer.stats if fixture.peer else {},
                    resize_clock.counter("QueryPerformanceFrequency"),
                )
            except (KeyError, ValueError) as exc:
                timing = []
                fixture.errors.append("clock/" + str(exc))

    stats = fixture.peer.stats if fixture.peer else {}
    observed = [r["web_runtime"] for r in rows if "web_runtime" in r]
    process = {
        k: result[k]
        for k in (
            "code",
            "timed_out",
            "requested",
            "children_left",
            "worker_failed",
            "forced",
        )
    }
    process.update(
        events=[s for s, _ in result["events"]],
        web=any(observed) if observed else None,
    )
    row = {
        "build": build,
        "sha256": sha,
        "dpi": dpi,
        "peer": rx.result(stats),
        "process": process,
        "driver": {"phase": driver.phase, "bounds": [list(b) for b in driver.bounds]},
        "launchModes": [list(m) for m in stats.get("launchModes", [])],
        "requestModes": [list(m) for m in stats.get("requestModes", [])],
        "target": target,
        "motion": motion,
        "step": step,
        "videoHz": stats.get("videoHz"),
        "errors": driver.errors + fixture.errors,
        "exchange": any(
            stats.get(k) for k in ("uploads", "downloads", "imageFromMac", "imageToMac")
        ),
    }
    if trace:
        row["diagnosticClock"] = timing
        row["diagnosticKeys"] = fixture.peer.extra_keys if fixture.peer else {}
    row["failures"] = verify(row)
    write(out / "resize.json", row)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", choices=("release", "native"), required=True)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--drain-before-answer",
        action="store_true",
        help="Check already queued feedback under the current answer before replacing it. "
        "Packets received after the new answer remain subject to the original strict checks.",
    )
    parser.add_argument("--target", choices=TARGETS, default="720p")
    parser.add_argument("--hz", type=int, choices=RATES, default=60)
    parser.add_argument(
        "--step",
        type=int,
        choices=STEPS,
        default=22,
        help="Last width change in physical pixels. Keep 22 for stress, add 18 for exact 150%% scaling.",
    )
    parser.add_argument(
        "--motion",
        action="store_true",
        help="Move across the pending button chord, and return to the center after resize.",
    )
    parser.add_argument(
        "--trace-handover",
        action="store_true",
        help="Separate diagnostic only. Compare the native QA feedback socket and peer clock.",
    )
    args = parser.parse_args()
    if args.trace_handover and args.build != "native":
        parser.error("handover diagnostics require the native QA build")
    exe = args.exe.resolve(strict=True)
    sha = hashlib.sha256(exe.read_bytes()).hexdigest()
    if (sha == BASELINE) != (args.build == "release"):
        parser.error("wrong build identity")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    row = execute(
        exe,
        sha,
        args.build,
        out,
        drain_before_answer=args.drain_before_answer,
        target=args.target,
        hz=args.hz,
        motion=args.motion,
        step=args.step,
        trace=args.trace_handover,
    )
    print(json.dumps(row))
    return int(bool(row["failures"]))


if __name__ == "__main__":
    raise SystemExit(main())
