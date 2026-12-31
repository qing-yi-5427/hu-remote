"""Run the same Studio command on a pinned Mac or the encrypted test peer.

The test peer always binds loopback and uses its own synthetic account.
No remote debugger, user profiles, global input or desktop switching.
--clicks posts to the test window only and cannot select any LAN host.
"""

import argparse
import hashlib
import itertools
import json
import os
import select
import socket
import struct
import sys
import tempfile
import threading
import time
import zlib
from contextlib import contextmanager
from pathlib import Path

import host_pin
import preview
from lan import ROOT, resolve, summarize
from process_tree import run
from submissions import native_samples, source_errors

BASELINE = "d485cea35adc5438276504a82deb70013f1639e798808a3278fe355503fb4156"


def write(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


@contextmanager
def peer(args, out, temp, clicks=None):
    if args.host:
        host_pin.stage(temp, args.host, args.port)
        if args.keep_awake:
            host_pin.stage(temp, args.host, 22, ssh=True)
        username, password = args.account.read_text(encoding="utf-8-sig").splitlines()[:2]
        yield args.host, args.port, username, password, None
        return
    sys.path.insert(0, str(ROOT / "android/tests"))
    from cryptography.hazmat.primitives.asymmetric import rsa
    from hp_fixture import (
        HighPerformance,
        Link,
        Session,
        introduction,
        listen,
        stream_units,
    )
    from mac_fixture import check, client_message, update

    state = {"sessions": [], "sent_ns": [], "errors": []}
    stop = threading.Event()
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    size = tuple(map(int, args.size.split("x")))
    streams = None
    if args.mode in ("h264", "hevc"):
        if clicks is not None:
            from hp_clicks.markers import AdaptiveStream, bank

            streams = {args.stripes: bank()}
            state["clicks"] = clicks.data
        else:
            streams = {
                args.stripes: stream_units(
                    size, args.stripes, args.numbered, hevc=args.mode == "hevc"
                )
            }
        if args.mode == "hevc":
            import hevc_fixture

            streams[args.stripes], state["hevc_vui"] = hevc_fixture.prepare(
                streams[args.stripes], size, args.hevc_vui
            )
        digest = hashlib.sha256()
        for units in streams[args.stripes]:
            for data in units:
                digest.update(len(data).to_bytes(4, "big"))
                digest.update(data)
        if clicks is not None:
            streams[args.stripes] = AdaptiveStream(streams[args.stripes], clicks)
        state.update(
            sending_ns=[],
            media_sha256=digest.hexdigest(),
            size=size,
            stripes=args.stripes,
            video_hz=args.hz,
            sender_reports=args.sender_reports,
        )

    class FirstClick(Session):
        def frame(self):
            super().frame()
            clicks.data.setdefault("picture_ns", time.perf_counter_ns())

        def pointer(self, message):
            clicks.pointer(message)
            super().pointer(message)

    class ChromeFixture(Session):
        def frame(self):
            super().frame()
            if self.stats["frames"] != 1:
                return
            # No desktop or account data. The first half of the raw BGRA
            # square is teal, the second amber. Send on the encrypted route.
            check(self.stats["encrypted"], "metadata-before-encryption")
            avatar = zlib.compress(
                bytes((154, 171, 16, 255)) * 128 + bytes((47, 172, 245, 255)) * 128
            )
            user = b"Window QA"
            device = struct.pack(">8xIHH", 1107, 2, 7)
            source = b"Fixture input"
            keyboard = struct.pack(">8xIHHIH", 1109, 8 + len(source), 2, 4, len(source)) + source
            profile = (
                struct.pack(">8xIH", 1102, len(user))
                + user
                + struct.pack(">II", len(avatar), 0)
                + avatar
            )
            self.send(update(profile, device, keyboard))

    class TimedLink(Link):
        # Capture a lower bound before the final sendto. Its completion can
        # precede the Python sender regaining the GIL by several milliseconds.
        # Only the last batch in the final stripe is consumed by sent_at.
        before_ns = None

        def send(self, channel, packets):
            if channel != 1 or not packets:
                return super().send(channel, packets)
            if len(packets) > 1:
                super().send(channel, packets[:-1])
            last = packets[-1:]
            self.before_ns = time.perf_counter_ns()
            return super().send(channel, last)

    class Measured(HighPerformance):
        preselected = args.media_only_route

        def login(self):
            super().login()
            if self.preselected:
                # No Session Select, so the client must observe until it
                # receives an encrypted virtual DisplayInfo2 on this route.
                check(self.stats.get("encryptedVirtual") == 1, "missing-encrypted-virtual-request")

        def frame(self):
            if not self.preselected:
                return super().frame()
            if self.started:
                return
            self.started = True
            hello = bytearray(introduction(self.size, self.link.ports))
            # DisplayInfo2 and the virtual display have identical geometry.
            # Message 1 is valid, but the initial flags identify the console.
            start = 4 + 14  # FramebufferUpdate, rect, length
            end = start + int.from_bytes(hello[start - 2 : start], "big")
            display = hello[4:end]
            hello[start + 14 : start + 18] = (6).to_bytes(4, "big")
            self.send(hello)
            deadline = time.monotonic() + 0.45
            while select.select([self.client], [], [], max(0, deadline - time.monotonic()))[0]:
                message = client_message(self.read)
                check(message[0] != 28, "offered-console-media")
                self.dispatch(message)
                check(not self.stats.get("control"), "early-control")
                if time.monotonic() >= deadline:
                    break
            self.stats.update(heldForDisplay=True, phase="waiting-offer")
            self.send(update(display))

        def dispatch(self, message):
            if self.preselected:
                check(message[0] != 29, "duplicate-virtual-request")
            return super().dispatch(message)

        def pointer(self, message):
            if clicks is not None:
                clicks.pointer(message)
            return super().pointer(message)

        def sent_at(self, label, prior):
            now = super().sent_at(label, prior)
            if label == "peakFrameSendGapUs":
                state["sending_ns"].append(self.link.before_ns)
                state["sent_ns"].append(now)
                self.link.before_ns = None
            return now

    def serve(listener):
        while not stop.is_set():
            try:
                client, _ = listener.accept()
            except TimeoutError:
                continue
            except OSError:
                return
            with client:
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                if streams:
                    link = TimedLink(None)
                    session = Measured(
                        client,
                        key,
                        lambda: None,
                        link,
                        size,
                        streams,
                        args.seconds,
                        args.stripes,
                        args.pause_ms,
                        hevc=args.mode == "hevc",
                        video_hz=args.hz,
                        sender_reports=args.sender_reports,
                    )
                else:
                    link = None
                    if args.monitors:
                        from monitor_fixture import WindowsMonitors

                        session = WindowsMonitors(client, key, args.monitors)
                    elif clicks:
                        session = FirstClick(client, key, lambda: None)
                        session.size = size
                        state.update(clicks=clicks.data, size=size)
                    else:
                        session = (ChromeFixture if args.chrome else Session)(
                            client, key, lambda: None
                        )
                state["sessions"].append(session.stats)
                try:
                    if streams or clicks:
                        session.run()
                    else:
                        session.run(motion_fps=args.hz, motion_numbered=True)
                except (OSError, ValueError, EOFError, RuntimeError) as e:
                    state["errors"].append(type(e).__name__)
                finally:
                    if link:
                        link.close()

    with listen(0) as listener:
        listener.settimeout(0.2)
        thread = threading.Thread(target=serve, args=(listener,), daemon=True)
        thread.start()
        try:
            yield "127.0.0.1", listener.getsockname()[1], "fixture", "fixture-pass", state
        finally:
            stop.set()
            thread.join(6)
            if thread.is_alive():
                state["errors"].append("server cleanup timeout")
            write(out / "peer.json", state)


def check(result, rows, state, args):
    errors = []
    signals = [label for label, _ in result["events"]]
    if result["code"] or result["forced"] or result["children_left"] or result["worker_failed"]:
        errors.append("process cleanup")
    if result["timed_out"]:
        errors.append("deadline")
    if not any("web_runtime" in row for row in rows):
        errors.append("loaded modules unavailable")
    web = any(row.get("web_runtime") for row in rows)
    if web != (args.build in ("release", "reference")):
        errors.append("unexpected runtime")
    if signals.count("LOGIN") != 1 or signals.count("AUTHENTICATED") != 1:
        errors.append("login not confirmed exactly once")
    if state is not None:
        if state["errors"] or len(state["sessions"]) != 1:
            errors.append("fixture lifecycle")
        for s in state["sessions"]:
            if s.get("error") or not s["authenticated"] or not s["encrypted"]:
                errors.append("protocol")
            if s["virtual"] != (args.mode != "share") or bool(s.get("control")) != bool(
                args.chrome or args.clicks
            ):
                errors.append("display or view-only policy")
            if (
                s["keys"]
                or (s["pointers"] and not args.clicks)
                or s["uploads"]
                or s["downloads"]
                or s["clipboardToMac"]
            ):
                errors.append("unexpected input or exchange")
            if args.clicks and (
                s.get("left") != args.clicks
                or any(s.get(k) for k in ("buttons", "right", "middle", "outOfBounds"))
            ):
                errors.append("button count, bounds or release")
            if args.mode in ("h264", "hevc"):
                if args.media_only_route and (
                    s.get("encryptedVirtual") != 1 or not s.get("heldForDisplay")
                ):
                    errors.append("unverified media-only display")
                errors.extend(source_errors(s, state, args.seconds))
            elif not s["frames"]:
                errors.append("no fixture frames")
    return errors


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--build", choices=("native", "release", "reference", "package"), required=True)
    ap.add_argument("--exe", type=Path)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--host")
    ap.add_argument(
        "--diagnostics", action="store_true", help="inspect native 4K HP loopback statistics"
    )
    ap.add_argument(
        "--keep-awake", action="store_true", help="request the pinned Mac display lease"
    )
    ap.add_argument("--port", type=int, default=5900)
    ap.add_argument("--account", type=Path)
    ap.add_argument("--mode", choices=("h264", "hevc", "share", "virtual"), default="h264")
    ap.add_argument("--size", choices=("1920x1080", "3840x2160"), default="3840x2160")
    ap.add_argument("--seconds", type=int, default=12)
    ap.add_argument("--stripes", type=int, default=4, choices=(1, 4))
    ap.add_argument("--pause-ms", type=int, default=0)
    ap.add_argument("--hz", type=int, default=60, choices=(30, 60, 90, 120, 144))
    ap.add_argument(
        "--sender-reports",
        action="store_true",
        help="use synthetic per-source SRs and 48/24 kHz audio/video clocks on HP loopback",
    )
    ap.add_argument("--numbered", action="store_true")
    ap.add_argument(
        "--separate-sampler",
        action="store_true",
        help="sample the loopback client job from a separate Python process",
    )
    ap.add_argument(
        "--clicks",
        type=int,
        default=0,
        help="4K AVC markers, or one first click for 1080p share on a private desktop",
    )
    ap.add_argument(
        "--hevc-vui",
        choices=("source", "p3"),
        default="source",
        help="synthetic HEVC parameter-set metadata",
    )
    ap.add_argument("--media-only-route", action="store_true")
    ap.add_argument("--interactive", action="store_true")
    ap.add_argument(
        "--auto-codec",
        action="store_true",
        help="use Automatic and require the codec named by --mode on the native loopback",
    )
    ap.add_argument(
        "--initial-codec",
        choices=("auto", "h264", "hevc"),
        help="start the interactive fixture with this preference before selecting the requested codec",
    )
    ap.add_argument(
        "--chrome",
        type=int,
        nargs=2,
        metavar=("WIDTH", "HEIGHT"),
        help="Drive native Studio menus in a disposable synthetic virtual session",
    )
    ap.add_argument(
        "--panels", action="store_true", help="open input and transfer panels with --chrome"
    )
    ap.add_argument(
        "--monitors",
        choices=("auto", "menu"),
        help="Compare screen hot-plug behavior or drive the native monitor menu in a shared loopback",
    )
    ap.add_argument("--language", choices=["zh-CN", "en"], default="zh-CN")
    ap.add_argument("--theme", choices=["light", "dark", "system"], default="system")
    ap.add_argument("--no-nvdec", action="store_true")
    ap.add_argument(
        "--discovery-ip",
        type=host_pin.discovery_ip,
        help="previously verified .local LAN candidate",
    )
    args = ap.parse_args()
    host_pin.check_hint(ap, args.host, args.discovery_ip)
    if args.separate_sampler and (args.host or args.mode not in ("h264", "hevc")):
        ap.error("--separate-sampler requires an HP loopback")
    if args.build == "package" and (not args.exe or args.host or args.account):
        ap.error("--build package requires --exe and the silent loopback peer")
    clicks = None
    first_click = args.mode == "share" and args.clicks == 1
    if args.clicks:
        if (
            args.host
            or args.account
            or args.chrome
            or args.monitors
            or args.no_nvdec
            or args.interactive
            or args.auto_codec
            or args.media_only_route
            or args.pause_ms
            or args.numbered
        ):
            ap.error("--clicks requires an isolated synthetic loopback")
        if first_click:
            if args.size != "1920x1080":
                ap.error("startup requires --mode share --size 1920x1080 --clicks 1")
        elif (
            args.build not in ("native", "reference")
            or args.mode != "h264"
            or args.size != "3840x2160"
            or args.stripes != 4
            or not 1 <= args.clicks <= min(1024, (args.seconds - 3) * 10)
        ):
            ap.error("--clicks requires 4K AVC, synthetic loopback, DXGI tracing and enough time")
        from hp_clicks.driver import Clicks

        clicks = Clicks(args.clicks, args.build, args.hz, first=first_click)
    if args.monitors and (
        args.host
        or args.account
        or args.interactive
        or args.mode != "share"
        or args.chrome
        or (args.monitors == "menu" and (args.build != "native" or args.seconds < 9))
    ):
        ap.error(
            "--monitors needs --mode share on loopback. Menu QA needs the native build and >=9 s"
        )
    if args.panels and not args.chrome:
        ap.error("--panels requires --chrome WIDTH HEIGHT")
    if args.chrome and (
        args.host
        or args.account
        or args.build != "native"
        or args.interactive
        or args.mode != "virtual"
        or args.seconds < 9
        or not (640 <= args.chrome[0] <= 2560 and 480 <= args.chrome[1] <= 1440)
    ):
        ap.error("--chrome requires a native loopback virtual session of at least nine seconds")
    if args.interactive and (args.host or args.build != "native"):
        ap.error("automatic answers are restricted to native loopback")
    hp = args.mode in ("h264", "hevc")
    requested_codec = ("auto" if args.auto_codec else args.mode) if hp else None
    initial_codec = args.initial_codec or requested_codec
    if (args.auto_codec or args.initial_codec) and (args.host or args.build != "native" or not hp):
        ap.error("automatic or changed codecs require a native high-performance loopback")
    if args.initial_codec and not args.interactive:
        ap.error("--initial-codec requires a post-login choice")
    if args.media_only_route and (
        args.host or args.account or args.build not in ("native", "package") or args.mode != "h264"
    ):
        ap.error("media-only route checks the encrypted native H.264 loopback")
    if bool(args.account) != bool(args.host):
        ap.error("LAN sessions need both --account and --host")
    if args.diagnostics and (
        not hp
        or args.host
        or args.account
        or args.interactive
        or args.clicks
        or args.build != "native"
        or args.seconds < 8
        or args.pause_ms
        or args.stripes != 4
        or args.size != "3840x2160"
        or not args.sender_reports
    ):
        ap.error(
            "--diagnostics requires native four-stripe 4K HP loopback with --sender-reports and >=8s"
        )
    if args.keep_awake and (not args.host or not hp or args.build not in ("reference", "native")):
        ap.error("--keep-awake requires a pinned Mac and a high-performance QA client")
    if args.hevc_vui != "source" and (args.host or args.mode != "hevc"):
        ap.error("--hevc-vui applies only to the synthetic HEVC peer")
    if not args.host and args.mode == "hevc" and (args.numbered or args.stripes != 4):
        ap.error("HEVC uses four full-chroma stripes")
    if args.host and args.hz != 60:
        ap.error("--hz controls only loopback peers")
    if args.sender_reports and (args.host or not hp):
        ap.error("--sender-reports requires a loopback HP session")
    if args.numbered and (
        args.host or args.mode != "h264" or args.stripes != 1 or args.size != "1920x1080"
    ):
        ap.error("numbered frames require one local 1080p H.264 stripe")
    if not 2 <= args.seconds <= 86400 or not 0 <= args.pause_ms <= 30000:
        ap.error("time outside range")
    defaults = {
        "native": "target/release/hu-remote.exe",
        "release": ".work/stable/hu-remote.exe",
        "reference": ".work/reference/hu-remote.exe",
    }
    exe = (args.exe or (ROOT / defaults[args.build])).resolve(strict=True)
    digest = hashlib.sha256(exe.read_bytes()).hexdigest()
    package = preview.identity(exe) if args.build == "package" else None
    if args.build == "release" and digest != BASELINE:
        ap.error("published v0.3.6 hash mismatch")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    with (
        tempfile.TemporaryDirectory(prefix="hu-pair-") as temp,
        peer(args, out, temp, clicks) as remote,
    ):
        host, port, user, password, state = remote
        if args.theme != "system":
            appearance = Path(temp) / "PerchDesk/appearance.json"
            appearance.parent.mkdir(exist_ok=True)
            write(appearance, args.theme)
        argv = [
            str(exe),
            "--studio",
            "--login-report",
            "1",
            "--clipboard",
            "0",
            "--reconnect",
            "1",
            "--port",
            str(port),
            "--density",
            "fixed-window" if args.chrome else ("4k" if args.size == "3840x2160" else "physical"),
            "--host",
            host,
            "--session",
            "ask" if args.interactive else ("highperf" if hp else args.mode),
            "--view-only",
            "0" if args.chrome or clicks else "1",
            "--credentials-stdin",
            "1",
            "--autostart",
            "1",
        ]
        if args.chrome:
            argv.extend(
                [
                    "--content-width",
                    str(args.chrome[0]),
                    "--content-height",
                    str(args.chrome[1]),
                    "--clipboard-to-mac",
                    "0",
                    "--clipboard-to-windows",
                    "0",
                ]
            )
        if args.monitors or clicks or args.host or args.diagnostics:
            argv.extend(["--clipboard-to-mac", "0", "--clipboard-to-windows", "0"])
        if hp:
            argv.extend(["--codec", initial_codec, "--native-gpu", "0" if args.no_nvdec else "1"])
        if args.host:
            if args.keep_awake:
                argv.extend(["--keep-awake", "1"])
            try:
                argv.extend(["--discovery-ip", args.discovery_ip or resolve(host)])
            except OSError:
                pass
        env = dict(
            os.environ,
            LOCALAPPDATA=temp,
            PERCHDESK_LANGUAGE=args.language,
            HU_QA_NATIVE_OUTPUT=str(out),
            HU_QA_NATIVE_SECONDS=str(args.seconds + 18),
            PERCHDESK_QA_HEVC_TIMINGS=str(out / "gpu.jsonl"),
            HU_QA_PRESENT_LOG=str(out / "present.bin"),
        )
        env.pop("HU_QA_CHROME", None)
        if args.chrome:
            env["HU_QA_CHROME"] = "panels" if args.panels else "1"
        elif args.monitors == "menu":
            env["HU_QA_CHROME"] = "monitors"
        elif args.diagnostics:
            env["HU_QA_CHROME"] = "diagnostics"
        env.pop("HU_QA_DISPLAY_ANSWER", None)
        if args.interactive:
            env["HU_QA_DISPLAY_ANSWER"] = requested_codec or args.mode
        # Limit the browser argument to the reference child on LAN only.
        # Its WebAudio context can still decode, but must not play Mac sounds
        # on the user's speakers. Native QA mutes its own WASAPI frames.
        if args.host and args.build != "native":
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                env.get("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", "") + " --mute-audio"
            ).strip()
        cred = json.dumps({"username": user, "password": password}).encode()

        def finished(events, elapsed):
            if state is not None and hp and state["sessions"]:
                s = state["sessions"][-1]
                return s["phase"] == "media-complete" or "error" in s
            return any(
                signal == "AUTHENTICATED" and elapsed >= t + args.seconds for signal, t in events
            ) or any(signal == "MANUAL" for signal, _ in events)

        probe = preview.probe(exe, env)
        result, rows = run(
            argv,
            env,
            cred,
            args.seconds + 22 + args.pause_ms / 1000,
            out / "process.log",
            finished,
            sample_ms=45 if first_click else 500,
            private_driver=clicks,
            separate_sampler=args.separate_sampler,
        )
    errors = check(result, rows, state, args)
    if args.monitors:
        from monitor_fixture import problems

        errors.extend(problems(args.monitors, state["sessions"], out))
    if args.panels:
        from panel_report import inspect_panels

        errors.extend(inspect_panels(out, args.chrome))
    elif args.chrome:
        report = out / "window.json"
        ui = json.loads(report.read_text(encoding="utf-8")) if report.is_file() else {}
        chrome = ui.get("chrome") or {}
        samples = {s["name"]: s for s in chrome.get("samples", [])}
        if (
            not chrome.get("done")
            or len(samples) != 12
            or not all(s["ok"] for s in samples.values())
        ):
            errors.append("incomplete window sequence")
        else:
            if (
                not samples["menu"]["popup"]
                or not samples["menu-end"]["popup"]
                or not samples["settings"]["display"]
                or samples["settings-closed"]["display"]
                or not samples["reopened"]["popup"]
                or not samples["diagnostics"]["diagnostics"]
                or not samples["diagnostics"]["avatar"]
                or samples["mini"]["diagnostics"]
            ):
                errors.append("menus inaccessible")
            if not samples["mini"]["mini"] or samples["restored"]["mini"]:
                errors.append("mini state")
            revealed = samples["fullscreen-menu"]
            if not revealed["full"] or revealed["pin"] or not revealed["popup"]:
                errors.append("fullscreen toolbar lost the click")
            if any(s["left"] or s["gestures"] or s["vertical"] for s in state["sessions"]):
                errors.append("local toolbar input reached the Mac fixture")
            if not samples["pinned"]["full"] or not samples["pinned"]["pin"]:
                errors.append("fullscreen toolbar pin")
            if samples["returned"]["full"] or samples["returned"]["pin"]:
                errors.append("fullscreen restore")
            if ui["content_px"] != args.chrome or any(
                samples[k]["size"] != samples["toolbar"]["size"] for k in ["restored", "returned"]
            ):
                errors.append("window geometry")
            if min(s["drag"] for s in samples.values()) < 24:
                errors.append("insufficient caption drag area")
    if args.diagnostics or (args.chrome and not args.panels):
        from diagnostics_report import inspect_report

        errors.extend(inspect_report(out, args.mode))
    backends = None
    if args.interactive or (hp and state and args.build == "native"):
        report = out / "window.json"
        ui = json.loads(report.read_text(encoding="utf-8")) if report.is_file() else {}
        if args.interactive and (
            ui.get("display_answers") != [requested_codec or args.mode]
            or ui.get("first_ready_ms") is None
        ):
            errors.append("post-login display selection")
        if hp:
            backends, problems = native_samples(
                ui, state, {"mode": args.mode, "driver_enabled": not args.no_nvdec}
            )
            errors.extend(problems)
    if (
        hp
        and args.build in ("native", "reference")
        and (not (out / "present.bin").exists() or not (out / "present.bin").stat().st_size)
    ):
        errors.append("no DXGI submission log")
    if clicks and (
        clicks.data["errors"]
        or any(len(clicks.data[k]) != args.clicks for k in ("posted_ns", "down_ns", "up_ns"))
    ):
        errors.append("incomplete synthetic click sequence")
    elif first_click:
        action = clicks.data
        result["first_click_ms"] = {
            stage: round((ns - result["started_ns"]) / 1e6, 3)
            for stage, ns in [
                ("picture_sent", action["picture_ns"]),
                ("posted", action["posted_ns"][0]),
                ("received", action["down_ns"][0]),
                ("released", action["up_ns"][0]),
            ]
        }
        stages = list(result["first_click_ms"].values())
        if stages[0] < 0 or stages != sorted(stages):
            errors.append("out-of-order first click")
    if package is not None:
        runtime, problems = preview.observations(rows, out, hp=hp, no_nvdec=args.no_nvdec)
        result.update(package=package, runtime=runtime)
        errors.extend(problems)
    result.update(
        build=args.build,
        probe=probe,
        mode=args.mode,
        seconds=args.seconds,
        source="LAN" if args.host else "loopback",
        keep_awake=args.keep_awake,
        discovery_hint_provided=args.discovery_ip is not None,
        requested_size=args.size if hp or first_click else None,
        hevc_vui=state.get("hevc_vui") if state else None,
        requested_motion_hz=args.hz if not hp and not args.host and not first_click else None,
        video_hz=state.get("video_hz") if state else None,
        sender_reports=state.get("sender_reports") if state else None,
        media_only_route=args.media_only_route,
        interactive=args.interactive,
        initial_codec=initial_codec,
        requested_codec=requested_codec,
        backends=backends,
        chrome=args.chrome,
        panels=args.panels,
        diagnostics=args.diagnostics,
        monitors=args.monitors,
        clicks=args.clicks,
        separate_sampler=args.separate_sampler,
        language=args.language,
        theme=args.theme,
        driver_enabled=not args.no_nvdec,
        browser_mute_requested=bool(args.host and args.build != "native"),
        sha256=digest,
        errors=errors,
    )
    print(json.dumps(result))
    write(out / "resources.json", rows)
    steady = []
    if state and len(state["sent_ns"]) >= 2:
        begin, end = state["sent_ns"][0] + 1_000_000_000, state["sent_ns"][-1]
        # Only include sampling intervals entirely inside the media window.
        steady = [
            row
            for prev, row in itertools.pairwise(rows)
            if begin <= prev["sampled_ns"] < row["sampled_ns"] <= end
        ]
    write(
        out / "result.json",
        dict(
            result,
            resources=summarize([], rows)["resources"],
            steady_resources=summarize([], steady)["resources"],
        ),
    )
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
