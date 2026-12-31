"""Synthetic native exchange integration. No host argument, account files or UI.

Use the project's ephemeral encrypted ARD peer on 127.0.0.1. The child
test creates and removes every local file it selects. Only counters from
the in-memory peer survive the test; no Windows clipboard is opened.
"""

import json
import os
import socket
import struct
import subprocess
import sys
import threading
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "android" / "tests"))
from mac_fixture import Session, check, number


class ExchangePeer(Session):
    native_pinch = True

    def transfer(self, message):
        _, cmd, job = struct.unpack_from(">HHI", message, 6)
        if cmd == 1 and message[24:].startswith(b"/Users/fixture/cancel.bin\0"):
            self.pending = job
            self.stats["cancelRequested"] = True
            # Reply only to the next application message, so cancellation
            # is deterministic even under aggressive chunk scheduling.
            return
        if cmd == 5 and job == getattr(self, "pending", None):
            self.stats["cancelled"] = True
            return
        super().transfer(message)

    def pointer(self, message):
        index = self.stats["pointers"]
        check(
            index < 4
            and struct.unpack_from(">BHH", message, 1) == (1 - index % 2, 5, 7),
            "lost-frame-pointer",
        )
        super().pointer(message)

    def key_event(self, message):
        cmd, v, b = 0xFFEB, 118, 98
        expected = [
            # UI tap, physical release before completion, release after completion.
            (cmd, 1),
            (v, 1),
            (v, 0),
            (cmd, 0),
            (b, 1),
            (b, 0),
            (cmd, 1),
            (v, 1),
            (cmd, 0),
            (v, 0),
            (b, 1),
            (b, 0),
            (cmd, 1),
            (v, 1),
            (cmd, 0),
            (b, 1),
            (b, 0),
            (v, 0),
        ]
        index = self.stats["keys"]
        if index < len(expected):
            check(
                (number(message[4:8]), message[1]) == expected[index], "paste-key-order"
            )
        # Finder occupies keys 18..23. Interrupted image pastes may release
        # only the Command key that was down when image work started.
        if index >= len(expected) + 6:
            check(
                (number(message[4:8]), message[1]) == (0xFFEB, 1 - index % 2),
                "interrupted-paste",
            )
        if number(message[4:8]) == 118 and message[1]:
            check(self.image is not None, "paste-before-image")
            self.stats["imagePaste"] = True
        super().key_event(message)


def main():
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    stats = {}
    with socket.socket() as listener:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)

        def serve():
            client, addr = listener.accept()
            with client:
                assert addr[0] == "127.0.0.1"
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                session = ExchangePeer(client, key, lambda: None)
                session.run()
                stats.update(session.stats)

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        env = dict(os.environ, HU_EXCHANGE_PEER_PORT=str(listener.getsockname()[1]))
        result = subprocess.run(
            [
                "cargo",
                "test",
                "--locked",
                "-p",
                "ard-desktop",
                "--no-default-features",
                "studio::exchange::tests::encrypted_loopback",
                "--",
                "--ignored",
                "--exact",
                "--nocapture",
            ],
            cwd=ROOT,
            env=env,
            timeout=300,
            check=False,
        )
        if result.returncode:
            raise SystemExit(result.returncode)
        thread.join(8)
        assert not thread.is_alive(), "peer teardown"
    assert (
        stats.get("authenticated") and stats["encrypted"] and not stats.get("error")
    ), stats
    assert (
        stats["matchingText"] == 1
        and stats["imageToMac"] == 1
        and stats["imageFromMac"] >= 1
    ), stats
    assert stats["imagePaste"] and stats["finderCopies"] == 1, stats
    assert stats["cancelRequested"] and stats["cancelled"], stats
    # Each interrupted paste, including a read-only round trip between
    # frames, contributes exactly one Command down and one release.
    assert stats["keys"] == 40 and stats["held"] == 0, stats
    assert stats["pointers"] == 4 and stats["buttons"] == 0, stats
    assert stats["horizontal"] == stats["vertical"] == 1, stats
    assert stats["pinch"]["closed"] == 1, stats
    assert [u["bytes"] for u in stats["uploads"]] == [0, 32769, 2097153], stats
    assert (
        stats["downloads"][-1]["echoed"] and stats["downloads"][-1]["bytes"] == 2097153
    ), stats
    stats["upload_sizes"] = [item["bytes"] for item in stats["uploads"]]
    print(
        json.dumps(
            {
                k: stats[k]
                for k in (
                    "encrypted",
                    "encryptedRecords",
                    "matchingText",
                    "imageToMac",
                    "imageFromMac",
                    "imagePaste",
                    "finderCopies",
                    "upload_sizes",
                    "downloads",
                    "cancelled",
                    "pinch",
                    "keys",
                    "held",
                    "pointers",
                    "buttons",
                )
            },
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    main()
