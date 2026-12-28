"""Measure synthetic event-to-decoded-frame and clipboard latency over ARD.

Only IPv4 loopback TCP sockets and private test data are used. Both clients
must parse the expected marker and its inverse from a complete RAW update.
No frame completion is inferred from server writes or clipboard notifications.
"""

import argparse
import itertools
import json
import os
import random
import shutil
import socket
import struct
import subprocess
import tempfile
import threading
import time
import zlib
from contextlib import contextmanager
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa
from loopback import LOCAL, ROOT, SIZE, Session, check, digest, percentiles, rust_test
from mac_fixture import TEXT_UTI, numbered_motion, pasteboard, unpack_clipboard

# (action, nominal periodic rate or zero for immediate echo, length/side)
WORKLOADS = {
    "key": ("key", 0, 0),
    "click": ("click", 0, 0),
    "key60": ("key", 60, 0),
    "key120": ("key", 120, 0),
    "phase60": ("key", 60, 0),
    "phase120": ("key", 120, 0),
    "text4k": ("text", 0, 4096),
    "text1m": ("text", 0, 1024 * 1024),
    "notes64k": ("text", 0, 65536),
    "random1m": ("text", 0, 1024 * 1024),
    "png128": ("image", 0, 128),
    "png512": ("image", 0, 512),
}


def make_png(side, seed):
    """Pure synthetic RGBA pixels. No image, file or device captures."""

    def chunk(name, body):
        return (
            struct.pack(">I", len(body))
            + name
            + body
            + struct.pack(">I", zlib.crc32(name + body))
        )

    rng = random.Random(1000 + seed)
    raster = b"".join(b"\0" + rng.randbytes(side * 4) for _ in range(side))
    header = struct.pack(">IIBBBBB", side, side, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raster))
        + chunk(b"IEND", b"")
    )


def make_text(length, seed):
    sample = f"Hu Remote {seed}　合成剪贴板测试\n模拟数据 ⌘🌙\n".encode()
    repeats, pad = divmod(length, len(sample))
    return sample * repeats + b"x" * pad


def make_notes(length, seed):
    """Synthetic bilingual build notes with varied terms, numbers and dates."""
    rng = random.Random(4000 + seed)
    subjects = ("界面设计", "消息历史", "数据传输", "登录权限", "同步进度", "渲染质量")
    verbs = ("重新测试", "增加说明", "等待复核", "修正异常", "检查状态", "已完成")
    words = [
        "updated",
        "test",
        "overlay",
        "icons",
        "scroll",
        "display",
        "transfer",
        "access",
        "login",
        "profile",
        "report",
        "reuse",
    ]
    output = bytearray()
    while len(output) < length:
        line = (
            f"2026-{rng.randint(1, 12):02}-{rng.randint(1, 28):02}　"
            f"{rng.choice(subjects)} · {rng.choice(verbs)}。 "
            f"{' '.join(rng.sample(words, 4))} #{rng.randrange(10000)}.\n"
        ).encode()
        if len(output) + len(line) > length:
            break
        output.extend(line)
    return bytes(output).ljust(length, b" ")


def make_random(length, seed):
    """High-entropy printable ASCII. PNG cases cover uncompressible bytes."""
    rng = random.Random(7000 + seed)
    return bytes(rng.choices(range(32, 127), k=length))


class Echo(Session):
    def configure(self, kind, fps, count, payloads, fault):
        self.fault = fault
        self.kind = kind
        self.fps = fps
        self.expected = count
        self.pending = None
        self.sent = 0
        self.returned = 0
        self.payloads = payloads
        # Identical prepacked responses for both clients. The peer still
        # decompresses and checks every received byte before acknowledging.
        self.replies = [
            pasteboard(p) if kind == "text" else pasteboard(None, (b"public.png", p))
            for p in payloads
        ]
        self.barriers = 0
        self.started = False
        self.upload_wire = 0
        self.download_wire = 0

    def frame(self):
        if not self.started:
            self.started = True
            super().frame()
            self.tiles = (
                []
                if self.fps
                else [numbered_motion(i, self.pixel_format) for i in range(128)]
            )

            if self.fault == "skip":
                self.tiles[1] = self.tiles[2]
            elif self.fault == "inverse":
                # Break only one end of the complementary first guard pair.
                tile = bytearray(self.tiles[1])
                offset = 4 + 12 + (40 * 256 + 8) * 4
                assert tile[offset : offset + 3] == bytes([241]) * 3
                tile[offset : offset + 3] = bytes([16]) * 3
                self.tiles[1] = bytes(tile)

    def advance(self):
        check(self.sent < self.expected and self.barriers == 1, "unexpected input")
        self.sent += 1
        if self.tiles:
            self.send(self.tiles[self.sent % 128])
        else:
            # mac_fixture.Session.motion(echo_keys=True) stamps the cumulative
            # count on the next ordinary refresh, without inserting a frame.
            check(self.stats["keyDown"] == self.sent, "wrong marker sequence")

    def key_event(self, message):
        check(
            self.kind == "key"
            and message[0] == 4
            and int.from_bytes(message[4:8], "big") == 97,
            "unexpected key",
        )
        down = message[1]
        check(down == int(not self.held), "unpaired key")
        super().key_event(message)
        if down:
            self.advance()

    def pointer(self, message):
        check(self.kind == "click" and len(message) == 6, "unexpected pointer")
        mask, x, y = struct.unpack_from(">BHH", message, 1)
        check(
            (x, y) == (53, 79) and mask == int(not self.stats["buttons"]),
            "unpaired click",
        )
        self.stats["buttons"] = mask
        self.stats["pointers"] += 1
        if mask:
            self.advance()

    def dispatch(self, message):
        check(self.stats["encrypted"] and self.stats["authenticated"], "early input")
        if message[0] == 31:
            check(self.payloads and self.pending is None, "overlapping clipboard sends")
            uti, value = unpack_clipboard(message)
            check(
                uti == (TEXT_UTI if self.kind == "text" else b"public.png"),
                "clipboard type",
            )
            index = self.sent % 2
            check(value == self.payloads[index], "incorrect clipboard data")
            self.pending = index
            self.upload_wire += len(message)
            self.advance()
            return
        if message[0] == 11:
            if self.payloads and self.barriers:
                check(self.pending is not None, "read without a verified send")
                reply = self.replies[self.pending]
                self.download_wire += len(reply)
                self.send(reply)
                self.pending = None
                self.returned += 1
                return
            self.barriers += 1
            check(
                self.barriers == 1
                or (
                    not self.payloads
                    and self.barriers == 2
                    and self.sent == self.expected
                ),
                "unexpected barrier",
            )
        super().dispatch(message)

    def verify(self):
        assert (
            self.stats["authenticated"]
            and self.stats["encrypted"]
            and not self.stats.get("error")
        ), self.stats
        assert (
            self.sent == self.expected and not self.held and not self.stats["buttons"]
        )
        assert self.stats["keys"] == (self.sent * 2 if self.kind == "key" else 0)
        assert self.stats["pointers"] == (self.sent * 2 if self.kind == "click" else 0)
        if self.payloads:
            assert (
                self.barriers == 1
                and self.pending is None
                and self.returned == self.sent
            )
        else:
            assert self.barriers == 2
        if self.fps:
            assert self.stats["motionKeyEcho"] and self.stats["motionRate"] == self.fps


@contextmanager
def local_listener():
    with socket.socket() as listener:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        listener.bind((LOCAL, 0))
        listener.listen(1)
        yield listener


@contextmanager
def scheduler(work):
    """Same pause timer for both clients, outside every measured interval.

    On Windows a 1 ms Node timeout can take ~16 ms. A second local socket
    carries only one byte per nonzero wait, never events or acknowledgments.
    """
    pauses = work["pauseMs"]
    if not any(pauses):
        yield "0"
        return
    with local_listener() as listener:
        done = threading.Event()

        def serve():
            conn, addr = listener.accept()
            with conn:
                assert addr[0] == LOCAL
                conn.settimeout(15)
                conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                for i in range(work["warmup"] + work["samples"]):
                    ms = pauses[i % len(pauses)]
                    if ms:
                        token = bytes([ms])
                        assert conn.recv(1) == token
                        time.sleep(ms / 1000)
                        conn.sendall(token)
                done.set()

        worker = threading.Thread(target=serve, daemon=True)
        worker.start()
        yield str(listener.getsockname()[1])
        worker.join(5)
        assert done.is_set(), "missing scheduled pauses"


def run(client, binary, key, trace, work, payloads, fault=None):
    peer = None
    count = work["samples"] + work["warmup"]
    timing = {}
    with local_listener() as listener, scheduler(work) as schedule:

        def serve():
            nonlocal peer
            conn, addr = listener.accept()
            with conn:
                assert addr[0] == LOCAL
                conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                peer = Echo(conn, key, lambda: None)
                peer.configure(work["kind"], work["fps"], count, payloads, fault)
                peer.run(
                    motion_fps=work["fps"],
                    motion_numbered=True,
                    echo_keys=True,
                    timing=timing,
                )

        worker = threading.Thread(target=serve, daemon=True)
        worker.start()
        env = dict(
            os.environ,
            HU_INPUT_TRACE=str(trace),
            HU_INPUT_PEER=str(listener.getsockname()[1]),
            HU_INPUT_SCHEDULE=schedule,
        )
        argv = (
            ["node", str(Path(__file__).with_name("baseline.mjs"))]
            if client == "js"
            else [
                str(binary),
                "input::loopback::echo::measured",
                "--exact",
                "--ignored",
                "--nocapture",
            ]
        )
        result = subprocess.run(
            argv,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE if fault else None,
            timeout=max(45, count // 3),
            check=False,
        )
        worker.join(5)
        lines = result.stdout.decode("utf-8", errors="replace").splitlines()
        if fault:
            expected = (
                b"unrelated or skipped frame"
                if fault == "skip"
                else (b"invalid marker band" if client == "js" else b"inverted marker")
            )
            assert peer and not worker.is_alive() and peer.sent == 1
            assert result.returncode and expected in result.stderr, (
                fault,
                client,
                result.stderr[-500:],
            )
            assert b"ECHO_NS=" not in result.stdout
            return None
        if result.returncode:
            print("\n".join(lines[-12:]))
            if peer:
                print(
                    {
                        k: peer.stats.get(k)
                        for k in ("phase", "error", "encrypted", "keys", "pointers")
                    }
                )
            raise SystemExit(f"{client} failed ({result.returncode})")
        assert peer and not worker.is_alive(), "missing peer shutdown"
        peer.verify()
        (summary,) = [
            json.loads(line[8:]) for line in lines if line.startswith("ECHO_NS=")
        ]
        assert len(summary["markerNs"]) == work["samples"]
        assert len(summary["readNs"]) == (work["samples"] if payloads else 0)
        assert all(t > 0 for t in summary["markerNs"] + summary["readNs"])
        waits = [
            work["pauseMs"][i % len(work["pauseMs"])]
            for i in range(work["warmup"], count)
        ]
        assert len(summary["pauseNs"]) == work["samples"]
        summary["pauseNs"] = [
            t - n * 1000000 for t, n in zip(summary["pauseNs"], waits, strict=True) if n
        ]
        assert all(t >= 0 for t in summary["pauseNs"]), "early pause wakeup"
        return summary, (peer.upload_wire, peer.download_wire), timing.get("tape", [])


def compare(mode, binary, args):
    kind, fps, size = WORKLOADS[mode]
    transfer = kind in ("text", "image")
    work = {
        "kind": kind,
        "fps": fps,
        "warmup": 4 if transfer else 12,
        "samples": args.clipboard if transfer else args.events,
    }
    # Without a pause this is a closed-loop request after every response.
    # Vary the inter-event delay to also sample different refresh phases.
    work["pauseMs"] = (
        [((13 * i) % 17) * 1000 // (17 * fps) for i in range(17)]
        if mode.startswith("phase")
        else [0]
    )
    payloads = []
    if transfer:
        generate = {"notes64k": make_notes, "random1m": make_random}.get(
            mode, make_text if kind == "text" else make_png
        )
        payloads = [generate(size, n) for n in (0, 1)]
        assert payloads[0] != payloads[1]
    clients = ("js", "rust")
    times = {
        client: {"markerNs": [], "readNs": [], "pauseNs": []} for client in clients
    }
    wire = {}
    source = {
        c: {"sent": 0, "skippedSlots": 0, "truncated": False, "intervals": []}
        for c in clients
    }
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    with tempfile.TemporaryDirectory(prefix="hu-echo-") as tmp:
        trace = Path(tmp) / "echo.json"
        trace.write_text(
            json.dumps(
                {
                    "size": SIZE,
                    "virtualLogin": False,
                    "mediaOnly": False,
                    "hp": False,
                    "echo": work,
                    "scenes": [],
                }
            ),
            encoding="utf-8",
        )
        for n, data in enumerate(payloads):
            (Path(tmp) / f"payload-{n}").write_bytes(data)
        if args.check_markers and mode == "key":
            for fault in ("inverse", "skip"):
                for client in clients:
                    run(client, binary, key, trace, work, payloads, fault)
            print(json.dumps({"expectedMarkerRejections": 4}), flush=True)
        for i in range(args.rounds):
            for client in clients if i % 2 == 0 else clients[::-1]:
                samples, totals, tape = run(client, binary, key, trace, work, payloads)
                if fps:
                    assert tape, "fixture did not record any sends"
                    stats = source[client]
                    stats["sent"] += len(tape)
                    stats["skippedSlots"] += tape[-1][0] + 1 - len(tape)
                    stats["truncated"] |= len(tape) >= 7200
                    stats["intervals"].extend(
                        b[2] - a[2] for a, b in itertools.pairwise(tape)
                    )
                for name, series in samples.items():
                    times[client][name].extend(series)
                assert wire.setdefault(client, totals) == totals
    report = {
        "workload": mode,
        "rustProfile": "release" if args.release else "test",
        "samplesPerClient": args.rounds * work["samples"],
        "warmupPerRound": work["warmup"],
        "rounds": args.rounds,
        "verifiedMarkerMs": {c: percentiles(times[c]["markerNs"]) for c in clients},
    }
    if fps:
        for stats in source.values():
            stats["intervalMs"] = percentiles(stats.pop("intervals"))
        report["sourceWithWarmup"] = source
        report["pauseMs"] = work["pauseMs"]
        if times["js"]["pauseNs"]:
            report["nonzeroPauseOverheadMs"] = {
                c: percentiles(times[c]["pauseNs"]) for c in clients
            }
    if transfer:
        report["payloadBytes"] = list(map(len, payloads))
        report["verifiedReadMs"] = {c: percentiles(times[c]["readNs"]) for c in clients}
        report["pasteboardWirePerRoundWithWarmup"] = wire
    print(json.dumps(report), flush=True)


def main():
    if not __debug__:
        raise SystemExit("Run without -O to enable all verification checks.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("modes", nargs="*", metavar="MODE", help=", ".join(WORKLOADS))
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--events", type=int, default=128)
    parser.add_argument("--clipboard", type=int, default=32)
    parser.add_argument("--release", action="store_true")
    parser.add_argument(
        "--check-markers",
        action="store_true",
        help="also require both clients to reject a corrupted and a skipped marker",
    )
    args = parser.parse_args()
    if (
        not 1 <= args.rounds <= 100
        or not 1 <= args.events <= 10000
        or not 1 <= args.clipboard <= 10000
    ):
        parser.error("expected 1–100 rounds and 1–10000 samples")
    if any(name not in WORKLOADS for name in args.modes):
        parser.error("expected " + ", ".join(WORKLOADS))
    if args.check_markers and args.modes and "key" not in args.modes:
        parser.error("--check-markers needs the key scenario")
    built = rust_test(args.release)
    checksum = digest(built)
    with tempfile.TemporaryDirectory(prefix="hu-echo-client-") as tmp:
        binary = Path(shutil.copyfile(built, Path(tmp) / built.name))
        assert digest(binary) == checksum, "test binary changed during copy"
        for mode in args.modes or WORKLOADS:
            compare(mode, binary, args)
            assert digest(binary) == checksum, "test binary changed during measurement"


if __name__ == "__main__":
    main()
