"""Synthetic guest 31/32 test peer shared by Windows and Android loopback suites.

Uses only a fixture display name, with no account or password. Callers provide an
already accepted, private test connection. No discovery, listener or client input.
"""

import hashlib
import select

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import dh
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

if __package__:
    from .mac_fixture import BANNER, Session, check, u16, u32
else:
    from mac_fixture import BANNER, Session, check, u16, u32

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

    def request(self, case, *, requester=NAME, approval_delay_s=0.6):
        if case not in CASES or not 0 < approval_delay_s <= 30:
            raise ValueError("invalid synthetic approval scenario")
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
        check(
            fields[:64].split(b"\0", 1)[0] == requester.encode() and fields[64] == 0, "guest-fields"
        )
        self.stats["request"] = True
        self.stats["phase"] = "pending"
        self.report()
        if case == "observe-cancel":
            return
        # Keep the dialog pending for long enough to observe early data.
        check(not select.select([self.client], [], [], approval_delay_s)[0], "data-before-approval")
        if case == "observe-denied":
            self.client.sendall(u32(1))
            self.stats["phase"] = "denied"
            return
        self.client.sendall(u32(0))
        self.begin_session(auth)
