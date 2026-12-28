"""Verify window-following HP resize and input on a disposable offline AVD.

Use media-fixtures.py and media-fixtures.py --resize first. The QA app
connects only to the two device loopback ports mapped for this interaction.
"""

import argparse
import json
import select
import socket
import threading
import time
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path

if __package__:
    from . import hp_fixture as hp, resize_fixture as resize, tablet
else:
    import hp_fixture as hp
    import resize_fixture as resize
    import tablet

TEST = "top.qyvega.hu.NativeResizeAndroidTest"


class WindowPeer(resize.ResizePeer):
    def virtual_request(self, message):
        width, height = resize.request_size(message)
        hp.check("viewportWidth" not in self.stats, "duplicate-initial-display")
        self.stats.update(viewportWidth=width, viewportHeight=height)

    def sample(self):
        return dict(resize.result(self.stats), viewportWidth=self.stats.get("viewportWidth", 0),
                    viewportHeight=self.stats.get("viewportHeight", 0))


class TimedPeer(WindowPeer):
    """Optional same-clock diagnostics, with no new socket reads or waits.

    Offsets describe the host's dispatch of feedback after its RFB answer.
    They cannot time the Android UDP send or the arrival at the bridge.
    """
    _next_answer = False
    _last_answer = None

    def before_answer(self):
        super().before_answer()
        self._next_answer = True

    def send(self, data):
        if not self._next_answer:
            return super().send(data)
        self._next_answer = False
        begin = time.monotonic_ns()
        super().send(data)
        self._last_answer = time.monotonic_ns()
        self.stats.setdefault("handover", []).append({
            "offer": self.stats["offers"],
            "sendUs": (self._last_answer - begin) // 1000,
            "rejectedOld": 0,
        })

    def rejected_feedback(self, channel, packet, before_media):
        observed = time.monotonic_ns()
        prior = self.stats["rejectedPriorFeedback"]
        super().rejected_feedback(channel, packet, before_media)
        if self._last_answer is not None and self.stats["rejectedPriorFeedback"] > prior:
            point = self.stats["handover"][-1]
            delta = (observed - self._last_answer) // 1000
            point["rejectedOld"] += 1
            point.setdefault("firstObservedUs", delta)
            point["lastObservedUs"] = delta

    def diagnostic(self):
        labels = {"resize-order", "resize-geometry", "resize-during-drag", "unexpected-reoffer",
                  "resize-record", "resize-scale", "media-state", "media-worker-timeout"}
        problem = self.stats.get("error")
        return dict(handover=self.stats.get("handover", []),
                    reason=problem if problem in labels else "other" if problem else None)


class ClockPeer(TimedPeer):
    """Charge every accepted or late feedback packet to one previous epoch."""
    def before_answer(self):
        super().before_answer()
        # Feed workers are stopped here. Include the separate, fully checked
        # pre-answer drain. Its counters are not included in normal feedback.
        self._valid = [self.stats[name + "Feedback"] + self.stats["queued" + name.title() + "Feedback"]
                       for name in ("audio", "video")]

    def send(self, data):
        answer = self._next_answer
        super().send(data)
        if answer:
            self.stats["handover"][-1].update(valid=list(self._valid), prior=[0, 0])

    def rejected_feedback(self, channel, packet, before_media):
        before = self.stats["rejectedPriorFeedback"]
        super().rejected_feedback(channel, packet, before_media)
        if self.stats["rejectedPriorFeedback"] > before:
            self.stats["handover"][-1]["prior"][channel] += 1


class QuietPeer(TimedPeer):
    """Separate synthetic pause, never counted as a passing candidate run."""
    def before_answer(self):
        if self._prior:
            begin = time.monotonic_ns()
            time.sleep(0.040)
            self.stats.setdefault("quietUs", []).append((time.monotonic_ns() - begin) // 1000)
        super().before_answer()


def failures(row):
    issues = resize.failures(row)
    size = row.get("viewportWidth"), row.get("viewportHeight")
    if (not all(type(n) is int and 0 < n <= 7680 for n in size)
            or size[0] * size[1] > 3840 * 2160
            or all(abs(a - b) < 24 for a, b in zip(size, resize.TARGET))):
        issues.append("initial-display")
    if row.get("requireDrag") is not True or row.get("requireClick") is not True:
        issues.append("scenario")
    if row.get("centerClick") is not True:
        issues.append("coordinates")
    return issues


@contextmanager
def fixture(device, report=None, *, drain_before_answer=True, trace=False, quiet=False, clock=None):
    if clock is not None and (not trace or quiet or device.package != "top.qyvega.hu.nativeqa.resizeclock.debug"):
        raise ValueError("A clock probe requires the isolated instrument and original timing")
    if quiet and not (trace and drain_before_answer):
        raise ValueError("An isolated pause requires tracing and the unchanged pre-answer feedback check")
    if not device.native:
        raise ValueError("This diagnostic needs the native QA build")
    media = resize.streams()
    key = hp.rsa.generate_private_key(public_exponent=65537, key_size=2048)
    stopped = threading.Event()
    lock = threading.Lock()
    active, errors = [], []
    marks = []
    peer = None
    with ExitStack() as stack:
        def listen(port):
            listener = stack.enter_context(hp.listen(0))
            listener.settimeout(0.25)
            device.map(stack, port, listener.getsockname()[1])
            return listener

        screen, tunnel = listen(15934), listen(15935)

        @contextmanager
        def take(listener):
            while not stopped.is_set():
                try:
                    sock = listener.accept()[0]
                    break
                except TimeoutError:
                    continue
            else:
                raise EOFError
            with sock:
                with lock:
                    if stopped.is_set():
                        raise EOFError
                    active.append(sock)
                try:
                    sock.settimeout(12)
                    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    yield sock
                finally:
                    with lock:
                        active.remove(sock)

        def serve():
            nonlocal peer
            try:
                with take(tunnel) as proxy:
                    link = hp.Link(proxy)
                    try:
                        with take(screen) as client:
                            kind = ClockPeer if clock is not None else QuietPeer if quiet else TimedPeer if trace else WindowPeer
                            peer = kind(client, key, lambda: None, link, media,
                                        require_drag=True, require_click=True,
                                        drain_before_answer=drain_before_answer)
                            peer.run()
                    finally:
                        link.close()
            except (OSError, EOFError, hp.ProtocolError, ValueError):
                errors.append("transport")

        worker = threading.Thread(target=serve, daemon=True, name="hu-resize")
        worker.start()
        complete = False
        try:
            yield marks
            complete = True
        finally:
            stopped.set()
            worker.join(0.35)
            with lock:
                for connection in active:
                    with suppress(OSError):
                        connection.shutdown(socket.SHUT_RDWR)
            worker.join(6)
            if worker.is_alive() or active or select.select([screen, tunnel], [], [], 0)[0]:
                errors.append("unexpected-connection")
            row = peer.sample() if peer else {}
            errors.extend(failures(row))
            if report:
                data = dict(complete=complete, emulator=True, passed=complete and not errors,
                            sample=row, failures=errors)
                if isinstance(peer, TimedPeer):
                    data["timing"] = dict(peer.diagnostic(), androidUs=marks)
                if clock is not None:
                    data.update(eligible=False, observedChecksPassed=data["passed"], passed=False,
                                diagnostic="guest-clock", guestNs=list(clock))
                if quiet:
                    data.update(eligible=False, observedChecksPassed=data["passed"], passed=False,
                                diagnostic="quiet40", quietUs=peer.stats.get("quietUs", []) if peer else [])
                with report.open("x", encoding="utf-8") as out:
                    json.dump(data, out, indent=2)
                    out.write("\n")
            if complete and errors:
                raise RuntimeError("Resize verification failed " + ", ".join(errors))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--legacy-feedback-cutoff", action="store_true",
                        help="Skip checking the pending feedback queue immediately before each new answer")
    parser.add_argument("--trace-handover", action="store_true",
                        help="Measure host rejection dispatch relative to the answer send, on one monotonic clock")
    parser.add_argument("--diagnose-quiet", action="store_true",
                        help="Diagnostic only. Pause 40 ms before the queue read and answer. Cannot pass acceptance.")
    args = parser.parse_args()
    if args.report.exists():
        raise FileExistsError("An unused report path is required")
    args.report.parent.mkdir(exist_ok=True, parents=True)
    device = tablet.Tablet(args.disposable_emulator, native=True)
    with fixture(device, args.report, drain_before_answer=not args.legacy_feedback_cutoff,
                 trace=args.trace_handover, quiet=args.diagnose_quiet) as marks:
        extra = ["-e", "huResizeTrace", "true"] if args.trace_handover else []
        device.test(["-e", "huResizeFixture", "true", *extra, "-e", "class", TEST],
                    1, timeout=80, resize_marks=marks if extra else None)


if __name__ == "__main__":
    main()
