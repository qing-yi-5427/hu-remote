"""Drive Windows Studio connection changes against an ephemeral, encrypted loopback Mac.

The peer records only handshake stage, timing, synthetic update counters and
policy violations. The application uses an isolated profile and desktop.
"""

import argparse
import hashlib
import json
import os
import select
import socket
import sys
import tempfile
import threading
import time
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa
from lan import ROOT
from process_tree import run
from windows_ab import BASELINE, write

sys.path.insert(0, str(ROOT / "android/tests"))
from mac_fixture import ProtocolError, Session, client_message, numbered_motion, state

CASES = [
    "drop",
    "virtual-drop",
    "disabled",
    "loop",
    "changed-identity",
    "virtual-end",
    "virtual-sleep",
    "virtual-wake",
]


class Peer:
    def __init__(self, case):
        self.case = case
        self.virtual = case.startswith("virtual-")
        self.expected = 2 if case in ("drop", "virtual-drop", "changed-identity", "loop") else 1
        self.closed = case in ("virtual-end", "virtual-sleep")
        self.stop = threading.Event()
        self.times = []
        self.sessions = []
        self.errors = []
        self.finished_at = None
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        if case == "changed-identity":
            self.replacement = rsa.generate_private_key(public_exponent=65537, key_size=2048)

    def mark(self, name):
        self.times.append((name, time.perf_counter_ns()))

    def end_after(self, seconds):
        if self.finished_at is None:
            self.finished_at = time.monotonic() + seconds

    def finished(self, _events, _elapsed):
        return self.finished_at is not None and time.monotonic() >= self.finished_at

    def hold(self, s, duration):
        until = time.monotonic() + duration
        next_frame = time.monotonic()
        while not self.stop.is_set() and time.monotonic() < until:
            if next_frame <= time.monotonic():
                count = s.stats.get("markers", 0) + 1
                s.send(numbered_motion(count, s.pixel_format))
                s.stats["markers"] = count
                next_frame = time.monotonic() + 1 / 30
            if (
                s.data
                or select.select(
                    [s.client], [], [], max(0, min(until, next_frame) - time.monotonic())
                )[0]
            ):
                s.dispatch(client_message(s.read))

    def script(self, s, index):
        s.login()
        self.mark("encrypted")
        s.frame()
        self.mark("picture")
        if index == 2 and self.case != "loop":
            self.end_after(2.5)
            self.hold(s, 5)
            return
        self.hold(s, 1.25 if index == 1 else 0.25)
        if self.case == "virtual-end":
            self.mark("remote-end")
            s.send(state(1))
            self.end_after(7.8)
        elif self.case in ("virtual-sleep", "virtual-wake"):
            self.mark("sleep")
            s.send(state(5))
            if self.case == "virtual-wake":
                self.hold(s, 0.15)
                self.mark("wake")
                s.send(state(6))
                self.end_after(2.5)
            else:
                self.end_after(7.8)
        else:
            self.mark("drop")
            s.client.shutdown(socket.SHUT_RDWR)
            if index == self.expected:
                self.end_after(3.5)
            return
        self.hold(s, 10)

    def serve(self, listener):
        while not self.stop.is_set():
            try:
                client, _ = listener.accept()
            except TimeoutError:
                continue
            except OSError:
                return
            self.mark("accepted")
            index = len(self.sessions) + 1
            replace = self.case == "changed-identity" and index > 1
            key = self.replacement if replace else self.key
            with client:
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                s = Session(client, key, lambda: None)
                self.sessions.append(s.stats)
                if index > self.expected:
                    self.errors.append("unexpected additional connection")
                    self.end_after(0)
                    return
                try:
                    self.script(s, index)
                except (EOFError, ConnectionError):
                    if not self.finished(None, None):
                        self.mark("peer-closed")
                    if replace:
                        self.end_after(3.5)
                except (OSError, ValueError, RuntimeError, ProtocolError) as error:
                    self.errors.append(type(error).__name__)
                    self.end_after(0.25)

    def report(self, process, rows):
        errors = self.errors.copy()
        if len(self.sessions) != self.expected:
            errors.append("connection count")
        if (
            process["timed_out"]
            or process["forced"]
            or process["code"]
            or process["worker_failed"]
            or process["children_left"]
        ):
            errors.append("process or worker cleanup")
        if self.closed == process["requested"]:
            errors.append(
                "window should close on remote virtual end"
                if self.closed
                else "window closed unexpectedly"
            )
        for index, s in enumerate(self.sessions):
            if index and self.case == "changed-identity":
                if s["phase"] != "checking-identity" or s["authenticated"] or s["encrypted"]:
                    errors.append("account submitted after identity change")
                continue
            if not s["encrypted"] or not s["authenticated"] or s["virtual"] != self.virtual:
                errors.append("session policy")
            if not s.get("markers") or not s["frames"]:
                errors.append("missing pictures")
            if any(
                s.get(k)
                for k in ("control", "keys", "pointers", "clipboardToMac", "uploads", "downloads")
            ):
                errors.append("read-only policy")
        redial_ms = None
        events = {}
        for name, at in self.times:
            events.setdefault(name, []).append(at)
        if self.expected == 2 and len(events.get("accepted", [])) == 2 and "drop" in events:
            redial_ms = (events["accepted"][1] - events["drop"][0]) / 1e6
            if redial_ms < (6000 if self.virtual else 500):
                errors.append("early redial")
        if self.case in ("virtual-wake", "virtual-sleep", "virtual-end"):
            if "sleep" not in events and "remote-end" not in events:
                errors.append("did not deliver session event")
            if self.case == "virtual-wake" and ("wake" not in events or "peer-closed" in events):
                errors.append("quick wake did not preserve the same connection")
        if not any("web_runtime" in row for row in rows):
            errors.append("missing module measurements")
        return {
            "case": self.case,
            "sessions": len(self.sessions),
            "authenticated": sum(int(s["authenticated"]) for s in self.sessions),
            "redial_ms": round(redial_ms, 3) if redial_ms is not None else None,
            "closed": not process["requested"],
            "errors": errors,
        }


def exercise(exe, build, case, out):
    out.mkdir(parents=True, exist_ok=False)
    peer = Peer(case)
    with (
        tempfile.TemporaryDirectory(prefix="hu-reconnect-") as profile,
        socket.socket() as listener,
    ):
        listener.bind(("127.0.0.1", 0))
        listener.listen(2)
        listener.settimeout(0.2)
        server = threading.Thread(target=peer.serve, args=(listener,), daemon=True)
        server.start()
        args = [
            str(exe),
            "--studio",
            "--login-report",
            "1",
            "--host",
            "127.0.0.1",
            "--port",
            str(listener.getsockname()[1]),
            "--session",
            "virtual" if peer.virtual else "share",
            "--reconnect",
            "0" if case == "disabled" else "1",
            "--clipboard",
            "0",
            "--view-only",
            "1",
            "--credentials-stdin",
            "1",
            "--autostart",
            "1",
        ]
        env = dict(
            os.environ,
            LOCALAPPDATA=profile,
            PERCHDESK_LANGUAGE="zh-CN",
            HU_QA_NATIVE_OUTPUT=str(out),
            HU_QA_NATIVE_SECONDS="25",
        )
        try:
            proc, rows = run(
                args,
                env,
                b'{"username":"fixture","password":"fixture-pass"}',
                18,
                out / "process.log",
                peer.finished,
                sample_ms=200,
            )
        finally:
            peer.stop.set()
            server.join(4)
        if server.is_alive():
            peer.errors.append("server failed to exit")
    result = peer.report(proc, rows)
    if any(r.get("web_runtime") for r in rows) != (build != "native"):
        result["errors"].append("unexpected runtime")
    ui = out / "window.json"
    if build == "native":
        telemetry = json.loads(ui.read_bytes()) if ui.is_file() else {}
        if not telemetry.get("first_ready_ms"):
            result["errors"].append("no native picture")
        endings = [reason for _, reason in telemetry.get("endings", [])]
        expected = {
            "drop": ["interrupted"],
            "virtual-drop": ["interrupted"],
            "disabled": ["interrupted"],
            "loop": ["interrupted", "interrupted"],
            "changed-identity": ["interrupted", "rejected"],
            "virtual-end": ["virtual-end"],
            "virtual-sleep": ["virtual-end"],
            "virtual-wake": [],
        }
        if endings != expected[case]:
            result["errors"].append("incorrect termination reason")
        if case in ("drop", "virtual-drop", "virtual-wake"):
            samples = telemetry.get("samples") or [{}]
            if telemetry.get("ended", True) or not samples[-1].get("frame"):
                result["errors"].append("no active picture after recovery")
    trace = [[name, round((at - proc["started_ns"]) / 1e6, 3)] for name, at in peer.times]
    write(out / "detail.json", dict(result, trace_ms=trace, peer=peer.sessions, process=proc))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", choices=["release", "native"], required=True)
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--case", action="append", choices=CASES)
    args = parser.parse_args()
    exe = args.exe or ROOT / (
        ".work/stable/hu-remote.exe" if args.build == "release" else "target/release/hu-remote.exe"
    )
    exe = exe.resolve(strict=True)
    sha = hashlib.sha256(exe.read_bytes()).hexdigest()
    if args.build == "release" and sha != BASELINE:
        parser.error("published v0.3.5 hash mismatch")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    data = {"build": args.build, "sha256": sha, "cases": []}
    for case in args.case or CASES:
        result = exercise(exe, args.build, case, out / case)
        print(json.dumps(result), flush=True)
        data["cases"].append(result)
        write(out / "report.json", data)
    return int(any(case["errors"] for case in data["cases"]))


if __name__ == "__main__":
    raise SystemExit(main())
