"""Encrypted HP startup failures with no LAN, real accounts or UDP relay.

Run python -B android/tests/native_startup.py --disposable-emulator emulator-5588
after installing both native QA APKs. All servers bind ephemeral loopback ports.
"""

import argparse
import json
import selectors
import socket
import struct
import threading
import time
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

if __package__:
    from . import display_fixture as displays
    from . import mac_fixture as mac
    from .tablet import Tablet
else:
    import display_fixture as displays
    import mac_fixture as mac
    from tablet import Tablet


# Guest ports are reversed only on a verified offline emulator. No fixture
# accepts a host, path, credential or codec supplied by the peer.
CASES = {
    15913: "hevc-timeout",
    15914: "auto-pending",
    15915: "h264-denied",
    15916: "hevc-denied",
    15917: "auto-in-place",
    15918: "h264-reconnect",
}
TWO = {"hevc-timeout", "h264-reconnect"}
PENDING = {"auto-pending", "h264-denied"}
CONSOLE = {"h264-denied", "hevc-denied", "auto-in-place"}


def console():
    w, h = mac.SIZE
    header = struct.pack(">5HIIH", 5, w, h, w, h, 1, 4, 1)
    info = header + struct.pack(">ddI8hI", 1, 1, 1, 0, 0, h, w, 0, 0, h, w, 1) + mac.PIXEL_FORMAT
    return struct.pack(">HHHHiH", 0, 0, 0, 0, 1105, len(info)) + info


class Silent(mac.Session):
    high_performance = True

    def __init__(self, peer, key, case):
        super().__init__(peer, key, lambda: None)
        self.case = case
        self.preselected = case in PENDING
        self.started = None
        self.resume = None

    def login(self):
        super().login()
        if self.preselected:
            mac.check(self.stats.get("encryptedVirtual") == 1, "virtual-before-tunnel")
            mac.check(self.stats.get("control") == 0, "unconfirmed-control")

    def frame(self):
        if self.started is not None:
            return
        self.started = time.monotonic()
        mac.check(self.stats["virtual"] and self.stats.get("virtualRequest"), "virtual-required")
        if not self.stats.get("hpEncodings"):
            # A new, separately authorized ordinary virtual desktop.
            mac.check(self.case == "h264-reconnect" and not self.preselected, "unexpected-ordinary")
            return super().frame()
        if self.case == "h264-reconnect":
            time.sleep(0.5)
            self.client.shutdown(socket.SHUT_RDWR)
            return
        # The ordinary desktop is available to a buggy receiver even before
        # the HP decision. A hostile/unconfirmed raster must stay invisible.
        parts = [mac.raw(0, 0, 2, 2, mac.COLORS[0], self.pixel_format)]
        if self.case in CONSOLE:
            parts.insert(0, console())
        self.send(mac.update(*parts))

    def dispatch(self, message):
        tag = message[0]
        if tag == 2:
            codes = {v for (v,) in struct.iter_unpack(">i", message[4:])}
            if 1010 not in codes and 1110 not in codes and self.resume is None:
                self.resume = self.millis()
                mac.check(self.case == "auto-in-place", "unexpected-encoding-change")
                super().frame()
        elif tag in (4, 5, 11, 23, 28, 29, 31, 34, 255):
            raise mac.ProtocolError("unexpected-client-action")
        elif tag == 10 and self.preselected:
            mac.check(message[3] == 0, "unconfirmed-control")

    def millis(self):
        return round((time.monotonic() - self.started) * 1000) if self.started is not None else -1

    def record(self, gap):
        return {
            "encrypted": self.stats["encrypted"],
            "grant": not self.preselected and self.stats["virtual"],
            "highPerformance": self.stats.get("hpEncodings", False),
            "error": "error" in self.stats,
            "durationMs": self.millis(),
            "redialGapMs": gap,
            "switchMs": self.resume,
        }


class Monitors(mac.Session):
    """The client advances each step by selecting a real menu row.

    A full-screen color code marks each acknowledged state. An unexpected
    selection fails the test even if the Android menu looked correct.
    """

    sequence = (31, 50, 150, 142, 231, None)

    def __init__(self, peer, key):
        super().__init__(peer, key, lambda: None)
        self.selections = []

    def frame(self):
        mac.check(not self.stats["virtual"], "unexpected-virtual")
        self.send(displays.layout() + displays.legacy())
        self.paint(0)

    def paint(self, index):
        color = (25 + 50 * index, 100, 230 - 45 * index)
        self.send(mac.update(mac.raw(0, 0, *mac.SIZE, color, self.pixel_format)))

    def dispatch(self, message):
        if message[0] != 13:
            return
        selected = displays.selected(message)
        index = len(self.selections)
        mac.check(index < len(self.sequence) and selected == self.sequence[index], "stale-display")
        self.selections.append(selected)
        if index == 0:
            self.paint(1)
        elif index == 1:
            self.send(displays.layout(1, current=50, standalone=True))
        elif index == 2:
            self.paint(2)
        elif index == 3:
            self.send(displays.layout(2, current=142) + displays.legacy())
        elif index == 4:
            self.paint(3)
        else:
            self.send(displays.layout(3))
            self.paint(4)

    def record(self, _gap):
        return {
            "encrypted": self.stats["encrypted"],
            "error": "error" in self.stats,
            "selections": self.selections,
        }


class AndroidMonitors(Monitors):
    """Only the fixed synthetic sample is allowed, on the first confirmed screen."""
    SYMBOLS = (65, 0xE9, 0x100754C, 0x101F600, 0xFF0D, 0xFF09) + (46,) * 50
    EDGES = len(SYMBOLS) * 2
    typed = 0

    def dispatch(self, message):
        if message[0] in (4, 255):
            mac.check(self.selections == [31] and self.typed < self.EDGES, "typing-target")
            key = self.SYMBOLS[self.typed // 2]
            expected = bytes((4, 1 - self.typed % 2, 0, 0)) + mac.u32(key)
            mac.check(message == expected, "typing-order")
            self.typed += 1
            return
        if message[0] == 13 and self.selections:
            mac.check(self.typed == self.EDGES, "typing-incomplete")
        super().dispatch(message)

    def record(self, gap):
        return dict(super().record(gap), confirmedEdges=self.typed)


def failures(samples):
    problems = []
    for case in CASES.values():
        rows = samples.get(case, [])
        if len(rows) != (2 if case in TWO else 1):
            problems.append(case + "/count")
            continue
        for i, row in enumerate(rows):
            ordinary = i == 1 and case == "h264-reconnect"
            if (
                not row["encrypted"]
                or row["error"]
                or row["grant"] != (case not in PENDING)
                or row["highPerformance"] == ordinary
            ):
                problems.append(case + "/route")
            # Inter-socket gap is measured on the peer after receiving EOF.
            # Device timer assertions independently check the complete wait.
            if i and (row["redialGapMs"] is None or row["redialGapMs"] < 5900):
                problems.append(case + "/redial")
            if case == "auto-in-place":
                if row["switchMs"] is None or not 4900 <= row["switchMs"] < 8000:
                    problems.append(case + "/switch")
            elif row["switchMs"] is not None:
                problems.append(case + "/fallback")
            if case != "h264-reconnect":
                deadline = 5000 if case in CONSOLE else 10000
                if not deadline - 100 <= row["durationMs"] < deadline + 4000:
                    problems.append(case + "/timeout")
    if "monitors" in samples:
        rows = samples["monitors"]
        if (
            len(rows) != 1
            or rows[0]["error"]
            or not rows[0]["encrypted"]
            or rows[0]["selections"] != list(Monitors.sequence)
        ):
            problems.append("monitors/selection")
        if len(rows) == 1 and rows[0].get("confirmedEdges") != AndroidMonitors.EDGES:
            problems.append("monitors/typing")
    return problems


@contextmanager
def fixture(tablet, report=None):
    """One serial server for HP startup and monitor selection. No reusable trust material."""
    if not tablet.native:
        raise ValueError("These cases require the isolated native emulator APK")
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    routes = {**CASES, 15919: "monitors"}
    samples = {case: [] for case in routes.values()}
    finished = {}
    stopped = threading.Event()
    active = []  # at most one client, shutdown interrupts a stalled login
    lock = threading.Lock()
    with ExitStack() as stack:
        selector = stack.enter_context(selectors.DefaultSelector())
        for guest, case in routes.items():
            sock = stack.enter_context(socket.socket())
            sock.bind(("127.0.0.1", 0))
            sock.listen(2)
            tablet.map(stack, guest, sock.getsockname()[1])
            selector.register(sock, selectors.EVENT_READ, case)

        def listen():
            while not stopped.is_set():
                for entry, _ in selector.select(0.1):
                    case = entry.data
                    try:
                        with entry.fileobj.accept()[0] as peer:
                            with lock:
                                if stopped.is_set():
                                    return
                                active.append(peer)
                            now = time.monotonic()
                            gap = round((now - finished[case]) * 1000) if case in finished else None
                            peer.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                            session = AndroidMonitors(peer, key) if case == "monitors" else Silent(peer, key, case)
                            session.run()
                            samples[case].append(session.record(gap))
                            finished[case] = time.monotonic()
                    finally:
                        with lock:
                            active.clear()

        server = threading.Thread(target=listen, name="hu-startup", daemon=True)
        server.start()
        completed = False
        try:
            yield
            completed = True
        finally:
            stopped.set()
            server.join(0.25)
            with lock:
                for peer in active:
                    with suppress(OSError):
                        peer.shutdown(socket.SHUT_RDWR)
            server.join(3)
            problems = failures(samples)
            if server.is_alive() or active:
                problems.append("server/shutdown")
            if report:
                report.parent.mkdir(parents=True, exist_ok=True)
                data = {
                    "completed": completed,
                    "emulator": True,
                    "passed": completed and not problems,
                    "samples": samples,
                    "failures": problems,
                }
                report.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
            if completed and problems:
                raise RuntimeError("Startup checks failed " + ", ".join(problems))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    tablet = Tablet(args.disposable_emulator, native=True)
    with fixture(tablet, args.report):
        tablet.test(
            [
                "-e",
                "huStartupFixture",
                "true",
                "-e",
                "huMacFixture",
                "true",
                "-e",
                "class",
                ("top.qyvega.hu.NativeStartupAndroidTest,"
                "top.qyvega.hu.NativeDesktopAndroidTest#encryptedMonitorSelectionFollowsLayoutAndRejectsStaleRows"),
            ],
            len(CASES) + 1,
            timeout=120,
        )


if __name__ == "__main__":
    main()
