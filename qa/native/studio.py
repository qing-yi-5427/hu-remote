"""Exercise the actual native Studio child on an isolated Windows desktop."""

import argparse
import hashlib
import json
import os
import tempfile
from pathlib import Path

import host_pin
import preview
from lan import ROOT, resolve, summarize
from process_tree import run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host")
    parser.add_argument("--account", type=Path)
    parser.add_argument("--port", default=5900, type=int)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seconds", type=int, default=12)
    parser.add_argument(
        "--mode", choices=("form", "share", "virtual", "hevc", "h264", "auto"), default="form"
    )
    parser.add_argument(
        "--density",
        default="4k",
        choices=("auto", "logical", "physical", "retina", "fixed-window", "4k"),
    )
    parser.add_argument("--language", default="zh-CN", choices=("zh-CN", "en"))
    parser.add_argument("--content", type=int, nargs=2, default=[2560, 1440])
    parser.add_argument("--no-nvdec", action="store_true")
    parser.add_argument(
        "--keep-awake",
        action="store_true",
        help="Exercise the built-in renewable SSH display lease on a trusted Mac",
    )
    parser.add_argument("--theme", choices=("light", "dark", "system"), default="system")
    parser.add_argument("--account-form", action="store_true")
    parser.add_argument("--guest-form", choices=("control", "observe", "control-readonly"))
    parser.add_argument("--form-end", action="store_true")
    parser.add_argument("--exe", type=Path, default=ROOT / "target/release/hu-remote.exe")
    parser.add_argument(
        "--discovery-ip",
        type=host_pin.discovery_ip,
        help="previously verified .local LAN candidate",
    )
    args = parser.parse_args()
    host_pin.check_hint(parser, args.host, args.discovery_ip)
    if not 2 <= args.seconds <= 86400:
        parser.error("duration outside limits")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    exe = args.exe.resolve(strict=True)
    form = args.mode == "form"
    hp = args.mode in ("h264", "hevc", "auto")
    if args.guest_form and (not form or args.account_form or args.density == "fixed-window"):
        parser.error("--guest-form requires a disconnected guest form without virtual dimensions")
    if form and args.discovery_ip:
        parser.error("--discovery-ip requires a live session")
    if args.keep_awake and not (hp or args.mode == "virtual"):
        parser.error("--keep-awake requires a virtual display session")
    argv = [
        str(exe),
        "--studio",
        "--login-report",
        "1",
        "--clipboard",
        "0",
        "--port",
        str(args.port),
        "--density",
        args.density,
    ]
    if args.density == "fixed-window":
        argv.extend(
            ["--content-width", str(args.content[0]), "--content-height", str(args.content[1])]
        )
    if args.no_nvdec:
        argv.extend(["--native-gpu", "0"])
    with tempfile.TemporaryDirectory(prefix="hu-window-") as temp:
        if form:
            cred = b""
            argv += ["--host", "qa.invalid", "--session", "highperf"]
            if args.guest_form:
                argv += ["--consent", args.guest_form.split("-")[0]]
                if args.guest_form == "control-readonly":
                    argv += ["--view-only", "1"]
        else:
            if args.account is None or not args.host:
                parser.error("live sessions need --host and --account")
            host_pin.stage(temp, args.host, args.port)
            if args.keep_awake:
                host_pin.stage(temp, args.host, 22, ssh=True)
                argv.extend(["--keep-awake", "1"])
            username, password = args.account.read_text(encoding="utf-8-sig").splitlines()[:2]
            cred = json.dumps({"username": username, "password": password}).encode()
            argv += [
                "--host",
                args.host,
                "--session",
                "highperf" if hp else args.mode,
                "--view-only",
                "1",
                "--credentials-stdin",
                "1",
                "--autostart",
                "1",
            ]
            try:
                argv.extend(["--discovery-ip", args.discovery_ip or resolve(args.host)])
            except OSError:
                pass  # Production .local resolver can still discover the ARD endpoint.
            if hp:
                argv.extend(["--codec", args.mode])
        appearance = Path(temp) / "PerchDesk/appearance.json"
        appearance.parent.mkdir(exist_ok=True)
        appearance.write_text(json.dumps(args.theme), encoding="utf-8")
        env = dict(
            os.environ,
            LOCALAPPDATA=temp,
            PERCHDESK_LANGUAGE=args.language,
            HU_QA_NATIVE_OUTPUT=str(out),
            HU_QA_NATIVE_SECONDS=str(args.seconds),
            HU_QA_PRESENT_LOG=str(out / "present.bin"),
            PERCHDESK_QA_HEVC_TIMINGS=str(out / "gpu.jsonl"),
        )
        env.pop("HU_QA_ACCOUNT_FORM", None)
        env.pop("HU_QA_FORM_END", None)
        if form and args.form_end:
            env["HU_QA_FORM_END"] = "1"
        if form and args.account_form:
            env["HU_QA_ACCOUNT_FORM"] = "1"

        def returned_to_manual(events, _elapsed):
            return not form and any(name == "MANUAL" for name, _ in events)

        probe = preview.probe(exe, env)
        child, rows = run(
            argv, env, cred, args.seconds + 22, out / "process.log", returned_to_manual
        )
    resources = summarize([], rows)["resources"]
    data = json.loads((out / "window.json").read_text()) if (out / "window.json").exists() else {}
    samples = data.get("samples") or [{}]
    last = samples[-1]
    errors = []
    if args.density == "fixed-window" and data.get("content_px") != args.content:
        errors.append(f"physical client frame mismatch {data.get('content_px')}")
    code = child["code"]
    if child["timed_out"] or child["forced"] or child["children_left"] or child["worker_failed"]:
        errors.append("window or worker cleanup")
    if code or not data:
        errors.append("child failed or no QA telemetry")
    if form:
        if not data.get("ui_capture"):
            errors.append("no UI capture")
    else:
        if child["requested"] or data.get("elapsed_ms", 0) < args.seconds * 1000:
            errors.append("session stopped early")
        if args.keep_awake and (
            last.get("awake") != "active" or any(s.get("awake") == "failed" for s in samples)
        ):
            errors.append("keep-awake lease")
        if data.get("retries", 0) or (out / "process.log").read_bytes().count(b"HU:LOGIN") != 1:
            errors.append("unexpected reconnect")
        if not data.get("first_ready_ms") or data.get("ended"):
            errors.append("no frame or session closed unexpectedly")
        if hp:
            video = last.get("video", {})
            if args.no_nvdec and str(video.get("backend", "")).startswith("nvdec"):
                errors.append("disabled driver used")
            if not video.get("commits") or last.get("rfb"):
                errors.append("no native HP commitment")
            if args.density == "4k" and video.get("pixels") != [3840, 2160]:
                errors.append("incorrect 4K backing size")
            if args.mode != "auto" and str(video.get("codec", "")).lower() != args.mode:
                errors.append("unexpected codec")
            audio = last.get("audio", {})
            if any(
                s.get("audio", {}).get(k)
                for s in samples
                for k in ("underflows", "dropped", "queue_drops", "concealed", "unavailable")
            ):
                errors.append("audio continuity")
            if (
                not audio.get("decoded")
                or not audio.get("silent")
                or audio.get("errors")
                or audio.get("decode_errors")
            ):
                errors.append("silent audio output failed")
        elif not last.get("rfb"):
            errors.append("no standard RFB frame")
    if not any("web_runtime" in r for r in rows):
        errors.append("could not inspect loaded modules")
    if any(r.get("web_runtime") for r in rows):
        errors.append("WebView runtime module present")
    info = {
        "mode": args.mode,
        "probe": probe,
        "keep_awake": args.keep_awake,
        "discovery_hint_provided": args.discovery_ip is not None,
        "process": child,
        "seconds": args.seconds,
        "density": args.density,
        "result": code,
        "sha256": hashlib.sha256(exe.read_bytes()).hexdigest(),
        "errors": errors,
        "first_ready_ms": data.get("first_ready_ms"),
        "last": last,
    }
    print(json.dumps(info))
    for label, value in [("resources", rows), ("result", dict(info, resources=resources))]:
        (out / (label + ".json")).write_text(json.dumps(value, indent=2) + "\n", encoding="utf8")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
