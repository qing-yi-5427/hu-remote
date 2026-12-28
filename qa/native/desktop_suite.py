"""Compare the original-screen viewer and launcher on private Windows desktops.

Use the instrumented v0.3.5 build and a browser-free QA build. Every profile,
image and VNC response is synthetic. No real discovery, input or installation.
"""

import argparse
import hashlib
import json
import os
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageChops

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "qa"))
import native_loopback as rfb

HOME = {
    # Saved language, effective language, explicit appearance, fixture, licenses.
    "empty-zh": ("zh-CN", "zh-CN", "light", "blank", None),
    "empty-en": ("en", "en", "dark", "blank", None),
    "legacy-dark": ("zh-CN", "zh-CN", None, "old", None),
    "precedence": ("fr", "en", "light", "old", None),
    "mixed": ("en", "en", None, "two", None),
    "notices": ("en", "en", "light", "blank", "overview"),
    "licenses": ("zh-CN", "zh-CN", "dark", "blank", "complete"),
}


def profile_files(folder, lang, appearance, source):
    folder.mkdir()
    (folder / "language.json").write_text(json.dumps(lang), encoding="utf8")
    if appearance:
        (folder / "appearance.json").write_text(json.dumps(appearance), encoding="utf8")
    if source == "blank":
        return None
    old = {
        "id": "test-01",
        "name": "Loopback",
        "host": "qa.invalid",
        "username": "Guest",
        "advanced_open": True,
        "fixed_4k": True,
        "viewer_theme": "dark",
        "mac_shortcuts": True,
        "remember": False,
        "reverse_scroll": True,
    }
    profiles = [old]
    if source == "two":
        profiles.append(dict(old, id="test-02", name="Other", viewer_theme="light"))
    data = json.dumps(profiles, sort_keys=True).encode()
    (folder / "profiles.json").write_bytes(data)
    return data


def verify_home(tag, folder, before, metrics):
    lang, current, appearance, source, licenses = HOME[tag]
    errors = []
    saved = folder / "profiles.json"
    if (saved.read_bytes() if saved.exists() else None) != before:
        errors.append("profile file changed")
    pref = folder / "appearance.json"
    expected = appearance or ("dark" if source == "old" else "system")
    if not pref.exists() or json.loads(pref.read_bytes()) != expected:
        errors.append("appearance migration or priority")
    if (
        metrics["language"] != current
        or json.loads((folder / "language.json").read_bytes()) != lang
    ):
        errors.append("language fallback changed")
    if not metrics.get("home_language_available") or not metrics.get("home_connect_available"):
        errors.append("home action unavailable")
    if licenses:
        if not metrics.get("licenses_entry_visible") or not metrics.get("licenses_back_visible"):
            errors.append("license navigation unavailable")
        if licenses == "complete" and not (
            metrics.get("licenses_components") and metrics.get("licenses_text_scrollable")
        ):
            errors.append("incomplete license catalog")
        if licenses == "overview" and not (
            metrics.get("license_overview_items") and metrics.get("license_complete_visible")
        ):
            errors.append("incomplete license overview")
    if not metrics.get("window_pixels") or (metrics.get("readback_distinct_samples") or 0) < 4:
        errors.append("missing GUI readback")
    return errors


def launch(command, env, output):
    from process_tree import run

    child, rows = run(command, env, b"", 15, output / "process.log", sample_ms=180)
    if any(
        child[k]
        for k in ("code", "timed_out", "requested", "forced", "worker_failed", "children_left")
    ):
        raise ValueError("process cleanup")
    modules = [r for r in rows if r.get("processes") and r.get("module_pids") == r["processes"]]
    if (
        len(modules) < 2
        or any(r.get("web_runtime", 1) for r in modules)
        or any(r.get("web_runtime") for r in rows)
    ):
        raise ValueError("missing module evidence or web runtime in original viewer")
    return len(modules)


def home(exe, output, tag):
    lang, _, theme, source, notices = HOME[tag]
    with tempfile.TemporaryDirectory(prefix="hu-home-") as data:
        folder = Path(data) / "PerchDesk"
        before = profile_files(folder, lang, theme, source)
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.upper().startswith(("MACDESK_QA_", "PERCHDESK_QA_", "HU_QA_"))
        }
        env.update(
            LOCALAPPDATA=data,
            MACDESK_QA_WINDOW="740x530" if source == "blank" else "960x720",
            MACDESK_QA_EFFECTIVE_DPI="1.5" if source == "blank" else "1.25",
            MACDESK_QA_SECONDS="2.5",
            MACDESK_QA_CAPTURE_AFTER_MS="1450",
            MACDESK_QA_SCREENSHOT="1",
        )
        if notices:
            env["MACDESK_QA_LICENSES"] = notices
        count = launch([str(exe), "--qa-dir", str(output)], env, output)
        metrics = json.loads((output / "metrics.json").read_bytes())
        errors = verify_home(tag, folder, before, metrics)
        return dict(metrics, complete_samples=count, errors=errors)


def original(exe, output, pixels, tag):
    samples = []

    def private(command, env):
        if command[1:4] != ["--host", "127.0.0.1", "--port"] or env["MACDESK_QA_AUTH"] != "vnc":
            raise ValueError("expected local test peer")
        clean = {
            k: v for k, v in env.items() if not k.upper().startswith(("PERCHDESK_QA_", "HU_QA_"))
        }
        samples.append(launch(command, clean, output))

    _, dpi, window, mode = next(item for item in rfb.CASES if item[0] == tag)
    result = rfb.run_case(exe, output, pixels, dpi, window, mode, launch=private)
    return dict(result, complete_samples=samples[0], errors=[])


def differences(a, b):
    with Image.open(a) as first, Image.open(b) as second:
        if first.size != second.size:
            raise ValueError("window size mismatch")
        rgb = ImageChops.difference(first.convert("RGB"), second.convert("RGB"))
        r, g, b = rgb.split()
        histogram = ImageChops.lighter(ImageChops.lighter(r, g), b).histogram()
        total = sum(histogram)
        return {
            "pixels": total,
            "different": total - histogram[0],
            "max_channel_difference": max(i for i, count in enumerate(histogram) if count),
        }


def evaluate(binaries, out, tag, pixels, reverse):
    item = {"case": tag, "errors": []}
    for name in reversed(binaries) if reverse else binaries:
        path = out / tag / name
        path.mkdir(parents=True)
        try:
            if tag in HOME:
                data = home(binaries[name], path, tag)
            else:
                data = original(binaries[name], path, pixels, tag)
            item[name] = data
            item["errors"].extend(f"{name}: {e}" for e in data["errors"])
        except (AssertionError, OSError, EOFError, KeyError, ValueError) as exc:
            item["errors"].append(f"{name} failed {type(exc).__name__}")
            (path / "failure.log").write_text(str(exc)[:2000], encoding="utf8")
    if all(k in item for k in binaries):
        try:
            diff = differences(*(out / tag / k / "capture.png" for k in binaries))
            item["image"] = diff
            if tag not in HOME:
                for key in ("sourcePixels", "windowPixels", "updatesAcknowledged", "sampleColors"):
                    if item["reference"][key] != item["native"][key]:
                        item["errors"].append("original screen mismatch in " + key)
        except (ValueError, OSError, KeyError):
            item["errors"].append("image comparison unavailable")
    return item


def main():
    ordered = [*HOME, *(case[0] for case in rfb.CASES)]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, default=ROOT / ".work/reference/hu-remote.exe")
    parser.add_argument("--native", type=Path, default=ROOT / "target/release/hu-remote.exe")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--case", choices=ordered, action="append")
    args = parser.parse_args()
    if sys.platform != "win32" or not __debug__:
        parser.error("run on Windows with Python assertions enabled")
    cases = args.case or ordered
    if len(set(cases)) != len(cases):
        parser.error("use a fresh output directory for repeats")
    binaries = {k: getattr(args, k).resolve(strict=True) for k in ("reference", "native")}
    digests = {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in binaries.items()}
    if len(set(digests.values())) != 2:
        parser.error("the comparison needs two distinct QA binaries")
    out = args.output.resolve()
    out.mkdir(parents=True)
    pairs = []
    pixels = rfb.fixture_pixels() if any(v not in HOME for v in cases) else None
    for i, tag in enumerate(cases):
        pair = evaluate(binaries, out, tag, pixels, bool(i % 2))
        pairs.append(pair)
        print(tag, pair["errors"], pair.get("image"), flush=True)
        (out / "summary.json").write_text(
            json.dumps({"sha256": digests, "pairs": pairs}, indent=2) + "\n", encoding="utf8"
        )
    if any(hashlib.sha256(p.read_bytes()).hexdigest() != digests[k] for k, p in binaries.items()):
        raise ValueError("executable changed during comparison")
    return int(any(r["errors"] for r in pairs))


if __name__ == "__main__":
    raise SystemExit(main())
