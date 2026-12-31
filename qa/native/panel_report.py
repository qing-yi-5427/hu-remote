"""Verify the native panel sequence captured on an isolated synthetic peer."""

import hashlib
import json

from PIL import Image

NAMES = ["upload", "download", "clipboard", "input", "panels-closed"]


def inspect_panels(out, content):
    report = out / "window.json"
    if not report.exists():
        return ["missing panel report"]
    ui = json.loads(report.read_text(encoding="utf8"))
    chrome = ui.get("chrome") or {}
    rows = chrome.get("samples") or []
    if not chrome.get("done") or [r.get("name") for r in rows] != NAMES:
        return ["incomplete panel sequence"]
    errors = []
    if ui.get("content_px") != list(content) or ui.get("ended") or ui.get("retries"):
        errors.append("unexpected window or session change")
    seen = set()
    for row in rows:
        name = row["name"]
        exchange = name if name in ("upload", "download", "clipboard") else None
        if (
            row.get("ok") is not True
            or any(
                row.get(k) is not False for k in ("mini", "full", "display", "diagnostics", "popup")
            )
            or row.get("input") is not (name == "input")
            or row.get("input_blocked") is not (name == "input")
            or "exchange" not in row
            or row["exchange"] != exchange
            or row.get("drag", 0) < 24
            or row.get("size") != rows[0].get("size")
        ):
            errors.append("wrong active panel or geometry at " + name)
        try:
            with Image.open(out / f"{name}.png") as image:
                if (
                    image.format != "PNG"
                    or list(image.size) != row.get("size")
                    or image.width != content[0]
                    or image.height <= content[1]
                ):
                    errors.append("incomplete window image at " + name)
                    continue
                body = image.crop((0, image.height - content[1], *image.size)).convert("RGB")
                digest = hashlib.sha256(body.tobytes()).digest()
                if digest in seen or body.getcolors(1) is not None:
                    errors.append("blank or repeated panel image at " + name)
                seen.add(digest)
        except (OSError, ValueError):
            errors.append("unreadable panel image at " + name)
    return errors
