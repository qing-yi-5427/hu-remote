"""Loopback-only SSH test peer for TunnelAndroidTest.

uv run --offline --with paramiko python -B android/tests/ssh_fixture.py --report android/.qa/ssh-fixture.json
Use adb reverse tcp:15922 tcp:15922 and pass -e huSshFixture true to instrumentation.
It emulates only the test stream, never opens a connection or executes a command.
"""

import argparse
import base64
import hashlib
import json
import logging
from pathlib import Path
import socket
import time

import paramiko

logging.getLogger("paramiko").setLevel(logging.CRITICAL)
BANNER = b"RFB 003.889\n"


def fingerprint(key):
    return base64.b64encode(hashlib.sha256(key.asbytes()).digest()).decode().rstrip("=")


class Peer(paramiko.ServerInterface):
    def __init__(self):
        self.reset()

    def reset(self):
        self.key = paramiko.ECDSAKey.generate()
        self.mac_key = None
        self.approved = None
        self.counts = dict(none=0, password=0, publicKey=0, passwordAccepted=0, channels=0,
                           denied=0, forwarded=0, rotations=0, rejected=0)

    def command(self, command):
        if command == "RESET":
            self.reset()
        elif command == "ARD":
            # Terminate this synthetic screen-sharing channel right here.
            # Never connect to the supplied forwarding destination.
            from mac_fixture import rsa
            self.mac_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        elif command == "ROTATE":
            self.key = paramiko.ECDSAKey.generate()
            self.counts["rotations"] += 1
        elif command.startswith("ALLOW "):
            digest = command[6:]
            if len(digest) != 43 or len(base64.b64decode(digest+"=", validate=True)) != 32:
                raise ValueError
            self.approved = digest
        elif command != "STATUS":
            raise ValueError
        return {"server": "SHA256:" + fingerprint(self.key), **self.counts}

    def get_allowed_auths(self, username):
        return "password,publickey"

    def check_auth_none(self, username):
        self.counts["none"] += 1
        return paramiko.AUTH_FAILED

    def check_auth_password(self, username, password):
        self.counts["password"] += 1
        if username == "fixture" and password == "fixture-pass":
            self.counts["passwordAccepted"] += 1
            return paramiko.AUTH_SUCCESSFUL
        self.counts["rejected"] += 1
        return paramiko.AUTH_FAILED

    def check_auth_publickey(self, username, key):
        self.counts["publicKey"] += 1
        if username == "fixture" and self.approved and fingerprint(key) == self.approved:
            return paramiko.AUTH_SUCCESSFUL
        self.counts["rejected"] += 1
        return paramiko.AUTH_FAILED

    def check_channel_direct_tcpip_request(self, chanid, origin, destination):
        if destination != ("127.0.0.1", 5900):
            self.counts["denied"] += 1
            return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED
        self.counts["channels"] += 1
        return paramiko.OPEN_SUCCEEDED

    def handle(self, conn):
        # One local reverse mapping supports the test protocol and SSH. A
        # standard SSH client may wait for the server identification first.
        conn.settimeout(0.5)
        try:
            control = conn.recv(1, socket.MSG_PEEK) == b"H"
        except TimeoutError:
            control = False
        if control:
            conn.settimeout(4)
            with conn.makefile("rb") as src:
                line = src.readline(96)
                if not line.startswith(b"HUQA/1 ") or not line.endswith(b"\n"):
                    return
                response = self.command(line[7:-1].decode("ascii"))
                conn.sendall((json.dumps(response) + "\n").encode())
            return

        conn.settimeout(8)
        with paramiko.Transport(conn) as transport:
            transport.get_security_options().kex = ("ecdh-sha2-nistp256",)
            transport.add_server_key(self.key)
            transport.start_server(server=self)
            deadline = time.monotonic() + 15
            while transport.is_active() and time.monotonic() < deadline:
                channel = transport.accept(0.2)
                if channel is None:
                    continue
                with channel:
                    channel.settimeout(5)
                    if self.mac_key:
                        from mac_fixture import Session
                        session = Session(channel, self.mac_key, lambda: None)
                        session.run()
                        if session.stats["authenticated"] and session.stats["encrypted"]:
                            self.counts["forwarded"] += 1
                        return
                    channel.sendall(BANNER)
                    with channel.makefile("rb") as stream:
                        if stream.read(7) != b"Hu-echo":
                            return
                    channel.sendall(b"Hu-loopback")
                    self.counts["forwarded"] += 1
                    channel.shutdown_write()


def serve(path, ephemeral):
    peer = Peer()
    if path:
        path.parent.mkdir(parents=True, exist_ok=True)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0 if ephemeral else 15922))
        listener.listen(8)
        print(json.dumps(dict(ready=True, port=listener.getsockname()[1])), flush=True)
        while True:
            with listener.accept()[0] as conn:
                try:
                    peer.handle(conn)
                except (OSError, EOFError, ValueError, paramiko.SSHException):
                    # Expected when the client refuses an untrusted host.
                    pass
            if path:
                temp = path.with_suffix(".json.tmp")
                temp.write_text(json.dumps(peer.counts, indent=2) + "\n", encoding="utf-8")
                temp.replace(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--ephemeral", action="store_true")
    args = parser.parse_args()
    try:
        serve(args.report, args.ephemeral)
    except KeyboardInterrupt:
        pass
