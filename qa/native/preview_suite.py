"""Run a packaged, uninstrumented Windows preview on private loopback fixtures.

Pass a local delivery directory produced by tools/package_native.py. The source
and runtime archives are verified before and after testing. The executable is
never installed. No test accepts an external host, account or input trajectory.
"""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

import preview
import preview_decoders

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
MEDIA = {
    "monitors": ("share", "--monitors", "auto"),
    "virtual": ("virtual",),
    "avc-1080p": ("h264", "--size", "1920x1080", "--stripes", "1", "--numbered"),
    "avc-4k": ("h264",),
    "avc-4k-driver-off": ("h264", "--no-nvdec"),
    "avc-4k-virtual": ("h264", "--media-only-route"),
    "hevc-4k": ("hevc", "--hevc-vui", "p3"),
    "hevc-4k-driver-off": ("hevc", "--hevc-vui", "p3", "--no-nvdec"),
}
MODULES = ("samples", "complete", "web_runtime", "native_aac", "nvdec")


def families():
    import consent
    import hp_lifecycle
    import lifecycle
    import routes

    return {
        "routes": tuple(routes.CASES),
        "consent": tuple(consent.CASES),
        "lifecycle": tuple(lifecycle.CASES),
        "hp_lifecycle": tuple(hp_lifecycle.startup.CASES.values()),
    }


def validate_case(record, *, hp=False, driver_off=False, expect_nvdec=False):
    """Missing observations cannot be counted as evidence of absence."""
    errors = list(record["errors"])
    values = record.get("runtime") or {}
    if (
        any(type(values.get(k)) is not int or values[k] < 0 for k in MODULES)
        or any(values[k] > values["samples"] for k in MODULES)
        or values["complete"] < 2
    ):
        errors.append("incomplete module counters")
    elif values["web_runtime"]:
        errors.append("web runtime present")
    elif hp:
        if not values["native_aac"]:
            errors.append("decoder library unobserved")
        if driver_off and values["nvdec"]:
            errors.append("disabled NVDEC was loaded")
        if not driver_off and expect_nvdec and not values["nvdec"]:
            errors.append("expected NVDEC module not observed")
    return {
        "case": record["case"],
        "runtime": {k: values.get(k) for k in MODULES},
        "errors": list(dict.fromkeys(errors)),
    }


def review(root, identity, suite, expected, code, expect_nvdec, *, expect_paths=False):
    group = suite not in MEDIA
    data = json.loads((root / ("report.json" if group else "result.json")).read_bytes())
    problems = []
    if (
        data["build"] != "package"
        or data["sha256"] != identity[preview.EXE]
        or data["package"] != identity
    ):
        problems.append("inconsistent package identity")
    if code:
        problems.append("nonzero child exit")
    if group:
        cases = [validate_case(row) for row in data["cases"]]
    else:
        mode, *opts = MEDIA[suite]
        hp = mode in ("h264", "hevc")
        off = "--no-nvdec" in opts
        if (
            data["mode"] != mode
            or data["source"] != "loopback"
            or data["driver_enabled"] is not (not off)
            or data["media_only_route"] is not ("--media-only-route" in opts)
            or data["requested_size"]
            != (("1920x1080" if "--size" in opts else "3840x2160") if hp else None)
            or data["monitors"] != ("auto" if "--monitors" in opts else None)
            or data["probe"]["adjacent_decoder_sha256"] != identity[preview.DLL]
            or data["probe"]["qa_environment"]
            or data["probe"]["disable_nvdec_set"]
            or data["separate_sampler"] is not hp
            or data["sender_reports"] is not (True if hp else None)
            or data["seconds"] != 8
            or data["video_hz"] != (60 if hp else None)
        ):
            problems.append("unexpected session settings")
        result = validate_case(
            dict(data, case=suite), hp=hp, driver_off=off, expect_nvdec=expect_nvdec
        )
        if expect_paths and hp:
            resources = json.loads((root / "resources.json").read_bytes())
            decoder, issues = preview_decoders.assess(suite, resources, result["runtime"])
            result["decoder"] = decoder
            result["errors"].extend(issues)
        peer = json.loads((root / "peer.json").read_bytes())
        if len(peer["sessions"]) != 1:
            problems.append("unexpected peer count")
        else:
            session = peer["sessions"][0]
            result["frames_sent"] = session["frames"]
            if not session["frames"] or not session["authenticated"] or not session["encrypted"]:
                problems.append("missing authenticated session or source picture")
            if hp:
                result.update(
                    stripes=peer["stripes"],
                    acks=session.get("acks"),
                    audio_packets=session.get("audioPackets"),
                    source_sha256=peer["media_sha256"],
                )
                if (
                    peer["stripes"] != (1 if "--stripes" in opts else 4)
                    or session["frames"] != 60 * data["seconds"]
                    or session.get("acks") != peer["stripes"] * session["frames"]
                    or session.get("audioPackets") != 100 * data["seconds"]
                ):
                    problems.append("incomplete media or feedback")
        cases = [result]
    if not expected or tuple(row["case"] for row in cases) != expected:
        problems.append("missing, repeated or unexpected scenarios")
    return {"suite": suite, "cases": cases, "errors": problems}


def invoke(script, args, env, log, timeout):
    with log.open("xb") as output:
        task = subprocess.run(
            [sys.executable, "-B", "-X", "utf8", str(script), *map(str, args)],
            cwd=ROOT,
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
            timeout=timeout,
            env=env,
            check=False,
        )
    return task.returncode


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--delivery", required=True, type=Path)
    ap.add_argument("--output", required=True, type=Path)
    ap.add_argument(
        "--expect-nvdec",
        action="store_true",
        help="require NVDEC for every enabled HP case, including single-stripe AVC",
    )
    ap.add_argument(
        "--expect-paths",
        action="store_true",
        help="check per-stream decoder modules and process VideoDecode engine activity",
    )
    args = ap.parse_args()
    if sys.platform != "win32":
        ap.error("the private desktop requires Windows")
    root = args.delivery.resolve(strict=True)
    output = args.output.resolve()
    if output.is_relative_to(root):
        ap.error("keep the test results outside the delivery")
    output.mkdir(parents=True, exist_ok=False)
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("HU_QA_", "PERCHDESK_QA_")) and k != "HU_REMOTE_DISABLE_NVDEC"
    }

    def verify(when):
        code = invoke(
            ROOT / "tools/package_native.py",
            ["--verify", root],
            env,
            output / f"verify-{when}.log",
            180,
        )
        if code:
            raise ValueError("package verification failed " + when)

    verify("before")
    exe = root / "Windows-x64" / preview.EXE
    identity = preview.identity(exe)
    if not identity["hevc_compatibility_dll"]:
        ap.error("this suite covers both HEVC paths and needs a package built with --hevc")
    groups = families() | {name: (name,) for name in MEDIA}
    result = {
        "package": identity,
        "verified_before": True,
        "verified_after": False,
        "expected": sum(map(len, groups.values())),
        "expect_nvdec": args.expect_nvdec,
        "expect_paths": args.expect_paths,
        "scope": "Loopback protocol, module snapshots and shutdown. No presentation trace.",
        "suites": [],
    }

    def save():
        (output / "summary.json").write_text(
            json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf8"
        )

    save()
    for name, expected in groups.items():
        if preview.identity(exe) != identity:
            raise ValueError("package changed before " + name)
        subdir = output / name
        options = ["--build", "package", "--exe", exe, "--output", subdir]
        script = HERE / f"{name}.py"
        if name in MEDIA:
            mode, *opts = MEDIA[name]
            script = HERE / "windows_ab.py"
            options.extend(["--seconds", "8", "--mode", mode, *opts])
            if mode in ("h264", "hevc"):
                options.extend(["--separate-sampler", "--sender-reports"])
        code = None
        try:
            code = invoke(script, options, env, output / f"{name}.log", 60 * len(expected) + 60)
            report = review(
                subdir,
                identity,
                name,
                expected,
                code,
                args.expect_nvdec,
                expect_paths=args.expect_paths,
            )
        except (KeyError, ValueError, TypeError, OSError, subprocess.TimeoutExpired) as exc:
            report = {"suite": name, "cases": [], "errors": [type(exc).__name__]}
        report["exit_code"] = code
        result["suites"].append(report)
        save()
        print(
            name,
            len(report["cases"]),
            report["errors"],
            [c["case"] for c in report["cases"] if c["errors"]],
            flush=True,
        )

    verify("after")
    result["verified_after"] = preview.identity(exe) == identity
    # Never credit a case whose parent failed identity or protocol checks.
    rows = [c for s in result["suites"] if not s["errors"] for c in s["cases"]]
    result["passed"] = sum(not row["errors"] for row in rows)
    result["ok"] = (
        result["verified_after"]
        and not any(s["errors"] for s in result["suites"])
        and len(rows) == result["passed"] == result["expected"]
    )
    save()
    return int(not result["ok"])


if __name__ == "__main__":
    raise SystemExit(main())
