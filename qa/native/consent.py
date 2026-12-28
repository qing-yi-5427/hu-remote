"""Exercise native guest approval and rejection on a temporary Windows desktop.

Only the private, synthetic loopback peer can be used. The client receives a
display name but no account or password. Reports contain status counters only.
"""

import json
import os
import select
import socket
import sys
import tempfile
import threading
from pathlib import Path

import preview
from lan import ROOT
from lifecycle import Peer, ProtocolError
from process_tree import run
from scenarios import scenarios
from windows_ab import write

fixtures = str(ROOT / "android/tests")
if fixtures not in sys.path:
    sys.path.insert(0, fixtures)
from guest_fixture import CASES, GRANTED, NAME, Guest


class GuestPeer(Peer):
    def serve(self, listener):
        while not self.stop.is_set():
            try:
                conn, _ = listener.accept()
                break
            except TimeoutError:
                continue
        else:
            return
        with conn:
            conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            peer = Guest(conn, None, lambda: None)
            self.sessions.append(peer.stats)
            try:
                peer.request(self.case)
                if self.case not in GRANTED:
                    self.end_after(1.7)
                    if peer.receive(1):
                        self.errors.append("unexpected message without approval")
                    return
                peer.frame()
                if self.case == "control-disconnect":
                    self.hold(peer, 1.1)
                    self.end_after(2.2)
                    return
                self.end_after(2.2)
                self.hold(peer, 6)
            except (EOFError, ConnectionError):
                pending_cancel = self.case == "observe-cancel"
                if not self.finished(None, None) and (self.case in GRANTED or pending_cancel):
                    self.errors.append("premature disconnect")
                if self.finished_at is None:
                    self.errors.append("request interrupted")
                    self.end_after(0)
            except (ProtocolError, OSError, ValueError) as error:
                self.errors.append(
                    str(error) if isinstance(error, ProtocolError) else type(error).__name__
                )
                self.end_after(0)


def inspect(case, stats, events, native):
    errors = []
    grant = case in GRANTED
    request = case != "control-unsupported"
    control = case in ("control", "control-disconnect")
    if bool(stats.get("request")) != request:
        errors.append("guest request not confirmed")
    if request and stats.get("scheme") != (31 if case.startswith("observe") else 32):
        errors.append("incorrect guest mode")
    if any(
        bool(stats.get(k)) != grant for k in ("authenticated", "encrypted", "frames", "markers")
    ):
        errors.append("guest login or picture policy")
    modes = stats.get("modes", [])
    if (
        bool(modes) != grant
        or stats.get("control") != (int(control) if grant else None)
        or any(value != int(control) for value in modes)
    ):
        errors.append("incorrect control mode")
    if any(
        stats.get(k)
        for k in (
            "virtual",
            "virtualRequest",
            "keys",
            "pointers",
            "uploads",
            "downloads",
            "clipboardToMac",
            "clipboardFromMac",
        )
    ):
        errors.append("unexpected display, input or transfer")
    if any(event in ("LOGIN", "AUTHENTICATED", "DISPLAY") for event in events):
        errors.append("guest request treated as account or virtual login")
    if native:
        expected = ["WINDOW"]
        if request:
            expected.append("CONSENT")
        if grant:
            expected.append("APPROVED")
        if case in ("observe-denied", "control-unsupported", "control-disconnect"):
            expected.append("MANUAL")
        if events != expected:
            errors.append("incorrect approval sequence")
    return errors


def exercise(exe, build, case, out):
    peer = GuestPeer(case)
    out.mkdir()
    with tempfile.TemporaryDirectory(prefix="hu-guest-") as profile, socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(3)
        listener.settimeout(0.15)
        worker = threading.Thread(target=peer.serve, args=(listener,), daemon=True)
        worker.start()
        cmd = [
            str(exe),
            "--studio",
            "--host",
            "127.0.0.1",
            "--port",
            str(listener.getsockname()[1]),
            "--consent",
            "observe" if case.startswith("observe") else "control",
            "--requester",
            NAME,
            "--session",
            "share",
            "--clipboard",
            "0",
            "--clipboard-to-mac",
            "0",
            "--clipboard-to-windows",
            "0",
            "--view-only",
            "1" if case == "control-readonly" else "0",
            "--login-report",
            "1",
            "--autostart",
            "1",
            "--reconnect",
            "1",
        ]
        env = {k: v for k, v in os.environ.items() if not k.startswith("HU_QA_")}
        env.update(
            LOCALAPPDATA=profile,
            PERCHDESK_LANGUAGE="en",
            HU_QA_NATIVE_OUTPUT=str(out),
            HU_QA_NATIVE_SECONDS="18",
        )
        try:
            proc, rows = run(cmd, env, b"", 14, out / "process.log", peer.finished, sample_ms=150)
        finally:
            peer.stop.set()
            worker.join(3)
        errors = peer.errors.copy()
        if worker.is_alive() or len(peer.sessions) != 1 or select.select([listener], [], [], 0)[0]:
            errors.append("peer cleanup or unexpected redial")
        trust = Path(profile) / "PerchDesk" / "trusted-hosts"
        if trust.exists() and any(trust.iterdir()):
            errors.append("guest message created account identity")
    stats = peer.sessions[0] if peer.sessions else {}
    events = [e for e, _ in proc["events"]]
    errors.extend(inspect(case, stats, events, build != "release"))
    if not proc["requested"] or any(
        proc[k] for k in ("code", "worker_failed", "children_left", "timed_out", "forced")
    ):
        errors.append("window or worker cleanup")
    web = [r["web_runtime"] for r in rows if "web_runtime" in r]
    if not web or any(web) != (build == "release"):
        errors.append("runtime")
    first = None
    if build == "native":
        path = out / "window.json"
        window = json.loads(path.read_bytes()) if path.exists() else {}
        first = window.get("first_ready_ms")
        expected = {
            "control-disconnect": ["interrupted"],
            "control-unsupported": ["rejected"],
            "observe-denied": ["rejected"],
        }.get(case, [])
        if (
            window.get("approval_label") != (case != "control-unsupported")
            or window.get("retries") != 0
            or (first is not None) != (case in GRANTED)
            or window.get("first_route") != ("rfb" if case in GRANTED else None)
            or [end for _, end in window.get("endings", [])] != expected
        ):
            errors.append("unexpected native route, retry or termination")
    result = {
        "case": case,
        "phase": stats.get("phase"),
        "scheme": stats.get("scheme"),
        "approved": stats.get("authenticated", False),
        "control": stats.get("control"),
        "control_modes": stats.get("modes", []),
        "encrypted": stats.get("encrypted", False),
        "signals": events,
        "web_runtime": any(web) if web else None,
        "first_ready_ms": first,
        "approval_label": window.get("approval_label") if build == "native" else None,
        "errors": errors,
    }
    if build == "package":
        result["runtime"], issues = preview.observations(rows, out)
        errors.extend(issues)
    write(out / "detail.json", dict(result, process=proc))
    return result


if __name__ == "__main__":
    raise SystemExit(scenarios(__doc__, CASES, exercise))
