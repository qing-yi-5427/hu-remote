"""Drop an established synthetic HP session and verify the next login and playback.

Generate the full 1080p fixture with android/tests/media-fixtures.py first.
Use a --windows QA executable or an offline --disposable-emulator with native
debug and test APKs. All sockets are loopback. No stored profiles or accounts.
"""

import argparse
import json
import os
import select
import socket
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, suppress
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "android/tests"))
import hp_fixture as hp


class Playback(hp.HighPerformance):
    dropped = None
    finished = None

    def feed(self, *args):
        super().feed(*args)
        if self.stop.is_set() or self.stats["frames"] != 120:
            return
        if self.finished is not None:
            self.finished.set()
            return
        self.dropped = time.monotonic()
        with suppress(OSError):
            self.client.shutdown(socket.SHUT_RDWR)


def windows(exe, port, complete, start_muted):
    from process_tree import run

    with tempfile.TemporaryDirectory(prefix="hu-redial-") as tmp:
        args = [str(exe), "--studio", "--host", "127.0.0.1", "--port", str(port)]
        args += ["--login-report", "1", "--reconnect", "1", "--session", "highperf"]
        args += ["--codec", "h264", "--density", "physical", "--native-gpu", "1"]
        args += ["--view-only", "1", "--clipboard", "0", "--autostart", "1"]
        args += ["--credentials-stdin", "1"]
        if start_muted:
            args += ["--mute-on-connect", "1"]
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(("HU_QA_", "PERCHDESK_QA_"))
        }
        env.update(LOCALAPPDATA=tmp, HU_QA_NATIVE_OUTPUT=tmp, HU_QA_NATIVE_SECONDS="30")
        child, rows = run(
            args,
            env,
            b'{"username":"fixture","password":"fixture-pass"}',
            25,
            Path(tmp, "process.log"),
            lambda *_: complete(),
        )
        problems = ("code", "children_left", "forced", "timed_out", "worker_failed")
        hp.check(child["requested"] and not any(child[k] for k in problems), "process")
        modules = [r["web_runtime"] for r in rows if "web_runtime" in r]
        hp.check(modules and not any(modules), "modules")
        window = json.loads(Path(tmp, "window.json").read_bytes())
        hp.check([x[1] for x in window["endings"]] == ["interrupted"], "interruption")
        if start_muted:
            for sample in window["samples"]:
                audio = sample.get("audio")
                if audio is not None:
                    hp.check(
                        all(audio.get(k) == 0 for k in ("received", "decoded", "device", "errors")),
                        "opened-muted-output",
                    )
        for after in (False, True):
            hp.check(
                any(
                    (s["t"] > window["endings"][0][0]) == after
                    and s["frame"]
                    and not s["rfb"]
                    and s["virtual_login"]
                    and s.get("video", {}).get("commits", 0) >= 60
                    and s.get("audio") is not None
                    and (start_muted or s["audio"]["decoded"] >= 60)
                    and not s["audio"]["errors"]
                    for s in window["samples"]
                ),
                "missing-playback",
            )


def run(args):
    size = (1920, 1080)
    streams = {1: hp.stream_units(size, 1, False)}
    key = hp.rsa.generate_private_key(public_exponent=65537, key_size=2048)
    rows = []
    dropped = None
    finished = threading.Event()
    with ExitStack() as stack:
        screen = stack.enter_context(hp.listen(0))
        port = screen.getsockname()[1]
        pool = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        if args.windows:
            bridge = None
            task = pool.submit(
                windows, args.windows.resolve(strict=True), port, finished.is_set, args.start_muted
            )
        else:
            import native_resize
            import tablet

            device = tablet.Tablet(args.disposable_emulator, native=True)
            bridge = stack.enter_context(hp.listen(0))
            device.map(stack, 15934, port)
            device.map(stack, 15935, bridge.getsockname()[1])
            options = [
                "-e",
                "huResizeFixture",
                "true",
                "-e",
                "huRecoverPlayback",
                "true",
            ]
            options.extend(["-e", "class", native_resize.TEST])
            task = pool.submit(device.test, options, 1, 50)

        def accept(listener):
            deadline = time.monotonic() + 15
            while not select.select([listener], [], [], 0.15)[0]:
                if task.done():
                    task.result()
                    raise RuntimeError("client stopped before recovery")
                hp.check(time.monotonic() < deadline, "connect-timeout")
            sock = listener.accept()[0]
            sock.settimeout(15)
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            return sock

        for index in range(2):
            with ExitStack() as attempt:
                pipe = attempt.enter_context(accept(bridge)) if bridge else None
                link = hp.Link(pipe)
                attempt.callback(link.close)
                client = attempt.enter_context(accept(screen))
                connected = time.monotonic()
                if dropped is not None:
                    gap = round(1000 * (connected - dropped))
                    hp.check(5900 <= gap < 12000, "virtual-backoff")
                peer = Playback(
                    client,
                    key,
                    lambda: None,
                    link,
                    size,
                    streams,
                    2,
                    1,
                    sender_reports=True,
                )
                if index:
                    peer.finished = finished
                peer.run()
                row = peer.stats
                hp.check(
                    row.get("virtual")
                    and row.get("encrypted")
                    and row.get("hpEncodings")
                    and row.get("workerStopped")
                    and not row.get("error")
                    and row["offers"] == 1
                    and row["acks"] >= 60
                    and row["audioFeedback"] > 0
                    and not row["rejectedFeedback"]
                    and not row["keys"],
                    "media",
                )
                rows.append(
                    {
                        k: row[k]
                        for k in ("frames", "acks", "audioPackets", "audioFeedback")
                    }
                )
                if not index:
                    dropped = peer.dropped
                    hp.check(dropped is not None, "premature-drop")
        task.result()
        hp.check(not select.select([screen], [], [], 0)[0], "unexpected-redial")
    print(json.dumps({"redial_ms": gap, "sessions": rows}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--windows", type=Path)
    target.add_argument("--disposable-emulator")
    parser.add_argument("--start-muted", action="store_true", help="Windows only, require no device on either login")
    options = parser.parse_args()
    if options.start_muted and not options.windows:
        parser.error("--start-muted requires --windows")
    run(options)
