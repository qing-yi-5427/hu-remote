"""Bind uninstrumented smoke results to a packaged binary and decoder.

Run tools/package_native.py --verify on the complete delivery separately.
Here we only need the identity and features of the two files being run.
"""

import hashlib
import json
from pathlib import Path

EXE = "hu-remote.exe"
DLL = "hu-avcodec-aac.dll"


def probe(exe, env):
    """Record requested QA switches, never dump other environment values."""
    sibling = exe.with_name(DLL)
    codec = None
    if sibling.is_file():
        with sibling.open("rb") as f:
            codec = hashlib.file_digest(f, "sha256").hexdigest()
    settings = {}
    for name in (
        "AUDIO_TIMING",
        "AUDIO_WATER",
        "AUDIO_DRIFT",
        "AUDIO_TRIM",
        "AUDIO_PREPARE",
        "AUDIO_MMCSS",
        "AUDIO_DEFER",
        "VIDEO_CATCH_UP",
        "STRIPE_CLOCKS",
        "STRIPE_ESTIMATE",
        "FORCE_SDR",
    ):
        value = env.get("HU_QA_" + name)
        if value is not None:
            settings[name] = value if value in ("0", "1") else "other"
    return {
        "adjacent_decoder_sha256": codec,
        "qa_environment": settings,
        "disable_nvdec_set": "HU_REMOTE_DISABLE_NVDEC" in env,
    }


def identity(exe: Path) -> dict:
    directory = exe.parent
    info = json.loads((directory / "build-info.json").read_bytes())
    hevc = info["hevc_compatibility_dll"]
    if (
        exe.name != EXE
        or info["channel"] not in {"native-development", "native-stable"}
        or info["target"] != "x86_64-pc-windows-msvc"
        or info["profile"] != "release"
        or info["cargo_features"] != []
        or info["native_aac"] is not True
        or type(hevc) is not bool
    ):
        raise ValueError("Expected an x64 native preview without QA features")
    result = {"hevc_compatibility_dll": hevc}
    for name in [EXE, DLL]:
        with (directory / name).open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        if digest != info["files"][name]["sha256"]:
            raise ValueError(f"Unexpected preview file: {name}")
        result[name] = digest
    return result


def observations(rows, directory, *, hp=False, no_nvdec=False):
    """Inspect runtime module snapshots, never infer a presented frame from them."""
    summary = {
        "samples": len(rows),
        "complete": sum(
            row.get("processes", 0) > 0
            and row.get("module_pids") == row["processes"]
            and row.get("web_runtime") in (0, 1)
            and row.get("nvdec") in (0, 1)
            and row.get("native_aac") in (0, 1)
            for row in rows
        ),
        **{k: sum(bool(r.get(k)) for r in rows) for k in ("web_runtime", "native_aac", "nvdec")},
    }
    errors = []
    if summary["complete"] < 2:
        errors.append("insufficient process tree samples")
    if summary["web_runtime"]:
        errors.append("web module in preview")
    if hp and not summary["native_aac"]:
        errors.append("packaged audio module not observed")
    if no_nvdec and summary["nvdec"]:
        errors.append("NVDEC module loaded with driver disabled")
    if any((directory / p).exists() for p in ["present.bin", "window.json", "gpu.jsonl"]):
        errors.append("unexpected QA output from preview")
    return summary, errors
