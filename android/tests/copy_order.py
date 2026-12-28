"""Validate ordering of synthetic copies on a dedicated offline Android AVD.

Use the original frozen APK with --legacy, or the native test package.
Only synthetic event classes, sequence numbers and time deltas are retained.
"""

import argparse
import json
import socket
import threading
import time
from contextlib import ExitStack, suppress
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

if __package__:
    from . import hp_compare as hp, mac_fixture as mac
else:
    import hp_compare as hp
    import mac_fixture as mac

TEST = "top.qyvega.hu.ExchangeAndroidTest#copyThenImmediatelySwitchWindow"
SCENARIOS = 10
SUPERSEDED = (7, 8, 0)  # refocused, newer, app-newer


def audit(events, rounds, late=False, notify=False):
    """Check the wire independently of the Activity's clipboard checks."""
    next_number = 1
    seed = copy = None
    pushed = read_back = notified = False
    failures = []

    def finish():
        if copy is None:
            return
        number = next_number - 1
        if number % SCENARIOS in SUPERSEDED and not (pushed and read_back):
            failures.append(f"readback-{number}")
        if number % SCENARIOS == 7 and notify and not notified:
            failures.append(f"notification-{number}")

    for ms, kind, number in events:
        if kind == "seed":
            finish()
            if number != next_number - 1 or seed is not None and copy is None:
                failures.append("seed-order")
            seed = ms
            copy = None
            pushed = read_back = notified = False
        elif kind == "copy":
            if number != next_number or seed is None or copy is not None or ms < seed:
                failures.append("key-order")
            elif late and number % SCENARIOS == 7 and ms - seed < 1800:
                failures.append("delay-unconfirmed")
            copy = ms
            next_number += 1
        elif kind == "local":
            if (number != next_number - 1 or number % SCENARIOS not in SUPERSEDED
                    or copy is None or ms < copy or pushed):
                failures.append("local-order")
            pushed = True
        elif kind == "read-local" and pushed and number == next_number - 1:
            read_back = True
        elif kind == "notify" and copy is not None and number == next_number - 1:
            notified = True
        elif kind == "unknown":
            failures.append("unexpected-write")
    finish()
    if next_number != rounds * SCENARIOS + 1 or copy is None:
        failures.append("count")
    return sorted(set(failures))


class CopyPeer(mac.Session):
    def __init__(self, client, key, notify):
        super().__init__(client, key, lambda: None)
        self.notify = notify
        self.start = time.monotonic_ns()
        self.events = []

    def note(self, kind, number):
        mac.check(len(self.events) < 10000, "event-limit")
        self.events.append([(time.monotonic_ns() - self.start) // 1_000_000, kind, number])

    def dispatch(self, message):
        prior = self.stats.get("copyCommands", 0)
        super().dispatch(message)
        number = self.stats.get("copyCommands", 0)
        if prior != number:
            self.note("copy", number)
            if self.notify and number % SCENARIOS == 7 and self.auto_sync:
                self.send(mac.state(2))
                self.note("notify", number)
        elif message[0] == 31:
            uti, value = mac.unpack_clipboard(message)
            kind = {mac.EXPECTED_TEXT: "local", mac.COPY_SEED: "seed"}.get(value, "unknown")
            self.note(kind if uti == mac.TEXT_UTI else "unknown", number)
        elif message[0] == 11:
            self.note("read-local" if self.text == mac.EXPECTED_TEXT else "read", number)


def environment(args):
    if args.legacy and (args.late_key or args.queued_reply):
        raise ValueError("The frozen test does not implement queued replies or late dispatch")
    tablet = hp.tablet.Tablet(args.serial, native=not args.legacy)
    target = hp.standard.Emulator(args.serial)
    if tablet.run("emu", "avd", "name").splitlines()[0] != "HuNativeQA" or tablet.run("reverse", "--list"):
        raise ValueError("Requires an idle dedicated HuNativeQA emulator")
    project = hp.ANDROID / ".qa/baseline/android" if args.legacy else hp.ANDROID
    root = project / ("app/build/outputs/apk" if args.legacy else "app/build/native/outputs/apk")
    actual = [target.digest(tablet.package + suffix) for suffix in ("", ".test")]
    if actual != [hp.digest(root / name) for name in hp.APKS]:
        raise ValueError("Installed app or tests changed")
    return tablet, actual


def run(args, record):
    device, digests = environment(args)
    record.update(
        synthetic=True, native=not args.legacy, rounds=args.rounds,
        delayed=args.late_key, notify=args.notify, queued=args.queued_reply, digests=digests,
    )
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    sessions = []
    with ExitStack() as cleanup:
        listener = cleanup.enter_context(socket.socket())
        listener.bind(("127.0.0.1", 0))
        listener.settimeout(12)
        listener.listen(1)
        device.map(cleanup, 15900, listener.getsockname()[1])
        cleanup.enter_context(device.software_keyboard())

        def serve():
            try:
                with listener.accept()[0] as client:
                    client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    session = CopyPeer(client, key, args.notify)
                    sessions.append(session)
                    session.run()
            except (EOFError, OSError, mac.ProtocolError):
                return

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        try:
            device.test([
                "-e", "huMacFixture", "true", "-e", "huSyntheticClipboard", "true",
                "-e", "huCopyQueued", str(args.queued_reply).lower(),
                "-e", "huCopyRounds", str(args.rounds), "-e", "huCopyLate", str(args.late_key).lower(),
                "-e", "class", TEST,
            ], 1, timeout=65 * args.rounds)
            record["activity"] = True
        finally:
            listener.close()
            thread.join(1)
            for session in sessions:
                with suppress(OSError):
                    session.client.shutdown(socket.SHUT_RDWR)
            thread.join(2)
            if len(sessions) == 1 and not thread.is_alive():
                stats = sessions[0].stats
                record["events"] = sessions[0].events
                record["wire"] = audit(record["events"], args.rounds, args.late_key, args.notify)
                record["closed"] = bool(
                    stats.get("closed") and stats["authenticated"] and stats["encrypted"]
                    and not stats["held"] and "error" not in stats
                )
    if environment(args)[1] != digests:
        raise RuntimeError("Package or mapping changed during copy test")
    record["passed"] = record.get("closed") is True and not record.get("wire")
    if not record["passed"]:
        raise RuntimeError("Clipboard wire sequence was incomplete or out of order")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", dest="serial", required=True)
    parser.add_argument("--legacy", action="store_true")
    parser.add_argument("--rounds", type=int, choices=range(1, 31), default=1, metavar="1..30")
    parser.add_argument("--late-key", action="store_true", help="Delay refocused dispatch after reply expiry")
    parser.add_argument("--queued-reply", action="store_true", help="Resolve an earlier reply immediately after each local write")
    parser.add_argument("--notify", action="store_true", help="Also signal a pasteboard change on refocused Cmd+C")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    record = {"activity": False, "passed": False}
    with args.report.open("x", encoding="utf-8") as out:
        try:
            run(args, record)
        finally:
            json.dump(record, out, indent=2, allow_nan=False)


if __name__ == "__main__":
    main()
