"""Compare application key dispatch to an encrypted loopback peer and optional window readback.

Run native_upgrade.py --build-only first. The target is restricted to the
same isolated AVD and temporary package. No hardware key timestamp, other
window content, real machine or physical scanout is sampled. Launch mode
starts at Activity launch in an instrumentation process, after seeding.
"""

import argparse
import json
import math
import re
import socket
import struct
import threading
from contextlib import ExitStack, suppress
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

if __package__:
    from . import mac_fixture as mac
    from . import native_upgrade, process_metrics, standard_compare
else:
    import mac_fixture as mac
    import native_upgrade
    import process_metrics
    import standard_compare

check = native_upgrade.check
CASES = {"ack": (8, 128), "window": (4, 32), "launch": (0, 1)}
TEST = "top.qyvega.hu.InputAckAndroidTest"


def percentiles(values):
    ordered = sorted(values)
    return {
        f"p{pct}Ms": ordered[math.ceil(len(values) * pct / 100) - 1] / 1000
        for pct in (50, 95, 99)
    }


def samples(raw, mode):
    if mode == "launch":
        check(re.fullmatch(r"(?:[0-9]{1,8},){4}[0-9]{1,4}", raw), "invalid launch timings")
        tap, key, ack, seen, scans = map(int, raw.split(","))
        check(0 < tap < key < ack <= seen and scans > 0, "incomplete launch")
        return {
            "fromLaunchUs": {"tap": tap, "key": key, "ack": ack, "echo": seen},
            "tapToEchoMs": (seen - tap) / 1000,
            "copies": scans,
        }
    rows = raw.split("/")
    warm, count = CASES[mode]
    check(len(rows) == count, "missing responses")
    ack, window, attempts = [], [], []
    for item in rows:
        check(
            re.fullmatch(r"[0-9]{1,7},[0-9]{1,7},[0-9]{1,4}", item), "invalid timings"
        )
        reply, display, scans = map(int, item.split(","))
        check(0 < reply < 2_100_000, "missing acknowledgement")
        ack.append(reply)
        if mode == "window":
            check(reply <= display < 4_200_000 and scans >= 1, "missing readback")
            window.append(display)
            attempts.append(scans)
        else:
            check(display == scans == 0, "unexpected capture")
    result = {"warm": warm, "count": count, "ackUs": ack, "ack": percentiles(ack)}
    if window:
        result.update(windowUs=window, window=percentiles(window), copies=attempts)
    return result


class KeyboardPeer(mac.Session):
    def __init__(self, client, key, replies, total):
        super().__init__(client, key, lambda: None)
        self.replies = replies
        self.total = total

    def key_event(self, message):
        down = message[1] if message[0] == 4 else message[3]
        mac.check(
            self.stats["encrypted"] and mac.number(message[4:8]) == 0xFFC5,
            "unexpected-input",
        )
        mac.check(
            self.stats["keys"] < self.total * 2 and down == 1 - self.stats["keys"] % 2,
            "edge-order",
        )
        super().key_event(message)
        if not down:
            self.replies.sendall(struct.pack(">H", self.stats["keyUp"]))


def trial(emulator, key, mode, row):
    total = sum(CASES[mode])
    ready = threading.Event()
    stopped = threading.Event()
    active = []

    with ExitStack() as stack:

        def listener(guest):
            service = stack.enter_context(socket.socket())
            service.bind(("127.0.0.1", 0))
            service.listen(1)
            service.settimeout(0.2)
            emulator.map(stack, guest, service.getsockname()[1])
            return service

        display = listener(15923)
        replies = listener(15924)

        def accept(server):
            while not stopped.is_set():
                try:
                    conn, _ = server.accept()
                except TimeoutError:
                    continue
                active.append(conn)
                conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                if not stopped.is_set():
                    return conn
                conn.close()
            raise EOFError

        def serve():
            try:
                with accept(replies) as reply:
                    reply.sendall(b"HUA1")
                    with accept(display) as client:
                        session = KeyboardPeer(client, key, reply, total)
                        session.run(
                            motion_fps=60 if mode != "ack" else 0,
                            echo_keys=mode != "ack",
                        )
                        stats = session.stats
                        row.update(
                            {
                                k: stats[k]
                                for k in (
                                    "keyDown",
                                    "keyUp",
                                    "held",
                                    "encrypted",
                                    "authenticated",
                                    "frames",
                                )
                            }
                        )
                        row.update(
                            {
                                k: stats[k]
                                for k in ("motionSent", "motionSlots", "motionOver50ms")
                                if k in stats
                            }
                        )
                        if (
                            stats["authenticated"]
                            and stats["encrypted"]
                            and stats["frames"]
                            and stats.get("closed")
                            and "error" not in stats
                            and stats["keyDown"] == stats["keyUp"] == total
                            and not stats["held"]
                        ):
                            ready.set()
            except (EOFError, OSError, mac.ProtocolError):
                return

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        resources = process_metrics.ProcessSampler(emulator.adb[-1], emulator.package)
        try:
            with resources:
                payload = emulator.test(
                    ["-e", "huKeyResponse", mode, "-e", "class", TEST],
                    1,
                    timeout=65,
                    key_metrics=True,
                )
            row.update(samples(payload, mode))
        finally:
            row["process"] = resources.report()
            stopped.set()
            thread.join(1)
            for conn in active:
                with suppress(OSError):
                    conn.shutdown(socket.SHUT_RDWR)
            thread.join(2)
    check(not thread.is_alive() and ready.is_set(), "missing verified keyboard edges")
    row["passed"] = True


def run(serial, mode, pairs, seed, record):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    order = standard_compare.schedule(seed, pairs)
    record.update(
        synthetic=True, emulator=True, mode=mode, seed=seed, order=order, trials=[]
    )
    with native_upgrade.isolated_apps(serial, record) as (emulator, install):
        for variant in order:
            row = {"variant": variant, "passed": False}
            record["trials"].append(row)
            install(variant)
            if mode == "launch" and len(record["trials"]) == 1:
                emulator.test(["-e", "huKeyResponse", "seed", "-e", "class", TEST], 1)
            trial(emulator, key, mode, row)
            print(variant, row.get("ack", row.get("fromLaunchUs")), row.get("window", {}))
    record["complete"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--mode", required=True, choices=CASES)
    parser.add_argument("--pairs", type=int, choices=(1, 2, 3, 4), default=2)
    parser.add_argument("--seed", type=int, default=1226)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    report = {"complete": False}
    with args.report.open("x", encoding="utf8") as output:
        try:
            run(args.disposable_emulator, args.mode, args.pairs, args.seed, report)
        finally:
            json.dump(report, output, indent=2, allow_nan=False)


if __name__ == "__main__":
    main()
