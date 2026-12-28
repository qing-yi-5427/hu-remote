"""Differential ARD file exchange at the 128 MiB boundary on IPv4 loopback.

An independent synthetic peer streams fixed-seed files exclusively inside a
private temporary directory. It never accepts a path or address supplied by
a viewer. All accepted uploads and saved downloads require matching SHA-256.
"""

import argparse
import ctypes
import hashlib
import json
import os
import random
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import zlib
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

INPUT = Path(__file__).resolve().parents[1] / "input"
sys.path.insert(0, str(INPUT))
from loopback import LOCAL, ROOT, SIZE, Session, check, digest, rust_test
from mac_fixture import file_message, number, u32

MIB = 1 << 20
MAX = 128 * MIB
FOLDER = "/Users/fixture/Downloads"
KINDS = (
    "multi",
    "paths",
    "short-up",
    "reject",
    "upload",
    "raw",
    "awkward",
    "packed",
    "cancel",
    "cancel-up",
)
FAULTS = (
    "short",
    "multi",
    "directory",
    "different",
    "duplicate",
    "overflow",
    "oversize",
    "compressed-size",
    "extra",
    "status",
    "length",
)
FILE = "合成-data.bin"


def job(size, name=FILE, result=None):
    return {"name": name, "size": size, "result": result or name}


def tasks(mode):
    if mode == "paths":
        name = "互" * 85
        remote = ("/" + ("a" * 255)) * 3 + "/" + "b" * 254 + "/" + name
        assert len(remote.encode()) == 1279 and len(name.encode()) == 255
        return [
            dict(
                job(37, name),
                remote=remote,
                invalid=[
                    "relative.bin",
                    "//host/file",
                    "/x/../file",
                    "/x/./file",
                    "/x\\file",
                    "/name\0.dat",
                    "/folder/CON.txt",
                    "/folder/LPT7",
                    "/folder/end.",
                    "/folder/file:stream",
                    "/folder/" + name + "x",
                    remote.replace("bbbb", "bbbbb", 1),
                ],
            )
        ]
    if mode == "short-up":
        return [job(1, "short.bin", "error")]
    if mode == "multi":
        return [
            job(size, result=FILE if not i else f"合成-data ({i}).bin")
            for i, size in enumerate((0, 32767, 32768, 32769, 2097153))
        ]
    if mode == "reject":
        return [job(3, f"{kind}.bin", "error") for kind in FAULTS] + [job(31)]
    if mode == "cancel":
        return [job(65536, "early.bin", "cancel"), job(1234)]
    if mode == "cancel-up":
        return [job(MAX, result="cancel")]
    return [job(MAX)]


def make_files(root, mode, jobs):
    values = []
    for i, j in enumerate(jobs):
        path = root / str(i) / j["name"]
        path.parent.mkdir()
        rng = random.Random(20261228 + i)
        with path.open("xb") as file:
            for pos in range(0, j["size"], MIB):
                n = min(MIB, j["size"] - pos)
                if mode == "packed":
                    file.write((bytes(range(256)) * (n // 256 + 1))[:n])
                else:
                    file.write(rng.randbytes(n))
        values.append((path, digest(path)))
    return values


class Files(Session):
    def configure(self, mode, jobs, values):
        self.mode = mode
        self.jobs = jobs
        self.values = values
        self.index = 0
        self.current = None
        self.signatures = []
        self.chunks = 0
        self.cancels = 0
        self.sent = 0
        self.barriers = 0

    def dispatch(self, message):
        if message[0] == 11:
            self.barriers += 1
            self.sample()
            check(
                self.barriers == 1
                or (self.barriers == 2 and self.index == len(self.jobs)),
                "barrier",
            )
        if message[0] in (4, 5, 23, 31, 255):
            check(False, "unexpected input")
        super().dispatch(message)

    def transfer(self, message):
        check(self.index < len(self.jobs) and self.barriers == 1, "extra transfer")
        check(
            self.stats["encrypted"] and self.stats["authenticated"],
            "unencrypted transfer",
        )
        ver, cmd, token = struct.unpack_from(">HHI", message, 6)
        check(
            ver == 1 and token and number(message[2:6]) == len(message) - 6,
            "invalid header",
        )
        body = message[14:]
        j = self.jobs[self.index]
        if cmd in (1, 2):
            check(self.current is None, "overlap")
            self.current = token
            self.sent = 0
            self.stage = 0
            self.hasher = hashlib.sha256()
            self.signature = hashlib.sha256()
        check(self.current == token, "stale id")
        # Normalize connection-specific id, keep all other header fields.
        self.signature.update(message[:10] + bytes(4) + body)
        if cmd in (1, 2):
            up = self.mode in ("multi", "upload", "cancel-up", "short-up")
            check(cmd == (2 if up else 1), "wrong direction")
            path = j.get("remote", FOLDER if up else FOLDER + "/" + j["name"]).encode()
            check(
                body == u32(int(not up)) + bytes(2) + u32(len(path)) + path + b"\0",
                "wrong path",
            )
            if not up:
                self.produce(j)
            return
        if cmd == 5:
            check(
                j["result"] in ("cancel", "error") and not body,
                "unexpected cancellation",
            )
            if j["result"] == "cancel" and self.mode == "cancel-up":
                check(0 < self.sent < j["size"], "upload was not cancelled in time")
            if self.mode == "short-up":
                check(self.stage == 2 and self.sent == 0, "short read leaked bytes")
            self.cancels += 1
            self.finish()
            # A late reply must not affect the next request.
            self.send(file_message(104, token))
            return
        if cmd == 100:
            check(
                self.stage == 0
                and body == struct.pack(">6QI", 0, j["size"], j["size"], 1, 1, 0, 0),
                "summary",
            )
            self.stage = 1
        elif cmd == 101:
            name = j["name"].encode()
            check(
                self.stage == 1 and body[0] == 1 and number(body[42:50]) == j["size"],
                "item",
            )
            check(
                number(body[100:102]) == len(name) and body[104:] == name + b"\0",
                "name",
            )
            check(
                number(body[94:96]) == 0o100644 and number(body[34:42]) == 0,
                "file type",
            )
            self.stage = 2
        elif cmd == 102:
            n = number(body[:4])
            check(
                self.stage == 2
                and n == len(body) - 4
                and n == min(32768, j["size"] - self.sent)
                and n > 0,
                "upload chunk",
            )
            self.hasher.update(body[4:])
            self.sent += n
            self.chunks += 1
        elif cmd == 104:
            check(self.stage == 2 and not body and self.sent == j["size"], "end")
            check(self.hasher.hexdigest() == self.values[self.index][1], "upload hash")
            name = j["result"].encode()
            self.send(file_message(200, token, struct.pack(">HH", 0, len(name)) + name))
            self.finish()
        else:
            check(False, "unexpected transfer command")

    def finish(self):
        self.signatures.append(self.signature.hexdigest())
        self.current = None
        self.index += 1

    def produce(self, j):
        token = self.current

        def emit(cmd, body=b""):
            self.send(file_message(cmd, token, body))

        fault = j["name"].split(".")[0] if j["result"] == "error" else None
        size = j["size"]
        emit(
            100,
            struct.pack(">6QI", 0, size, size, 2 if fault == "multi" else 1, 1, 0, 0),
        )
        if fault == "multi":
            return
        name = b"wrong.bin" if fault == "different" else j["name"].encode()
        item = bytearray(104)
        item[0] = 2 if fault == "directory" else 1
        struct.pack_into(">Q", item, 34, (1 << 64) - 1 if fault == "overflow" else 0)
        struct.pack_into(">Q", item, 42, MAX + 1 if fault == "oversize" else size)
        struct.pack_into(">H", item, 94, 0o100644)
        struct.pack_into(">H", item, 100, len(name))
        emit(101, bytes(item) + name + b"\0")
        if fault in ("directory", "different", "overflow", "oversize"):
            return
        if fault == "duplicate":
            emit(101, bytes(item) + name + b"\0")
            return
        if fault == "short":
            emit(102, u32(2) + b"ab")
            emit(104)
            return
        if fault == "length":
            emit(102, u32(2) + b"abc")
            return
        if fault == "extra":
            emit(102, u32(4) + b"abcd")
            return
        if fault == "compressed-size":
            emit(103, bytes(2) + u32(4 * MIB + 1) + u32(1) + b"x")
            return
        packed = self.mode == "packed"
        step = 4 * MIB if packed else 32767 if self.mode == "awkward" else 32768
        encoder = zlib.compressobj() if packed else None
        with self.values[self.index][0].open("rb") as file:
            while block := file.read(step):
                if packed:
                    payload = encoder.compress(block) + encoder.flush(zlib.Z_SYNC_FLUSH)
                    emit(103, bytes(2) + u32(len(block)) + u32(len(payload)) + payload)
                else:
                    emit(102, u32(len(block)) + block)
                self.chunks += 1
                if j["result"] == "cancel":
                    return
        emit(104, u32(1) if fault == "status" else b"")
        if not fault:
            self.finish()

    def verify(self):
        assert (
            self.stats["authenticated"]
            and self.stats["encrypted"]
            and not self.stats.get("error")
        ), self.stats
        assert (
            self.current is None and self.index == len(self.jobs) and self.barriers == 2
        )
        assert self.cancels == sum(
            j["result"] in ("error", "cancel") for j in self.jobs
        )


class ProcessMemory(ctypes.Structure):
    _fields_ = [("cb", ctypes.c_ulong), ("faults", ctypes.c_ulong)] + [
        (name, ctypes.c_size_t)
        for name in (
            "peak_ws",
            "ws",
            "peak_paged",
            "paged",
            "peak_nonpaged",
            "nonpaged",
            "commit",
            "peak_commit",
            "private",
        )
    ]


def observe(process):
    # The handle belongs to this Popen child, never to another process.
    info = ProcessMemory()
    info.cb = ctypes.sizeof(info)
    if ctypes.windll.psapi.GetProcessMemoryInfo(
        ctypes.c_void_p(int(process._handle)), ctypes.byref(info), info.cb
    ):
        return (info.peak_ws, info.peak_commit)
    raise ctypes.WinError()


def run(client, binary, key, trace, mode, jobs, values):
    peer = None
    peaks = []
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        listener.bind((LOCAL, 0))
        listener.listen(1)

        def serve():
            nonlocal peer
            conn, addr = listener.accept()
            with conn:
                assert addr[0] == LOCAL
                conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                peer = Files(conn, key, lambda: None)
                peer.sample = lambda: peaks.append(observe(child))
                peer.configure(mode, jobs, values)
                peer.run()

        thread = threading.Thread(target=serve, daemon=True)
        port = str(listener.getsockname()[1])
        env = dict(
            os.environ,
            HU_INPUT_PEER=port,
            HU_EXCHANGE_PEER_PORT=port,
            HU_INPUT_TRACE=str(trace),
            HU_TEST_BUFFERED="1" if client == "buffered" else "0",
        )
        args = (
            ["node", str(INPUT / "baseline.mjs")]
            if client == "js"
            else [
                str(binary),
                "studio::exchange::tests::limits::measured",
                "--ignored",
                "--exact",
                "--nocapture",
            ]
        )
        with subprocess.Popen(args, cwd=ROOT, env=env, stdout=subprocess.PIPE) as child:
            thread.start()
            try:
                output = child.communicate(timeout=180)[0]
            except subprocess.TimeoutExpired:
                child.kill()
                child.communicate()
                raise SystemExit("file transfer timed out") from None
        thread.join(5)
        if child.returncode:
            print(output[-600:])
            if peer:
                print(
                    {
                        "completed": peer.index,
                        "error": peer.stats.get("error"),
                        "chunks": peer.chunks,
                    }
                )
            raise SystemExit(f"{client} failed ({child.returncode})")
        assert peer and not thread.is_alive()
        peer.verify()
    (ns,) = [
        int(line[8:]) for line in output.splitlines() if line.startswith(b"FILE_NS=")
    ]
    (saving,) = [
        int(line[8:]) for line in output.splitlines() if line.startswith(b"SAVE_NS=")
    ]
    before, peak = peaks
    assert ns > saving >= 0 and min(peak) > 0
    for i, j in enumerate(jobs):
        prefix = "js" if client == "js" else "rust"
        path = trace.parent / f"{prefix}-{i}.bin"
        if mode in ("upload", "multi", "cancel-up", "short-up") or j["result"] in (
            "error",
            "cancel",
        ):
            assert not path.exists()
        else:
            assert path.stat().st_size == j["size"] and digest(path) == values[i][1], (
                "download hash"
            )
            path.unlink()
    assert all(digest(path) == expected for path, expected in values), "source changed"
    return peer.signatures, {
        "ms": round(ns / 1000000, 2),
        "transferMs": round((ns - saving) / 1000000, 2),
        "saveMs": round(saving / 1000000, 2),
        "peakWorkingSetMiB": round(peak[0] / MIB, 2),
        "workingSetHighWaterDeltaMiB": round((peak[0] - before[0]) / MIB, 2),
        "peakCommitMiB": round(peak[1] / MIB, 2),
        "chunks": peer.chunks,
        "cancels": peer.cancels,
    }


def compare(mode, binary, args):
    jobs = tasks(mode)
    with tempfile.TemporaryDirectory(prefix="hu-files-") as temp:
        root = Path(temp)
        values = make_files(root, mode, jobs)
        trace = root / "trace.json"
        trace.write_text(
            json.dumps(
                {
                    "size": SIZE,
                    "hp": False,
                    "mediaOnly": False,
                    "virtualLogin": False,
                    "scenes": [],
                    "files": {"kind": mode, "jobs": jobs},
                }
            ),
            encoding="utf8",
        )
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        for n in range(args.rounds):
            results = {}
            signatures = None
            clients = ["js", "rust"]
            if args.compare_buffered and mode not in (
                "multi",
                "upload",
                "cancel-up",
                "short-up",
            ):
                clients.insert(1, "buffered")
            for client in clients if n % 2 == 0 else reversed(clients):
                current, results[client] = run(
                    client, binary, key, trace, mode, jobs, values
                )
                if signatures is not None and mode != "cancel-up":
                    assert current == signatures, (
                        "file request, framing or content mismatch"
                    )
                signatures = current
            assert sorted(p.name for p in root.iterdir()) == sorted(
                [str(i) for i in range(len(jobs))] + ["trace.json"]
            )
            print(
                json.dumps(
                    dict(
                        mode=mode,
                        round=n + 1,
                        jobs=len(jobs),
                        bytes=sum(j["size"] for j in jobs),
                        rustProfile="release" if args.release else "test",
                        **results,
                    )
                ),
                flush=True,
            )


def main():
    if not __debug__ or os.name != "nt":
        raise SystemExit("Windows and assertions are required.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("modes", nargs="*", metavar="MODE", help=", ".join(KINDS))
    parser.add_argument("--release", action="store_true")
    parser.add_argument(
        "--compare-buffered",
        action="store_true",
        help="also measure the original Rust in-memory download API",
    )
    parser.add_argument("--rounds", type=int, default=1)
    args = parser.parse_args()
    if not 1 <= args.rounds <= 20 or any(mode not in KINDS for mode in args.modes):
        parser.error("expected 1–20 rounds and modes: " + ", ".join(KINDS))
    built = rust_test(args.release)
    check_hash = digest(built)
    with tempfile.TemporaryDirectory(prefix="hu-file-client-") as tmp:
        binary = Path(shutil.copyfile(built, Path(tmp) / built.name))
        assert digest(binary) == check_hash
        for mode in args.modes or KINDS:
            compare(mode, binary, args)
            assert digest(binary) == check_hash


if __name__ == "__main__":
    main()
