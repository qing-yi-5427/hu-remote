"""Derive explicit CICP metadata from an existing synthetic 4:4:4 test stream.

This module is confined to the local generated fixture. Never accept a LAN
stream or record network input. Only the SPS may differ, every video coding
layer NAL and every other parameter set must match byte-for-byte.
"""

import json
import re
import subprocess

PREFIX = re.compile(rb"\x00\x00(?:\x00)?\x01")


def _join(units):
    return b"".join(b"\x00\x00\x00\x01" + p for unit in units for p in unit)


def _tag(nal):
    if len(nal) < 2:
        raise ValueError("short HEVC NAL")
    return (nal[0] >> 1) & 63


def _verify(before, after):
    if len(before) != len(after):
        raise ValueError("changed number of NALs")
    for a, b in zip(before, after, strict=True):
        if _tag(a) != _tag(b) or (_tag(a) != 33 and a != b):
            raise ValueError("CICP edit changed image or non-SPS NALs")
    if not any(_tag(a) == 33 for a in before):
        raise ValueError("test stream has no SPS")


def probe(units):
    out = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=profile,width,height,pix_fmt,color_range,color_space,color_primaries,color_transfer",
            "-of",
            "json",
            "-f",
            "hevc",
            "-i",
            "pipe:0",
        ],
        input=_join(units[:1]),
        stdout=subprocess.PIPE,
        check=True,
    )
    return json.loads(out.stdout)["streams"][0]


def prepare(units, size, mode):
    info = probe(units)
    geometry = (info["width"], info["height"], info["pix_fmt"])
    if geometry != (size[0], (size[1] + 63) // 64 * 16, "yuv444p"):
        raise ValueError("unexpected coded 4:4:4 geometry")
    if mode == "source":
        return units, info
    if mode != "p3":
        raise ValueError("unsupported synthetic CICP")
    if info.get("color_range") != "tv" or info.get("color_space") != "bt709":
        raise ValueError("expected an original limited-range, BT.709 matrix test stream")
    # Keep the complete access units. Replace *only* each matching SPS with
    # the one produced by the FFmpeg metadata filter, without re-encoding.
    first = units[0]
    if any(_tag(p) == 33 for unit in units[1:] for p in unit):
        raise ValueError("fixture changed parameter sets")
    copy = subprocess.run(
        [
            "ffmpeg",
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "hevc",
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-c:v",
            "copy",
            "-bsf:v",
            "hevc_metadata=colour_primaries=12:transfer_characteristics=13",
            "-f",
            "hevc",
            "pipe:1",
        ],
        input=_join([first]),
        check=True,
        stdout=subprocess.PIPE,
    )
    tagged = [p for p in PREFIX.split(copy.stdout) if p]
    _verify(first, tagged)
    result = [tagged, *units[1:]]
    after = probe(result)
    expected = {**info, "color_primaries": "smpte432", "color_transfer": "iec61966-2-1"}
    if after != expected:
        raise ValueError(f"Unexpected HEVC parameters {after}")
    return result, after
