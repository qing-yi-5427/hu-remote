"""Measure a synthetic Mac code sample in the stable viewer's 4K decode path."""

import argparse
from base64 import b64decode
from binascii import Error as Base64Error
import ctypes
import hashlib
import json
from pathlib import Path
import re
from statistics import median
from time import sleep

from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import studio_release_hash, viewer, window_handle
from studio_reconnect import click, connection, guard_minimized


FONT_SIZES = (9, 11, 13, 15)
CROP_WIDTH, CROP_HEIGHT = 432, 288


def reference_crop(nonce, region, raw):
    if not re.fullmatch(r"[0-9a-f]{16}", nonce) or region != [640, 320, 592, 336]:
        raise RuntimeError("The Mac fixture returned an unknown synthetic region")
    width, height = region[2:]
    gray = b64decode(raw, validate=True)
    if len(gray) != width * height:
        raise RuntimeError("The Mac fixture returned an incomplete synthetic raster")
    token = int(nonce, 16)
    for row, y in enumerate((12, 324)):
        observed = sum((gray[y * width + 44 + i * 8] < 128) << (63 - i) for i in range(64))
        if observed != token ^ (0xffffffffffffffff if row else 0):
            raise RuntimeError("The reference raster did not contain the fixture's two expected identifiers")
    return b"".join(gray[y * width + 12:y * width + 12 + CROP_WIDTH] for y in range(24, 24 + CROP_HEIGHT))


def metrics(reference, observed, black, white, *, width=CROP_WIDTH, height=CROP_HEIGHT):
    if len(reference) != width * height or len(observed) != len(reference):
        raise RuntimeError("The decoded synthetic crop has an unexpected length")
    threshold = (white + black) / 2
    bands = []
    for group, size in enumerate(FONT_SIZES):
        start_row = group * height // len(FONT_SIZES)
        end_row = (group + 1) * height // len(FONT_SIZES)
        line_height = end_row - start_row
        begin, end = start_row * width, end_row * width
        source, decoded = reference[begin:end], observed[begin:end]
        glyph = [i for i, value in enumerate(source) if value < 128]
        if not glyph:
            raise RuntimeError("The source raster has no expected text strokes")
        true_black = sum(decoded[i] < threshold for i in glyph)
        observed_black = sum(value < threshold for value in decoded)
        # Error is measured in and immediately around glyphs, excluding blank margins.
        region = {i + dx + dy * width for i in glyph for dx in (-1, 0, 1) for dy in (-1, 0, 1)
                  if 0 <= i % width + dx < width and 0 <= i // width + dy < line_height}
        source_contrast = 255 - median(source[i] for i in glyph)
        decoded_contrast = white - median(decoded[i] for i in glyph)
        bands.append({"fontPx": size, "referenceStrokePixels": len(glyph),
                      "strokeRecall": round(true_black / len(glyph), 4),
                      "strokeF1": round(2 * true_black / (len(glyph) + observed_black), 4),
                      "referenceStrokeLumaContrast": source_contrast,
                      "decodedStrokeLumaContrast": decoded_contrast,
                      "strokeContrastRetainedPercent": round(100 * decoded_contrast / source_contrast, 2),
                      "glyphNeighborhoodMeanAbsoluteLumaError":
                          round(sum(abs(source[i] - decoded[i]) for i in region) / len(region), 2)})
    return bands


def run(report):
    with viewer("highperf", "4k", mute_audio=True, autostart=False) as (dev, pid):
        hwnd = window_handle(pid)
        ctypes.windll.user32.ShowWindow(hwnd, 6)  # SW_MINIMIZE before connecting.
        wait_for(lambda: ctypes.windll.user32.IsIconic(hwnd), 2, "The private viewer window could not minimize")
        click(dev, "#start .primary")
        connection(dev, hwnd)
        with mac_native_fixture(lifetime=50, workload="small-text", dev=dev) as fixture:
            report["isolationAudit"] = fixture.audit
            wait_for(fixture.text_focus, 5, "The synthetic Mac window was not active and focused")
            geometry = fixture.geometry()
            if geometry["onScreen"] == 0 or not geometry["activeSpace"] or geometry["sessionLocked"] == 1:
                raise RuntimeError("The synthetic Mac window was not visible on its active virtual display")
            nonce, region, original = fixture.text_reference()
            reference = reference_crop(nonce, region, original)
            probe = Path(__file__).with_name("small_text_probe.js").read_text(encoding="utf-8")
            dev.js(f"({probe})()")

            def sample(capture=False):
                guard_minimized(hwnd)
                if not fixture.text_focus():
                    raise RuntimeError("Mac focus changed before the synthetic region could be checked")
                readout = dev.js("qaReadSmallText(" + json.dumps({"nonce": nonce, "region": region, "capture": capture}) + ")")
                if not fixture.text_focus():
                    raise RuntimeError("Mac focus changed during the synthetic region check")
                return readout

            wait_for(sample, 8, "The 4K decoded frame did not show both identifiers for the active synthetic window")
            report["sourceFrameIdentityVerified"] = True
            report["referenceCropSha256"] = hashlib.sha256(reference).hexdigest()
            report["samples"] = []
            for _ in range(3):
                sleep(.25)
                observed = wait_for(lambda: sample(capture=True), 2, "The synthetic markers disappeared")
                patch = b64decode(observed.pop("grayPixels"), validate=True)
                observed["fontMetrics"] = metrics(reference, patch, observed["blackPatch"], observed["whitePatch"])
                report["samples"].append(observed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    report = {"releaseSha256": studio_release_hash(), "resolution": [3840, 2160], "font": "macOS Menlo Regular",
              "source": "One lossless grayscale raster generated and drawn by the foreground AppKit fixture",
              "clipboardEnabled": False, "systemPixelsSaved": False, "measurementValid": False}
    try:
        run(report)
    except (RuntimeError, Base64Error) as error:
        report["reason"] = str(error)
    else:
        report["measurementValid"] = True
    result = json.dumps(report, indent=2)
    if args.report:
        args.report.write_text(result + "\n", encoding="utf-8")
    print(result)
    return 0 if report["measurementValid"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
