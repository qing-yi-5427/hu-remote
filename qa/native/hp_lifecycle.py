"""Compare HP startup policy using Android's encrypted, silent loopback Mac.

Only the instrumented native executable reports window visibility and decoder
worker retirement. Other binaries are checked on the wire and by process tree.
No user accounts, real Mac, clipboard, desktop switching, or media listeners.
"""

import argparse
import hashlib
import json
import os
import socket
import sys
import tempfile
import threading
import time
from contextlib import suppress
from pathlib import Path

import preview
from lan import ROOT
from lifecycle import Peer
from process_tree import run
from windows_ab import BASELINE, write

sys.path.insert(0, str(ROOT / "android/tests"))
import mac_fixture as mac
import native_startup as startup

RECOVERED = {"auto-in-place", "h264-reconnect"}
ACTIONS = {
    "hevc-timeout": ["Some(StartupTimeout):Same", "Some(StartupTimeout):TimedOut"],
    "auto-pending": ["Some(StartupTimeout):Same"],
    "h264-denied": ["Some(Failed(NoMessage1)):Unconfirmed"],
    "hevc-denied": ["Some(Failed(NoMessage1)):RequireHevc"],
    "auto-in-place": [],
    "h264-reconnect": ["None:Standard"],
}


class Monitor(startup.Silent):
    def __init__(self, sock, host):
        super().__init__(sock, host.key, host.case)
        self.host = host

    def login(self):
        if self.preselected and self.host.build == "release":
            # v0.3.5 can request 0x1d before the tunnel. Record the difference.
            # The read-only rule and every subsequent stimulus are identical.
            mac.Session.login(self)
        else:
            super().login()
        mac.check(self.stats.get("control") == 0, "control-mode")
        self.host.mark("encrypted")

    def frame(self):
        granted = not self.stats.get("hpEncodings")
        super().frame()
        if granted:
            self.host.mark("standard-login-picture")
            self.host.end_after(2.2)

    def dispatch(self, message):
        before = self.resume
        super().dispatch(message)
        if message[0] == 10:
            mac.check(message[3] == 0, "control-mode")
        if before is None and self.resume is not None:
            self.host.mark("standard-in-place-picture")
            self.host.end_after(2.2)


class StartupPeer(Peer):
    def __init__(self, case, build):
        super().__init__(case)
        self.expected = 2 if case in startup.TWO else 1
        self.build = build
        self.active = None
        self.ended = None

    def serve(self, listener):
        while not self.stop.is_set():
            try:
                sock, _ = listener.accept()
            except TimeoutError:
                continue
            except OSError:
                return
            self.mark("accepted")
            gap = None if self.ended is None else round((time.monotonic() - self.ended) * 1000)
            with sock:
                self.active = sock
                if self.stop.is_set():
                    return
                if len(self.sessions) >= self.expected:
                    self.errors.append("unexpected redial")
                    self.end_after(0)
                    return
                sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                session = Monitor(sock, self)
                session.run()
                self.ended = time.monotonic()
                self.mark("ended")
                self.active = None
                row = session.record(gap)
                row["encryptedVirtual"] = bool(session.stats.get("encryptedVirtual"))
                self.sessions.append(row)
                if row["error"]:
                    self.errors.append(session.stats["error"])
                    self.end_after(0.2)
                    return
                if len(self.sessions) == self.expected:
                    # Observe one full 6 s virtual retry period after manual
                    # stops. Successful sessions must stay connected until we
                    # explicitly close the app on the isolated desktop.
                    if self.case in RECOVERED and not self.finished(None, None):
                        self.errors.append("recovered session ended prematurely")
                    self.end_after(7.25)

    def shutdown(self, server):
        self.stop.set()
        server.join(0.3)
        if server.is_alive():
            active = self.active
            if active is not None:
                with suppress(OSError):
                    active.shutdown(socket.SHUT_RDWR)
            server.join(3)
            self.errors.append("peer did not finish independently")

    def report(self, proc, rows):
        errors = self.errors.copy()
        errors.extend(
            f for f in startup.failures({self.case: self.sessions}) if f.startswith(self.case + "/")
        )
        if not proc["requested"] or any(
            proc[k] for k in ("code", "children_left", "timed_out", "forced", "worker_failed")
        ):
            errors.append("window or worker cleanup")
        loaded = [r["web_runtime"] for r in rows if "web_runtime" in r]
        if not loaded or any(loaded) != (self.build == "release"):
            errors.append("web runtime measurement")
        return {
            "case": self.case,
            "sessions": self.sessions,
            "web_runtime": any(loaded) if loaded else None,
            "window_probe": None,
            "errors": errors,
        }


def inspect_window(case, report, log):
    errors = []
    recovered = case in RECOVERED
    samples = report.get("samples", [])
    if not samples or report.get("connected_ms") is None:
        errors.append("missing native telemetry")
    if report.get("ended") != (not recovered):
        errors.append("unexpected window state")
    ready = report.get("first_ready_ms")
    if (ready is not None) != recovered or report.get("first_route") != (
        "standard-granted" if recovered else None
    ):
        errors.append("unexpected picture")
    endings = [reason for _, reason in report.get("endings", [])]
    if endings != ["interrupted"] * len(ACTIONS[case]):
        errors.append("termination reason")
    actions = [line[10:] for line in log if line.startswith("HU:HP_END:")]
    if actions != ACTIONS[case]:
        errors.append("recovery policy")
    if log.count("HU:HP_STANDARD") != int(case == "auto-in-place"):
        errors.append("in-place switch")
    workers = log.count("HU:WORKER_RETIRED")
    if workers != (2 if case == "hevc-timeout" else 1):
        errors.append("media worker not retired")
    if report.get("retries") != int(case in startup.TWO):
        errors.append("retry budget")
    if not recovered and "HU:MANUAL" not in log:
        errors.append("missing manual recovery")
    if any(
        (s.get("rfb") or s.get("frame"))
        and not (recovered and s.get("standard_fallback") and s.get("virtual_login"))
        for s in samples
    ):
        errors.append("unconfirmed framebuffer")
    if recovered:
        final = samples[-1] if samples else {}
        if not (final.get("frame") and final.get("rfb")) or final.get("retiring") is not False:
            errors.append("incomplete standard handoff")
        if final.get("outcome") != ("Standard" if case == "auto-in-place" else None):
            errors.append("unexpected final route")
        if ready is None or ready < (4900 if case == "auto-in-place" else 6400):
            errors.append("premature picture")
    return {
        "actions": actions,
        "first_ready_ms": ready,
        "first_route": report.get("first_route"),
        "retired": workers,
        "endings": endings,
    }, errors


def exercise(exe, build, case, out):
    out.mkdir(parents=True, exist_ok=False)
    peer = StartupPeer(case, build)
    log = out / "process.log"
    with tempfile.TemporaryDirectory(prefix="hu-hp-") as tmp, socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(2)
        listener.settimeout(0.15)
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
            "highperf",
            "--density",
            "4k",
            "--native-gpu",
            "1",
            "--codec",
            case.split("-")[0],
            "--reconnect",
            "0" if case == "auto-pending" else "1",
            "--view-only",
            "1",
            "--clipboard",
            "0",
            "--credentials-stdin",
            "1",
            "--autostart",
            "1",
        ]
        deadline = 43 if case == "hevc-timeout" else 25
        env = dict(
            {k: v for k, v in os.environ.items() if not k.startswith("HU_QA_")},
            LOCALAPPDATA=tmp,
            PERCHDESK_LANGUAGE="zh-CN",
            HU_QA_NATIVE_OUTPUT=str(out),
            HU_QA_NATIVE_SECONDS=str(deadline + 3),
        )
        try:
            proc, rows = run(
                args,
                env,
                b'{"username":"fixture","password":"fixture-pass"}',
                deadline,
                log,
                peer.finished,
                sample_ms=150,
            )
        finally:
            peer.shutdown(server)
    result = peer.report(proc, rows)
    if build == "package":
        result["runtime"], errors = preview.observations(rows, out)
        result["errors"].extend(errors)
    if build == "native":
        path = out / "window.json"
        report = json.loads(path.read_bytes()) if path.is_file() else {}
        signals = log.read_text(encoding="utf-8", errors="replace").splitlines()
        result["window_probe"], errors = inspect_window(case, report, signals)
        result["errors"].extend(errors)
    trace = [[name, round((at - proc["started_ns"]) / 1e6, 3)] for name, at in peer.times]
    write(out / "detail.json", dict(result, trace_ms=trace, process=proc))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", choices=["release", "native", "package"], required=True)
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--case", action="append", choices=startup.CASES.values())
    args = parser.parse_args()
    if args.build == "package" and not args.exe:
        parser.error("package checks require --exe")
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
    if args.build == "package":
        data["package"] = preview.identity(exe)
    for case in args.case or startup.CASES.values():
        result = exercise(exe, args.build, case, out / case)
        print(json.dumps(result), flush=True)
        data["cases"].append(result)
        write(out / "report.json", data)
    return int(any(case["errors"] for case in data["cases"]))


if __name__ == "__main__":
    raise SystemExit(main())
