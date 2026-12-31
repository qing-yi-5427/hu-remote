"""Pair the pinned release and native Studio against two ephemeral loopback endpoints.

The first profile, all host identity records, and both listeners are private
to a single case. Refusals exercise the UI and address policy; no user Mac,
persistent settings, password store or remote network can be selected.
"""

import hashlib
import json
import os
import select
import socket
import tempfile
import threading
from pathlib import Path

import preview
from cryptography.hazmat.primitives import serialization
from lifecycle import Peer, ProtocolError, Session
from process_tree import run
from scenarios import scenarios
from windows_ab import write

OUTCOMES = {
    "direct-v6": "encrypted",
    "alternate-v6": "encrypted",
    "alternate-v4": "encrypted",
    "primary-identity": "identity-refused",
    "alternate-identity": "identity-refused",
    "login-refused": "login-refused",
    "cancel-greeting": "cancelled",
}
CASES = tuple(OUTCOMES)
PICTURE = {case for case, phase in OUTCOMES.items() if phase == "encrypted"}
ACCOUNT = b'{"username":"fixture","password":"fixture-pass"}'
REFUSED = b'{"username":"fixture","password":"fixture-refused"}'


def pin(profile, primary):
    address, port = primary.getsockname()[:2]
    name = hashlib.sha256(f"{address}\n{port}".encode()).hexdigest()
    return Path(profile) / "PerchDesk" / "trusted-hosts" / name


def pin_matches(path, expected):
    if expected is None:
        return not path.parent.exists() or not any(path.parent.iterdir())
    return (
        path.is_file() and path.read_bytes() == expected and list(path.parent.iterdir()) == [path]
    )


def native_window(case, report):
    errors = []
    ready = case in PICTURE
    if not report or report.get("retries") != 0:
        errors.append("missing report or unexpected retry")
    if (report.get("first_ready_ms") is not None) != ready or report.get("first_route") != (
        "rfb" if ready else None
    ):
        errors.append("unexpected native presentation")
    if (report.get("connected_ms") is not None) != ready or report.get("ended") != (not ready):
        errors.append("unexpected native connection")
    expected = [] if ready or case == "cancel-greeting" else ["rejected"]
    if [reason for _, reason in report.get("endings", [])] != expected:
        errors.append("wrong termination reason")
    frames = [bool(s.get("frame")) for s in report.get("samples", [])]
    if (ready and not (frames and frames[-1])) or (not ready and any(frames)):
        errors.append("native frame state")
    return errors


class EndpointPeer(Peer):
    def __init__(self, case, profile, primary):
        super().__init__(case)
        self.pin = pin(profile, primary)
        self.alternate = case.startswith("alternate-")
        self.mismatch = case.endswith("-identity")
        self.expected_pin = hashlib.sha256(
            self.key.public_key().public_bytes(
                serialization.Encoding.DER, serialization.PublicFormat.PKCS1
            )
        ).digest()
        if self.mismatch:
            # A different, already pinned test identity. Do not log it.
            self.expected_pin = os.urandom(32)
            self.pin.parent.mkdir(parents=True)
            self.pin.write_bytes(self.expected_pin)
        elif case == "cancel-greeting":
            self.expected_pin = None
        self.phase = "waiting"
        self.active = None

    def serve(self, listener):
        while not self.stop.is_set():
            try:
                client, _ = listener.accept()
            except TimeoutError:
                continue
            except OSError:
                return
            self.mark("accepted")
            with client:
                self.active = client
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                session = Session(client, self.key, lambda: None)
                self.sessions.append(session.stats)
                try:
                    if len(self.sessions) > 1:
                        self.errors.append("unexpected redial")
                        self.end_after(0)
                        return
                    if self.case == "cancel-greeting":
                        self.end_after(1.5)
                        client.settimeout(7)
                        if client.recv(1):
                            self.errors.append("data before server greeting")
                        self.phase = "cancelled"
                    else:
                        session.login()
                        self.phase = "encrypted"
                        if self.case not in PICTURE:
                            self.errors.append("unexpected login")
                            self.end_after(0)
                            return
                        session.frame()
                        self.mark("picture")
                        self.end_after(2.2)
                        self.hold(session, 5)
                except (EOFError, ConnectionError):
                    if self.mismatch and session.stats["phase"] == "checking-identity":
                        self.phase = "identity-refused"
                        self.end_after(2.0)
                    elif self.case == "cancel-greeting" and self.finished(None, None):
                        self.phase = "cancelled"
                    elif self.phase != "encrypted" or not self.finished(None, None):
                        self.errors.append("premature disconnect")
                        self.end_after(0)
                except ProtocolError as exc:
                    if self.case == "login-refused" and str(exc) == "wrong-test-account":
                        self.phase = "login-refused"
                    else:
                        self.errors.append("unexpected protocol state")
                    self.end_after(2.0)
                except (ValueError, OSError, RuntimeError) as exc:
                    self.errors.append(type(exc).__name__)
                    self.end_after(0)
                finally:
                    self.mark("closed")
                    self.active = None

    def check(self, process, rows, build, output):
        errors = self.errors.copy()
        if len(self.sessions) != 1:
            errors.append("connection count")
        session = self.sessions[0] if self.sessions else {}
        ready = self.case in PICTURE
        if self.phase != OUTCOMES[self.case]:
            errors.append("wrong peer outcome")
        if any(
            bool(session.get(k)) != ready
            for k in ("authenticated", "encrypted", "frames", "markers")
        ):
            errors.append("account or picture policy")
        if any(
            session.get(k)
            for k in (
                "control",
                "virtual",
                "keys",
                "pointers",
                "uploads",
                "downloads",
                "clipboardToMac",
            )
        ):
            errors.append("unexpected input or exchange")
        pin_ok = pin_matches(self.pin, self.expected_pin)
        if not pin_ok:
            errors.append("primary identity missing, replaced or stored under alternate")
        signals = [name for name, _ in process["events"]]
        expected_signals = ["WINDOW"]
        if ready or self.case == "login-refused":
            expected_signals.append("LOGIN")
        if ready:
            expected_signals.append("AUTHENTICATED")
        elif self.case != "cancel-greeting":
            expected_signals.append("MANUAL")
        if signals != expected_signals:
            errors.append("unexpected login report")
        if not process["requested"] or any(
            process[k] for k in ("code", "timed_out", "worker_failed", "forced", "children_left")
        ):
            errors.append("process or worker cleanup")
        tree = [row["web_runtime"] for row in rows if "web_runtime" in row]
        if not tree or any(tree) != (build == "release"):
            errors.append("web runtime measurement")
        first_ms = None
        if build == "native":
            window = output / "window.json"
            report = json.loads(window.read_bytes()) if window.is_file() else {}
            errors.extend(native_window(self.case, report))
            first_ms = report.get("first_ready_ms")
        result = {
            "case": self.case,
            "phase": self.phase,
            "sessions": len(self.sessions),
            "authenticated": bool(session.get("authenticated")),
            "pin_ok": pin_ok,
            "signals": signals,
            "web_runtime": any(tree) if tree else None,
            "first_ready_ms": first_ms,
            "errors": errors,
        }
        if build == "package":
            result["runtime"], issues = preview.observations(rows, output)
            errors.extend(issues)
        return result


def exercise(exe, build, case, out):
    out.mkdir()
    peer_v6 = case in ("direct-v6", "alternate-v4")
    with (
        tempfile.TemporaryDirectory(prefix="hu-route-") as profile,
        socket.socket(socket.AF_INET6 if peer_v6 else socket.AF_INET) as primary,
        socket.socket(socket.AF_INET if peer_v6 else socket.AF_INET6) as alternate,
    ):
        for sock in (primary, alternate):
            if sock.family == socket.AF_INET6:
                sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
            sock.bind(("::1" if sock.family == socket.AF_INET6 else "127.0.0.1", 0))
        peer = EndpointPeer(case, profile, primary)
        # Reserve but do not listen on the primary port for fallback cases.
        alternate.listen(3)
        if not peer.alternate:
            primary.listen(3)
        listener = alternate if peer.alternate else primary
        listener.settimeout(0.15)
        host, port = primary.getsockname()[:2]
        backup, other = alternate.getsockname()[:2]
        cmd = [
            str(exe),
            "--studio",
            "--login-report",
            "1",
            "--host",
            host,
            "--port",
            str(port),
            "--fallback-host",
            backup,
            "--fallback-port",
            str(other),
            "--session",
            "share",
            "--clipboard",
            "0",
            "--view-only",
            "1",
            "--reconnect",
            "1",
            "--autostart",
            "1",
            "--credentials-stdin",
            "1",
        ]
        env = {k: v for k, v in os.environ.items() if not k.startswith("HU_QA_")}
        env.update(
            LOCALAPPDATA=profile,
            PERCHDESK_LANGUAGE="zh-CN",
            HU_QA_NATIVE_OUTPUT=str(out),
            HU_QA_NATIVE_SECONDS="22",
        )
        cred = REFUSED if case == "login-refused" else ACCOUNT
        server = threading.Thread(target=peer.serve, args=(listener,), daemon=True)
        server.start()
        try:
            process, rows = run(
                cmd, env, cred, 18, out / "process.log", peer.finished, sample_ms=150
            )
        finally:
            peer.stop.set()
            server.join(2)
            if server.is_alive():
                if active := peer.active:
                    active.close()
                server.join(2)
                peer.errors.append("peer did not finish independently")
        if not peer.alternate and select.select([alternate], [], [], 0)[0]:
            peer.errors.append("unexpected alternate attempt")
        result = peer.check(process, rows, build, out)
        trace = [
            [event, round((stamp - process["started_ns"]) / 1e6, 3)] for event, stamp in peer.times
        ]
        write(out / "detail.json", dict(result, trace_ms=trace, process=process))
        return result


if __name__ == "__main__":
    raise SystemExit(scenarios(__doc__, CASES, exercise))
