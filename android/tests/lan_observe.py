"""Run the pinned read-only Android QA instrument. Requires a dedicated offline AVD.

Always rehearse --fixture and --fixture --mismatch-pin first. Real observations
use a previously trusted Windows endpoint, one private LAN address and a
two-line UTF-8 account file outside the checkout. Only the operator with
permission for that target should run the live form. No credentials on argv.
"""

import argparse
import base64
import hashlib
import ipaddress
import json
import os
import re
import secrets
import shlex
import socket
import subprocess
import time
from contextlib import ExitStack, contextmanager, nullcontext
from pathlib import Path

if __package__:
    from . import hp_surface, lan_forward, probe, process_metrics
else:
    import hp_surface
    import lan_forward
    import probe
    import process_metrics

ROOT = Path(__file__).resolve().parents[2]
BUILD = ROOT / "android/app/build"
TARGET = "top.qyvega.hu.nativeqa.debug"
OBSERVER = TARGET + ".observe"
RUNNER = OBSERVER + "/top.qyvega.hu.LanObserve"
APKS = {
    TARGET: BUILD / "native/outputs/apk/debug/app-debug.apk",
    OBSERVER: BUILD / "native/outputs/hu-lan-observer-debug.apk",
}
STAGES = {
    "isolation",
    "pipe",
    "route",
    "activity",
    "tunnel",
    "login",
    "desktop",
    "video",
    "sample",
    "verify",
    "release",
    "done",
}
BOOLEANS = {
    "streaming",
    "sampleVisible",
    "nativeSrtp",
    "encrypted",
    "hardware",
    "lowLatency",
    "planarHevc",
    "directLayer",
    "forwardingFailed",
    "resizing",
    "activeCadence",
    "parallelHevc",
    "planeSlots",
    "passed",
}
NUMBERS = {
    "sampleMs",
    "interruptedAfterMs",
    "failureCode",
    "failureMs",
    "releaseMs",
    "mediaThreads",
    "releaseErrors",
    "videoStarts",
    "videoEnds",
    "holdReason",
    "holdMs",
    "holds",
    "mediaStops",
    "videoState",
    "spreadCount",
    "spreadMaxUs",
    "lateStripes",
    "supersededOutputs",
    "authMs",
    "firstMs",
    "displays",
    "renders",
    "width",
    "height",
    "stripes",
    "commits",
    "submitted",
    "decoded",
    "updates",
    "videoChanges",
    "audioFrames",
    "audioConcealed",
    "audioErrors",
    "decoderErrors",
    "decoderFailure",
    "payloadType",
    "referenceOnly",
    "catchUps",
    "audioSenderReports",
    "videoSenderReports",
    "correlatedAudio",
    "correlatedVideo",
    "peakPending",
    "assemblyStalls",
    "rejected",
    "beforeKey",
    "keyPictures",
    "assemblySkipped",
    "packetToCommitP50Ms",
    "packetToCommitP95Ms",
    "packetToCommitP99Ms",
    "decoderP95Ms",
    "surfaceP95Ms",
    "sessionCode",
    "lost",
    "drops",
    "assemblyMalformed",
    "assemblyP95Ms",
    "receiveRetries",
    "videoRejected",
    "audioRejected",
    "processingQueueSize",
    "pendingCommits",
    "backlog",
    "audioQueueDrops",
    "relayErrors",
    "audioRestarts",
}
FIXTURE = {
    "encrypted",
    "authenticated",
    "keys",
    "pointers",
    "gestures",
    "clipboardToMac",
    "clipboardFromMac",
    "imageToMac",
    "imageFromMac",
    "frames",
    "peakFrameSendGapUs",
    "peakAudioSendGapUs",
    "width",
    "height",
    "stripes",
    "offers",
    "audioFeedback",
    "videoFeedback",
    "rejectedFeedback",
}
check = probe.check


class ObserverSurface(hp_surface.SurfaceSampler):
    """The dedicated instrument uses its own secure activity for up to 45 s."""

    max_seconds = 46
    activity = hp_surface.layer_pattern(TARGET + "/top.qyvega.hu.input.InputTestActivity")

    def _layers(self, output):
        return self.activity.findall(output)

    def summarize(self, row, start, end):
        if type(row.get("directLayer")) is not bool:
            return hp_surface.invalid("unknown-renderer")
        return self.result(
            {
                "sampleValid": row.get("passed"),
                "sampleVisible": row.get("sampleVisible"),
                "rendererConfirmed": True,
                "renderer": "SurfaceView" if row["directLayer"] else "TextureView",
                "sampleStartNs": start,
                "sampleEndNs": end,
                "sampleMs": row.get("sampleMs"),
            }
        )


def observation(raw):
    data = re.findall(rb"(?m)^INSTRUMENTATION_RESULT: huLan=(\{[^\r\n]+\})", raw)
    codes = re.findall(rb"(?m)^INSTRUMENTATION_CODE: (-?\d+)\s*$", raw)
    check(len(data) == len(codes) == 1 and len(data[0]) <= 4096, "no instrument result")
    row = json.loads(data[0])
    check(isinstance(row, dict) and row.get("stage") in STAGES, "invalid instrument stage")
    for key, value in row.items():
        check(
            key == "stage"
            or key in BOOLEANS
            and type(value) is bool
            or key in NUMBERS
            and (probe.number(value) or value == -1)
            or key in {"sampleStartNs", "sampleEndNs"}
            and type(value) is int
            and 0 < value < 2**63 - 1,
            "unexpected instrument metric",
        )
    check(
        (row.get("passed") is True and codes == [b"-1"] and row["stage"] == "done")
        or (row.get("passed") is False and codes == [b"0"]),
        "inconsistent instrument result",
    )
    return row


def block(pin, account):
    lines = account.splitlines()
    check(
        len(pin) == 32 and len(lines) == 2 and all(0 < len(s) <= 63 and b"\0" not in s for s in lines),
        "invalid local inputs",
    )
    result = bytearray(160)
    result[0:2] = bytes(map(len, lines))
    result[2:34] = pin
    result[34 : 34 + len(lines[0])] = lines[0]
    result[97 : 97 + len(lines[1])] = lines[1]
    return result


def private_v4(value):
    address = ipaddress.IPv4Address(value)
    check(
        any(address in ipaddress.ip_network(n) for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")),
        "expected a private IPv4 LAN address",
    )
    return str(address)


def prepare_live(host, account, port):
    path = account.resolve(strict=True)
    check(
        not path.is_relative_to(ROOT) and path.is_file() and path.stat().st_size <= 132,
        "use a two-line account file outside the checkout",
    )
    key = host.rstrip(".").lower() + "\n" + str(port)
    pin = Path(os.environ["LOCALAPPDATA"]) / "PerchDesk/trusted-hosts" / hashlib.sha256(key.encode()).hexdigest()
    check(
        pin.is_file() and pin.stat().st_size == 32,
        "requires a pre-existing trusted Mac identity",
    )
    address = private_v4(socket.gethostbyname(host))
    return (address, port), block(pin.read_bytes(), path.read_bytes()), None


def prepare_fixture(args):
    if __package__:
        from . import hp_fixture, mac_fixture
    else:
        import hp_fixture
        import mac_fixture
    # The disposable server uses the same public-key representation as HostIdentity.
    key = mac_fixture.rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pub = key.public_key().public_bytes(
        mac_fixture.serialization.Encoding.DER,
        mac_fixture.serialization.PublicFormat.PKCS1,
    )
    pin = bytes(32) if args.mismatch_pin else hashlib.sha256(pub).digest()

    def serve(client, stats, destinations):
        link = None
        if args.mode in ("h264", "auto", "hevc"):
            size = tuple(map(int, args.size.split("x")))
            hevc = args.mode == "hevc"
            stripes = 4 if hevc else 1
            stream = hp_fixture.stream_units(size, stripes, hevc=hevc)
            link = hp_fixture.Link(None, destinations=destinations)
            server = hp_fixture.HighPerformance(
                client,
                key,
                lambda: None,
                link,
                size,
                {stripes: stream},
                args.seconds + 35,
                stripes,
                hevc=hevc,
            )
        else:
            server = mac_fixture.Session(client, key, lambda: None)
        try:
            server.run()
        finally:
            if link:
                link.close()
            stats.update({k: v for k, v in server.stats.items() if k in FIXTURE and type(v) in (int, bool)})

    return ("127.0.0.1", 5900), block(pin, b"fixture\nfixture-pass"), serve


class Emulator(probe.Device):
    def __init__(self, serial):
        super().__init__(None, serial)

    def verify(self):
        super().verify()
        check(
            self.shell("cmd", "connectivity", "airplane-mode") == "enabled"
            and self.shell("settings", "get", "global", "wifi_on") in ("0", "3"),
            "require an offline AVD",
        )
        check(not self.adb("reverse", "--list"), "another test owns a reverse mapping")
        check(
            RUNNER in self.shell("pm", "list", "instrumentation"),
            "missing isolated observer",
        )
        # Android's uid identifies the run-as writer. Ensure the two installed
        # APKs are byte-for-byte the local builds before opening any data pipe.
        hashes = {}
        for package, apk in APKS.items():
            check(apk.is_file(), "build with -IncludeObserver first")
            line = self.shell("pm", "path", package)
            path = line.removeprefix("package:")
            check(
                re.fullmatch(r"/data/app/[A-Za-z0-9_+=~./-]+/base\.apk", path)
                and ".." not in path
                and "/" + package + "-" in path,
                "unexpected package path",
            )
            with apk.open("rb") as fp:
                digest = hashlib.file_digest(fp, "sha256").hexdigest()
            check(
                self.shell("sha256sum", path).startswith(digest + " "),
                "installed APK hash mismatch",
            )
            hashes[package] = digest
        idle = self.shell(
            "sh",
            "-c",
            shlex.quote(f"if pidof {TARGET} >/dev/null; then echo busy; else echo idle; fi"),
        )
        check(idle == "idle", "unexpected target process")
        return hashes

    @contextmanager
    def mapping(self, device_port, host_port):
        local = f"tcp:{device_port}"
        remote = f"tcp:{host_port}"
        self.adb("reverse", "--no-rebind", local, remote)
        try:
            yield
        finally:
            links = [s.split()[-2:] for s in self.adb("reverse", "--list").splitlines()]
            if [local, remote] in links:
                self.adb("reverse", "--remove", local)

    def write_pipe(self, ticket, payload, proc):
        check(re.fullmatch("[0-9a-f]{24}", ticket), "invalid ticket")
        path = f"cache/qa-{ticket}/input"
        limit = time.monotonic() + 14
        while time.monotonic() < limit and proc.poll() is None:
            test = self.shell(
                "run-as",
                TARGET,
                "sh",
                "-c",
                shlex.quote(f"if test -p {path}; then echo fifo; fi"),
            )
            if test == "fifo":
                # Test the opened descriptor as well as the path. No payload
                # can be written to a replacement regular file. Disable a PTY.
                # Open only the write end. RDWR could let the writer send
                # and close between mkfifo() and the reader's open(), in
                # which case the kernel discards the unread data. Append
                # avoids truncating a replaced non-FIFO before fstat.
                # Windows adb treats stdin as text even with -T. It stops
                # at 0x1A and collapses CRLF. Keep the private block off argv
                # and decode the ASCII transport only into the checked FIFO.
                shell = f"test -p {path} && exec 3>>{path} && test -p /proc/self/fd/3 && base64 -d >&3"
                encoded = bytearray(base64.b64encode(payload))
                try:
                    writer = subprocess.run(
                        [
                            "adb",
                            "-s",
                            self.serial,
                            "shell",
                            "-T",
                            "run-as",
                            TARGET,
                            "sh",
                            "-c",
                            shlex.quote(shell),
                        ],
                        input=encoded,
                        check=False,
                        timeout=6,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                    )
                finally:
                    encoded[:] = bytes(len(encoded))
                check(writer.returncode == 0, "QA pipe unavailable")
                return
            time.sleep(0.1)
        raise probe.ProbeError("QA pipe did not become ready")

    def observe(self, args, payload, report):
        ticket = secrets.token_hex(12)
        cmd = [
            "adb",
            "-s",
            self.serial,
            "shell",
            "am",
            "instrument",
            "-w",
            "-r",
            "-e",
            "ticket",
            ticket,
            "-e",
            "mode",
            args.mode,
            "-e",
            "size",
            args.size,
            "-e",
            "variant",
            args.variant,
            "-e",
            "seconds",
            str(args.seconds),
            RUNNER,
        ]
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        try:
            try:
                self.write_pipe(ticket, payload, proc)
            finally:
                payload[:] = bytes(len(payload))
            raw, _ = proc.communicate(timeout=args.seconds + 50)
            report["android"] = observation(raw)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
                self.shell("am", "force-stop", TARGET)
            # Never remove an unrelated cache entry. The expected FIFO and
            # temporary server fingerprint are the only possible leftovers.
            temp = "cache/qa-" + ticket
            name = hashlib.sha256(b"127.0.0.2\n15926").hexdigest()
            cmd = (
                f"if test -d {temp} && ! test -L {temp}; then "
                f"rm -f {temp}/input {temp}/{name} && rmdir {temp}; fi; test ! -e {temp}"
            )
            self.shell("run-as", TARGET, "sh", "-c", shlex.quote(cmd))
            report["temporaryRemoved"] = True


def assess(report):
    android = report["android"]
    net = report["forward"]
    if net["tcpAccepted"] != 1 or any(net[k] for k in ("unmatched", "malformed", "failures", "rejectedFeedback")):
        return False
    if report["mismatchPin"]:
        return (
            not android["passed"]
            and android.get("sessionCode") == 3
            and report.get("fixtureStats", {}).get("authenticated") is False
        )
    if not android["passed"] or android.get("sampleMs", 0) < report["seconds"] * 1000:
        return False
    if android.get("failureCode", 0) != 0 or android.get("forwardingFailed", False):
        return False
    if report["synthetic"]:
        stats = report["fixtureStats"]
        if not stats.get("authenticated") or not stats.get("encrypted"):
            return False
        if any(
            stats.get(k, 0)
            for k in (
                "pointers",
                "keys",
                "gestures",
                "clipboardToMac",
                "imageToMac",
                "rejectedFeedback",
            )
        ):
            return False
    if report["mode"] in ("h264", "hevc", "auto"):
        expected = {"auto": (100, 123), "h264": (123,), "hevc": (100,)}
        if "variant" in report:
            variant = report["variant"]
            if (
                variant not in ("baseline", "cadence", "parallel", "combined", "planes")
                or android.get("releaseErrors") != 0
                or android.get("mediaThreads") != 0
                or android.get("videoStarts", 0) <= 0
                or android["videoStarts"] != android.get("videoEnds")
                or android.get("activeCadence") is not (variant in ("cadence", "combined", "planes"))
                or android.get("parallelHevc") is not (variant in ("parallel", "combined", "planes"))
                or android.get("planeSlots", False) is not (variant == "planes")
                or android.get("parallelHevc")
                and (report["mode"] != "hevc" or not android.get("planarHevc"))
            ):
                return False
        return (
            android.get("payloadType") in expected[report["mode"]]
            and net["video"] > 0
            and net["videoFeedback"] > 0
            and android.get("commits", 0) > 0
        )
    return android.get("renders", 0) > 0


def execute(args, report):
    device = Emulator(args.disposable_emulator)
    report["apk"] = device.verify()
    live = not args.fixture
    peer, payload, server = prepare_live(args.host, args.account, args.port) if live else prepare_fixture(args)
    try:
        with ExitStack() as cleanup:
            forward = cleanup.enter_context(
                lan_forward.Forward(peer, args.mode in ("h264", "hevc", "auto"), server)
            )
            report["forward"] = forward.counters
            if server:
                report["fixtureStats"] = forward.fixture_stats
            for port, local in forward.reverses.items():
                cleanup.enter_context(device.mapping(port, local))
            before = int(time.monotonic() * 1000)
            surface = ObserverSurface(device.shell) if args.measure_surface else nullcontext()
            process = (
                process_metrics.ProcessSampler(device.serial, TARGET) if args.measure_process else nullcontext()
            )
            try:
                with surface, process:
                    device.observe(args, payload, report)
            finally:
                # Never persist raw timestamps, layer names or process identities.
                row = report.get("android", {})
                start = row.pop("sampleStartNs", None)
                end = row.pop("sampleEndNs", None)
                if args.measure_process:
                    report["resources"] = process.report()
                if args.measure_surface:
                    report["surface"] = surface.summarize(row, start, end)
            report["elapsedMs"] = int(time.monotonic() * 1000) - before
    finally:
        payload[:] = bytes(len(payload))
        report["mappingsRemoved"] = not device.adb("reverse", "--list")
    report["passed"] = report["mappingsRemoved"] and report["temporaryRemoved"] and assess(report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--fixture", action="store_true")
    target.add_argument("--host")
    parser.add_argument("--account", type=Path)
    parser.add_argument("--port", type=int, default=5900)
    parser.add_argument("--mismatch-pin", action="store_true")
    parser.add_argument(
        "--measure-surface",
        action="store_true",
        help="collect HP SurfaceFlinger frame intervals without capturing pixels",
    )
    parser.add_argument(
        "--measure-process",
        action="store_true",
        help="sample main-process CPU, PSS and whole-host counters during instrumentation",
    )
    parser.add_argument("--mode", required=True, choices=("original", "standard", "h264", "hevc", "auto"))
    parser.add_argument(
        "--variant",
        choices=("baseline", "cadence", "parallel", "combined", "planes"),
        default="baseline",
        help="use an explicit experiment on an otherwise identical QA APK",
    )
    parser.add_argument("--size", choices=("1920x1080", "3840x2160"), default="1920x1080")
    parser.add_argument("--seconds", type=int, choices=range(5, 46), default=10, metavar="5..45")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if (
        not 1 <= args.port <= 65535
        or bool(args.account) == args.fixture
        or args.measure_surface
        and args.mode not in ("h264", "auto", "hevc")
        or args.variant != "baseline"
        and args.mode not in ("h264", "auto", "hevc")
        or args.variant in ("parallel", "combined", "planes")
        and args.mode != "hevc"
        or args.mismatch_pin
        and not args.fixture
        or args.fixture
        and args.mode not in ("original", "h264", "hevc", "auto")
    ):
        parser.error("use either an original/H.264/HEVC/auto fixture or one pinned Mac and its account file")
    report = {
        "utc": int(time.time()),
        "synthetic": args.fixture,
        "mismatchPin": args.mismatch_pin,
        "mode": args.mode,
        "variant": args.variant,
        "size": args.size,
        "seconds": args.seconds,
        "passed": False,
    }
    with args.report.open("x", encoding="utf-8") as output:
        try:
            execute(args, report)
        except probe.ProbeError as error:
            report["error"] = str(error)
        except Exception:  # noqa: BLE001 - No paths, terminal text or account data in a report.
            report["error"] = "observation failed"
        finally:
            json.dump(report, output, indent=2)
    print(
        "Observation",
        report.get("error", report.get("android", {}).get("stage", "missing")),
        "passed",
        report["passed"],
    )
    if not report["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
