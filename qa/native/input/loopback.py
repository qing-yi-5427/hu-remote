"""Compare encrypted Studio input from v0.3.5 JS and the native Windows viewer.

All scenarios run in-process with synthetic events. The only network endpoint is
the disposable fixture on IPv4 loopback. The clipboard request between frames is
a round-trip barrier, always serviced in memory by the peer. No system clipboard,
window, system input queue, GPU, MAC address or production settings are involved.
"""

import argparse
import hashlib
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "android" / "tests"))
from hp_fixture import HighPerformance, Link, stream_units
from mac_fixture import SIZE, Session, check, client_message

HD = (1920, 1080)
UHD = (3840, 2160)
LOCAL = "127.0.0.1"


def keypad_rows():
    # The browser uses key/code/location through DOMKeyTable. The Rust
    # projection uses independent Windows VK, scan and E0 flags plus egui
    # events. No expected keysym is included in this trace.
    def tap(code, key, vk, scan=0, extended=False):
        return [
            ["location", code, key, vk, down, scan, extended] for down in (True, False)
        ]

    rows = []
    for n in range(10):
        main = tap("Digit" + str(n), str(n), 0x30 + n, 0x02 + (n - 1) % 10)
        pad = tap("Numpad" + str(n), str(n), 0x60 + n)
        # Holding both rows checks that a shared logical Key is not
        # treated as a repeat and does not overwrite the release slot.
        rows += [main[0], pad[0], main[1], pad[1]]
    for key, vk, scan, physical in [
        ("Home", 0x24, 0x47, "7"),
        ("ArrowUp", 0x26, 0x48, "8"),
        ("PageUp", 0x21, 0x49, "9"),
        ("ArrowLeft", 0x25, 0x4B, "4"),
        ("ArrowRight", 0x27, 0x4D, "6"),
        ("End", 0x23, 0x4F, "1"),
        ("ArrowDown", 0x28, 0x50, "2"),
        ("PageDown", 0x22, 0x51, "3"),
        ("Insert", 0x2D, 0x52, "0"),
        ("Delete", 0x2E, 0x53, "Decimal"),
    ]:
        rows += tap("Numpad" + physical, key, vk, scan)
        rows += tap(key, key, vk, scan, True)
    rows += tap("Enter", "Enter", 13, 0x1C)
    rows += tap("NumpadEnter", "Enter", 13, 0x1C, True)
    rows += tap("Numpad5", "Clear", 12, 0x4C)
    for op, key, vk in [
        ("Multiply", "*", 0x6A),
        ("Add", "+", 0x6B),
        ("Comma", ",", 0x6C),
        ("Subtract", "-", 0x6D),
        ("Decimal", ".", 0x6E),
        ("Decimal", ",", 0x6E),
        ("Divide", "/", 0x6F),
        ("Equal", "=", 0x92),
    ]:
        rows += tap("Numpad" + op, key, vk, 0, op == "Divide")
    for key, vk in [
        ("Select", 0x29),
        ("Execute", 0x2B),
        ("BrowserBack", 0xA6),
        ("BrowserForward", 0xA7),
        ("BrowserRefresh", 0xA8),
        ("BrowserStop", 0xA9),
        ("BrowserSearch", 0xAA),
        ("BrowserFavorites", 0xAB),
        ("BrowserHome", 0xAC),
        ("LaunchMail", 0xB4),
        ("LaunchMediaPlayer", 0xB5),
        ("LaunchApplication1", 0xB6),
        ("LaunchApplication2", 0xB7),
    ]:
        rows += tap(key, key, vk, 0, True)
    ctrl = [["key", "ControlLeft", 17, 0, d] for d in (True, False)]
    star = tap("NumpadMultiply", "*", 0x6A)
    rows += [ctrl[0], star[0], ctrl[1], star[1]]
    rows += [ctrl[0], star[0], star[1], ctrl[1]]
    assert len(rows) == 136
    return rows


def cases(size, original_sample=False):
    w, h = size
    result = []

    def scene(name, rows, *, scale=1, dpi=1, crop=None, **kw):
        result.append(
            dict(
                name=name,
                scale=scale,
                dpi=dpi,
                crop=crop or [0, 0, w, h],
                rows=rows,
                **kw,
            )
        )

    for factor, dpi in [(1, 1), (0.5, 1), (0.25, 1.5), (0.75, 1.25), (1.25, 2), (2, 1)]:
        x, y = w * factor, h * factor
        # The move outside the canvas belongs to a current drag. It must
        # clamp and release rather than being ignored or wrapping to u16.
        scene(
            f"drag-{factor}-{dpi}",
            [
                ["move", 0, 0],
                ["move", 21, 17],
                ["down", 1, 21, 17],
                ["move", 127, 85],
                ["move", -25, y + 12],
                ["move", x + 12, y + 12],
                ["up", 1, x + 12, y + 12],
                ["move", x / 2, y / 2],
                ["down", 2, 47, 77],
                ["down", 4, 47, 77],
                ["move", x - 3, y - 3],
                ["up", 2, x - 3, y - 3],
                ["up", 4, x - 3, y - 3],
                ["wheel", 0.25, -3.75, 0, 13, 51],
                ["wheel", 2.5, -1, 1, 71, 32],
                ["wheel", 0, 2, 2, 51, 23],
                ["move", x - 1, y - 1],
                ["down", 1, x - 1, y - 1],
                ["up", 1, x - 1, y - 1],
            ],
            scale=factor,
            dpi=dpi,
        )
    scene(
        "cropped",
        [
            ["move", 13, 14],
            ["down", 2, 21, 56],
            ["move", 212, 216],
            ["move", -8, -9],
            ["move", 790, 650],
            ["up", 2, 790, 650],
            ["wheel", -1.5, 1, 1, 41, 43],
        ],
        crop=[102, 48, 480, 300],
        scale=1.25,
        dpi=1.5,
    )
    for scale, dpi in [(1, 1), (0.5, 2), (1.25, 1.5)]:
        scene(
            f"relative-{scale}-{dpi}",
            [
                ["relative", 9, -8],
                ["down", 1, -10, -10],
                ["relative", -65, -18],
                ["relative", 83, 50],
                ["down", 2, -10, -10],
                ["relative", 11, -6],
                ["up", 1, -10, -10],
                ["up", 2, -10, -10],
                ["relative", 4800, -3300],
                ["down", 4, 0, 0],
                ["relative", -7800, 6600],
                ["unlock"],
            ],
            scale=scale,
            dpi=dpi,
            locked=True,
        )
    scene(
        "keyboard-pointer",
        [
            ["arrow", "ArrowLeft", True],
            ["arrow", "ArrowLeft", False],
            ["arrow", "ArrowUp", True],
            ["arrow", "ArrowUp", True, True],
            ["arrow", "ArrowUp", False],
            ["arrow", "Enter", True],
            ["arrow", "Enter", False],
            ["arrow", "ArrowDown", True],
            ["arrow", "ArrowDown", False],
            ["arrow", "ArrowRight", True],
            ["arrow", "ArrowRight", False],
            ["arrow", "Enter", True],
            ["arrow", "Enter", True, True],
            ["arrow", "Enter", False, False, 600],
        ],
        keyboard=True,
        scale=0.5,
        dpi=2,
    )

    if not original_sample:
        scene("keypad", keypad_rows())

    # A physical key row specifies its browser code, Windows VK, symbol
    # visible to noVNC, direction and optional repeated-down flag. Both
    # clients see the same LED transitions and modifier ordering.
    def tap(code, vk, sym):
        return [["key", code, vk, sym, down] for down in [True, False]]

    caps = tap("CapsLock", 20, 0xFFE5)
    shift = tap("ShiftLeft", 16, 0xFFE1)
    a = tap("KeyA", 65, 97)
    for passthrough in [False, True]:
        scene(
            f"caps-{passthrough}",
            [
                *caps,
                *tap("KeyA", 65, 65),
                shift[0],
                *tap("KeyB", 66, 98),
                shift[1],
                *caps,
                a[0],
                *caps,
                a[1],
                *tap("KeyZ", 90, 90),
                *caps,
                shift[0],
                *caps,
                shift[1],
                *caps,
                *tap("Space", 32, 32),
            ],
            passthrough=passthrough,
        )
    for layout in ["cmo", "com", "mco", "moc", "ocm", "omc"]:
        rows = []
        for name, vk in [
            ("ControlLeft", 17),
            ("ControlRight", 17),
            ("MetaLeft", 91),
            ("MetaRight", 92),
            ("AltLeft", 18),
            ("AltRight", 18),
        ]:
            down, up = tap(name, vk, 0)
            rows += [down, [*down, True], *a, up]
        scene("layout-" + layout, rows, layout=layout)
    scene(
        "repeat",
        [
            a[0],
            [*a[0], True],
            [*a[0], True],
            a[1],
            *tap("ArrowLeft", 37, 0xFF51),
            *tap("PageDown", 34, 0xFF56),
            *tap("F2", 113, 0xFFBF),
            *tap("Tab", 9, 0xFF09),
            *tap("Enter", 13, 0xFF0D),
            *tap("Escape", 27, 0xFF1B),
        ],
    )
    # Each group is delivered as a single egui frame in the Rust client.
    # In particular mac_cmd is absent from egui on Windows even when
    # a whole Win+letter chord occurs before the next repaint.
    left = tap("MetaLeft", 91, 0)
    right = tap("MetaRight", 92, 0)
    ctrl = tap("ControlLeft", 17, 0)
    option = tap("AltLeft", 18, 0)
    scene(
        "fast-keys",
        [
            ["burst", left[0], *a, left[1]],
            ["burst", right[0], *a, right[1]],
            ["burst", ctrl[0], *a, ctrl[1]],
            ["burst", option[0], *a, option[1]],
            ["burst", *a, *caps, *tap("KeyB", 66, 66), *caps],
            ["burst", caps[0], [*caps[0], True], caps[1], *caps],
            ["burst", *tap("ScrollLock", 145, 0xFF14), *tap("PrintScreen", 44, 0xFF61)],
            ["burst", *tap("KeyN", 78, 0x1004F60), *tap("KeyE", 69, 0x101F642)],
        ],
    )
    scene(
        "extra-buttons",
        [
            ["down", 8, 21, 14],
            ["up", 8, 21, 14],
            ["down", 16, 55, 83],
            ["up", 16, 55, 83],
            ["down", 1, 21, 23],
            ["down", 8, 21, 23],
            ["move", 33, 31],
            ["up", 8, 33, 31],
            ["up", 1, 33, 31],
        ],
    )
    scene(
        "altgr",
        [
            ["altgr", True],
            *tap("KeyQ", 81, 64),
            ["altgr", False],
            *tap("KeyQ", 81, 113),
        ],
    )
    return result


class Capture:
    """Only compare known synthetic events after authenticated negotiation."""

    def dispatch(self, message):
        tag = message[0]
        if tag in (4, 5, 23, 255):
            check(
                self.stats["encrypted"] and self.stats["authenticated"], "early input"
            )
            self.pending.append(bytes(message))
        if tag == 11:
            self.frames.append(tuple(self.pending))
            self.pending.clear()
        super().dispatch(message)


class Rfb(Capture, Session):
    pass


class Hp(Capture, HighPerformance):
    def login(self):
        super().login()
        if self.preselected:
            # The legacy client requested only screen geometry in the
            # clear setup. The native client also protects that request.
            check(self.stats.get("control") == 0, "did not start as observer")
            if self.native:
                check(not self.stats.get("virtualRequest"), "early virtual request")
                check(
                    client_message(self.read)[0] == 29,
                    "missing encrypted virtual request",
                )
                self.stats.update(virtualRequest=True, virtual=True)
            else:
                check(self.stats.get("virtualRequest"), "missing virtual request")

    def dispatch(self, message):
        if self.preselected:
            check(message[0] != 29, "duplicate virtual request")
            if message[0] in (4, 5, 11, 23, 255):
                check(self.stats.get("control") == 1, "input before virtual reveal")
        super().dispatch(message)


def rust_test(release):
    # Build once, before opening sockets, so compilation and changing
    # workspace artifacts never become part of the alternating runs.
    args = [
        "cargo",
        "test",
        "--locked",
        "-p",
        "ard-desktop",
        "--bin",
        "hu-remote",
        "--no-default-features",
        "--no-run",
        "--message-format=json-render-diagnostics",
        *(["--release"] if release else []),
    ]
    build = subprocess.run(
        args, cwd=ROOT, check=True, stdout=subprocess.PIPE, timeout=900
    )
    artifacts = [json.loads(line) for line in build.stdout.splitlines()]
    (path,) = [
        Path(entry["executable"])
        for entry in artifacts
        if entry.get("reason") == "compiler-artifact"
        and entry["target"]["name"] == "hu-remote"
        and entry["profile"].get("test")
        and entry["executable"]
    ]
    return path


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def run(client, size, trace, steps, key, binary, mode):
    hp = size != SIZE
    stripes = 4 if size == UHD else 1
    media = {stripes: stream_units(size, stripes)} if hp else {}
    frames, pending, stats = [], [], {}
    link = Link(None) if hp else None
    try:
        with socket.socket() as listener:
            if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            listener.bind((LOCAL, 0))
            listener.listen(1)

            def serve():
                conn, addr = listener.accept()
                with conn:
                    assert addr[0] == LOCAL
                    conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    args = (conn, key, lambda: None)
                    peer = (
                        Hp(*args, link, size, media, 45, stripes) if hp else Rfb(*args)
                    )
                    peer.preselected = mode == "media"
                    peer.native = client == "rust"
                    peer.frames, peer.pending = frames, pending
                    peer.run()
                    stats.update(peer.stats)

            worker = threading.Thread(target=serve, daemon=True)
            worker.start()
            env = dict(
                os.environ,
                HU_INPUT_PEER=str(listener.getsockname()[1]),
                HU_INPUT_TRACE=str(trace),
            )
            if hp:
                env["HU_INPUT_PORTS"] = ",".join(map(str, link.ports))
            if client == "js":
                argv = ["node", str(Path(__file__).with_name("baseline.mjs"))]
            else:
                argv = [
                    str(binary),
                    "input::loopback::encrypted",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                ]
            result = subprocess.run(
                argv,
                cwd=ROOT,
                env=env,
                stdout=subprocess.PIPE,
                timeout=45,
                check=False,
            )
            output = result.stdout.decode("utf-8", errors="replace").splitlines()
            samples = [
                json.loads(line[9:]) for line in output if line.startswith("INPUT_NS=")
            ]
            if result.returncode:
                worker.join(1)
                print("\n".join(output[-14:]))
                print(
                    {
                        k: stats.get(k)
                        for k in (
                            "phase",
                            "error",
                            "authenticated",
                            "encrypted",
                            "requestedStripes",
                            "videoPackets",
                            "videoFeedback",
                        )
                    }
                )
                raise SystemExit(f"{client} failed ({result.returncode})")
            worker.join(10)
            assert not worker.is_alive(), "fixture teardown"
    finally:
        if link:
            link.close()
    assert (
        stats.get("authenticated") and stats["encrypted"] and not stats.get("error")
    ), stats
    assert not pending and len(frames) == len(steps) + 1, (
        client,
        len(frames),
        len(steps),
        len(pending),
    )
    # The first round trip starts after the display is ready. No startup
    # operation may leave a button or key asserted.
    assert all(msg[0] == 5 and msg[1] == 0 for msg in frames[0]), frames[0]
    assert stats["virtual"] == (mode != "rfb"), stats
    assert stats["outOfBounds"] == stats["buttons"] == stats["held"] == 0, stats
    assert (stats["keys"], stats["pointers"] - len(frames[0]), stats["gestures"]) == (
        266 + (136 if any(name == "keypad" for name, _, _ in steps) else 0),
        156,
        38,
    ), stats
    if hp:
        assert (
            stats["stripes"] == stripes
            and stats["videoFeedback"]
            and not stats["rejectedFeedback"]
        ), stats
        assert stats["workerStopped"] and not stats.get("mediaClosed"), stats
    print(
        client,
        " ".join(
            f"{k}={stats[k]}"
            for k in (
                "encryptedRecords",
                "keys",
                "pointers",
                "gestures",
                "held",
                "buttons",
                "outOfBounds",
                "stripes",
                "videoFeedback",
            )
            if k in stats
        ),
    )
    assert len(samples) == 1 and len(samples[0]) == len(steps), "missing timing data"
    return frames[1:], [
        ns for ns, frame in zip(samples[0], frames[1:], strict=True) if frame
    ]


def percentiles(samples):
    values = sorted(samples)
    return {
        f"p{p}": round(values[(len(values) * p - 1) // 100] / 1000000, 4)
        for p in (50, 95, 99)
    }


def compare(mode, rounds, release, binary, original_sample=False):
    size = {"rfb": SIZE, "virtual": SIZE, "hp": HD, "media": HD, "4k": UHD}[mode]
    virtual = mode != "rfb"
    scenes = cases(size, original_sample)
    steps = [
        (scene["name"], i, step)
        for scene in scenes
        for i, step in enumerate(scene["rows"])
    ]
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    with tempfile.TemporaryDirectory(prefix="hu-input-") as tmp:
        path = Path(tmp) / "scene.json"
        path.write_text(
            json.dumps(
                {
                    "size": size,
                    "hp": size != SIZE,
                    "virtualLogin": virtual,
                    "mediaOnly": mode == "media",
                    "scenes": scenes,
                }
            ),
            encoding="utf-8",
        )
        clients = ("js", "rust")
        timing = {name: [] for name in clients}
        for i in range(rounds):
            outputs = {}
            for name in clients if i % 2 == 0 else clients[::-1]:
                outputs[name], samples = run(name, size, path, steps, key, binary, mode)
                timing[name].extend(samples)
            old, new = (outputs[name] for name in clients)
            check_match(steps, old, new)
    print(
        json.dumps(
            {
                "mode": mode,
                "size": size,
                "rustProfile": "release" if release else "test",
                "scenes": len(scenes),
                "stepsPerRound": len(steps),
                "messagesPerRound": sum(map(len, old)),
                "sha256": hashlib.sha256(
                    b"".join(msg for frame in old for msg in frame)
                ).hexdigest(),
                "rounds": rounds,
                "barriersWithInput": len(timing["js"]),
                "syntheticRttMs": {
                    name: percentiles(samples) for name, samples in timing.items()
                },
            }
        )
    )


def check_match(steps, old, new):
    differences = [
        (step, [m.hex() for m in left], [m.hex() for m in right])
        for step, left, right in zip(steps, old, new, strict=True)
        if left != right
    ]
    if differences:
        for difference in differences[:30]:
            print(difference)
        raise SystemExit(
            f"{len(differences)} mismatched encrypted input steps of {len(steps)}"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "modes",
        nargs="*",
        metavar="MODE",
        help="rfb, virtual, hp, media, 4k (defaults to rfb + hp)",
    )
    parser.add_argument(
        "--release", action="store_true", help="use the optimized Rust test binary"
    )
    parser.add_argument(
        "--rounds", type=int, default=1, help="repeat each pair, alternating AB and BA"
    )
    parser.add_argument(
        "--original-sample",
        action="store_true",
        help="repeat the original 442-step timing corpus without the new keypad cases",
    )
    args = parser.parse_args()
    if not 1 <= args.rounds <= 100:
        parser.error("expected 1–100 rounds")
    modes = args.modes or ["rfb", "hp"]
    if any(mode not in ("rfb", "virtual", "hp", "media", "4k") for mode in modes):
        parser.error("expected rfb, virtual, hp, media or 4k")
    test_binary = rust_test(args.release)
    checksum = digest(test_binary)
    for mode in modes:
        compare(mode, args.rounds, args.release, test_binary, args.original_sample)
        assert digest(test_binary) == checksum, (
            "Rust test binary changed during measurement"
        )
