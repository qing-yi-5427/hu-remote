"""Exercise native guest approval and rejection on a temporary Windows desktop.

Only the private, synthetic loopback peer can be used. The client receives a
display name but no account or password. Reports contain status counters only.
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
from cryptography.hazmat.primitives.asymmetric import dh
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from lifecycle import Peer, ProtocolError, Session
from mac_fixture import BANNER, check, u16, u32
from process_tree import run
from scenarios import scenarios
from windows_ab import write

# Standard public parameters exported by OpenSSL:
# openssl genpkey -genparam -algorithm DH -pkeyopt group:ffdhe2048
PARAMETERS = serialization.load_pem_parameters(b"""-----BEGIN DH PARAMETERS-----
MIIBCAKCAQEA//////////+t+FRYortKmq/cViAnPTzx2LnFg84tNpWp4TZBFGQz
+8yTnc4kmz75fS/jY2MMddj2gbICrsRhetPfHtXV/WVhJDP1H18GbtCFY2VVPe0a
87VXE15/V8k1mE8McODmi3fipona8+/och3xWKE2rec1MKzKT0g6eXq8CrGCsyT7
YdEIqUuyyOP7uWrat2DX9GgdT0Kj3jlN9K5W7edjcrsZCwenyO4KbXCeAvzhzffi
7MA0BM0oNC9hkXL+nOmFg/+OTxIy7vKBg8P+OxtMb61zO7X8vC7CIAXFjvGDfRaD
ssbzSibBsu/6iGtCOGEoXJf//////////wIBAg==
-----END DH PARAMETERS-----
""")
NAME = "Hu 访客 🖱"
GRANTED = ("observe", "control", "control-readonly", "control-disconnect")
CASES = (*GRANTED, "observe-denied", "control-unsupported", "observe-cancel")


class Guest(Session):
    def control_mode(self, mode):
        self.stats.setdefault("modes", []).append(mode)
        super().control_mode(mode)

    def request(self, case):
        self.client.settimeout(7)
        self.client.sendall(BANNER)
        check(self.receive(12) == BANNER, "banner")
        if case == "control-unsupported":
            # An observe-only service must not turn a request to control
            # into another login method.
            self.client.sendall(bytes([2, 31, 33]))
            self.stats["phase"] = "unsupported"
            return
        scheme = 31 if case.startswith("observe") else 32
        self.client.sendall(bytes([3, 33, 32, 31]))
        check(self.receive(1) == bytes([scheme]), "wrong-request-mode")
        self.stats["scheme"] = scheme
        ephemeral = PARAMETERS.generate_private_key()
        public = ephemeral.public_key().public_numbers()
        group = public.parameter_numbers
        width = ephemeral.key_size // 8
        self.client.sendall(
            u16(group.g)
            + u16(width)
            + group.p.to_bytes(width, "big")
            + public.y.to_bytes(width, "big")
        )
        sealed = self.receive(128)
        peer = dh.DHPublicNumbers(int.from_bytes(self.receive(width), "big"), group).public_key()
        # ARD 31/32 interoperability with the synthetic peer only.
        auth = Cipher(
            algorithms.AES(hashlib.md5(ephemeral.exchange(peer), usedforsecurity=False).digest()),
            modes.ECB(),
        )
        fields = auth.decryptor().update(sealed)
        check(fields[:64].split(b"\0", 1)[0] == NAME.encode() and fields[64] == 0, "guest-fields")
        self.stats["request"] = True
        self.stats["phase"] = "pending"
        if case == "observe-cancel":
            return
        # Keep the dialog pending for long enough to observe early data.
        check(not select.select([self.client], [], [], 0.6)[0], "data-before-approval")
        if case == "observe-denied":
            self.client.sendall(u32(1))
            self.stats["phase"] = "denied"
            return
        self.client.sendall(u32(0))
        self.begin_session(auth)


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
    if build == "package":
        errors.extend(preview.observations(rows, out)[1])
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
    write(out / "detail.json", dict(result, process=proc))
    return result


if __name__ == "__main__":
    raise SystemExit(scenarios(__doc__, CASES, exercise))
