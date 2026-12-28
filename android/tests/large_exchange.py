"""Exercise synthetic Android document streams via the JNI provider paths at the 128 MiB limit.

Requires the native app and test APK on an offline, disposable AVD. All
content is synthetic. The Python peer validates each chunk and regenerates
the same ordered bytes for download without a 128 MiB copy or a host file.
"""

import argparse
import json
import re
import socket
import struct
import threading
from contextlib import ExitStack, suppress
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

if __package__:
    from . import mac_fixture as mac
    from .tablet import Tablet
else:
    import mac_fixture as mac
    from tablet import Tablet

BLOCK = 32768
LIMIT = 128 * 1024 * 1024
PATTERN = bytes((i * 31 + i // 73) & 255 for i in range(BLOCK))
TEST = "top.qyvega.hu.NativeTransferAndroidTest#partialReadsRoundTripAndChangedOrCancelledProvidersNeverFinish"


class Document:
    def __len__(self):
        return LIMIT

    def __getitem__(self, key):
        start, end = key.start, key.stop
        mac.check(0 <= start < end <= LIMIT and end - start <= 131072, "invalid-slice")
        first, last = start // BLOCK, (end - 1) // BLOCK
        data = b"".join(
            struct.pack("<I", i) + PATTERN[4:] for i in range(first, last + 1)
        )
        return data[start % BLOCK : end - first * BLOCK]


class Peer(mac.Session):
    def __init__(self, client, key):
        super().__init__(client, key, lambda: None)
        self.document = Document()
        self.checked = self.chunks = 0

    def transfer(self, message):
        version, command, job = struct.unpack_from(">HHI", message, 6)
        mac.check(version == 1, "version")
        body = message[14:]
        if command == 1:
            mac.check(
                self.last_file and not self.stats["downloads"], "unexpected-download"
            )
            mac.check(
                body[10:] == b"/Users/fixture/Downloads/native.dat\0", "download-name"
            )
            return super().transfer(message)
        if command == 2:
            mac.check(
                self.upload is None and self.last_file is None, "unexpected-upload"
            )
            return super().transfer(message)
        mac.check(self.upload is not None and self.upload["job"] == job, "upload-id")
        if command == 100:
            mac.check(
                mac.number(body[8:16]) == LIMIT and "length" not in self.upload,
                "length",
            )
            self.upload["length"] = LIMIT
        elif command == 101:
            mac.check("name" not in self.upload, "duplicate-name")
            super().transfer(message)
            mac.check(self.upload["name"] == b"native.dat", "upload-name")
        elif command == 102:
            size = mac.number(body[:4])
            mac.check(size == len(body) - 4 and "name" in self.upload, "chunk-header")
            end = self.checked + size
            mac.check(self.document[self.checked : end] == body[4:], "content")
            self.checked = end
            self.chunks += 1
        elif command == 104:
            mac.check(self.checked == LIMIT, "incomplete")
            self.last_file = self.upload["name"], self.document
            self.upload = None
            self.send(mac.file_message(200, job, bytes(4)))
            self.stats["uploads"].append({"bytes": self.checked})
        else:
            raise mac.ProtocolError("unexpected-file-operation")

    def passed(self):
        return (
            self.stats.get("closed")
            and not self.stats.get("error")
            and self.stats["authenticated"]
            and self.stats["encrypted"]
            and self.stats["uploads"] == [{"bytes": LIMIT}]
            and self.stats["downloads"] == [{"bytes": LIMIT, "echoed": True}]
            and self.checked == LIMIT
        )


def parse(raw):
    if not re.fullmatch(r"[0-9]{1,10}(?:/[0-9]{1,10}){18}", raw):
        raise ValueError("Malformed exchange measurements")
    values = list(map(int, raw.split("/")))
    data = dict(zip(("uploadMs", "downloadMs", "saveMs"), values[:3], strict=True))
    names = ("rssKiB", "highWaterKiB", "pssKiB", "nativeAllocatedKiB")
    for i, caption in enumerate(("initial", "uploaded", "downloaded", "saved")):
        section = values[3 + i * 4 : 7 + i * 4]
        if min(section) <= 0:
            raise ValueError("Empty memory observation")
        data[caption] = dict(zip(names, section, strict=True))
    data["highWaterIncreaseKiB"] = (
        data["saved"]["highWaterKiB"] - data["initial"]["highWaterKiB"]
    )
    return data


def run(tablet, report):
    if not tablet.native:
        raise ValueError("Native QA package required")
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    state = {
        "synthetic": True,
        "emulator": True,
        "bytesPerDirection": LIMIT,
        "passed": False,
    }
    with ExitStack() as stack:
        server = stack.enter_context(socket.socket())
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        server.settimeout(0.2)
        tablet.map(stack, 15900, server.getsockname()[1])
        stopped = threading.Event()
        peers = []

        def accept():
            while not stopped.is_set():
                try:
                    client, _ = server.accept()
                except TimeoutError:
                    continue
                with client:
                    client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    peer = Peer(client, key)
                    peers.append(peer)
                    if not stopped.is_set():
                        peer.run()
                    return

        worker = threading.Thread(target=accept, daemon=True)
        worker.start()
        completed = False
        try:
            result = tablet.test(
                [
                    "-e",
                    "huMacFixture",
                    "true",
                    "-e",
                    "huLargeExchange",
                    "true",
                    "-e",
                    "class",
                    TEST,
                ],
                1,
                timeout=220,
                exchange_metrics=True,
            )
            state.update(parse(result))
            completed = True
        finally:
            stopped.set()
            worker.join(1)
            for peer in peers:
                with suppress(OSError):
                    peer.client.shutdown(socket.SHUT_RDWR)
            worker.join(2)
            if not worker.is_alive() and len(peers) == 1:
                peer = peers[0]
                state.update(
                    checked=peer.checked,
                    chunks=peer.chunks,
                    encrypted=peer.stats["encrypted"],
                )
                state["passed"] = bool(completed and peer.passed())
            if report:
                report.parent.mkdir(exist_ok=True, parents=True)
                report.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")
    if not state["passed"]:
        raise RuntimeError("Missing or invalid encrypted exchange")
    return state


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    print(json.dumps(run(Tablet(args.disposable_emulator, native=True), args.report)))


if __name__ == "__main__":
    main()
