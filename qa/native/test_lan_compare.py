import json
import struct
import tempfile
import unittest
from pathlib import Path

from lan_compare import (
    COUNTERS,
    NS,
    ORDER,
    RESOURCE,
    compare,
    display_signature,
    resource_window,
    run_summary,
    save,
)
from mac_modes import check_modes
from test_mac_modes import trace


def fixture(path, index):
    path.mkdir()
    launch = NS * (1 + 100 * index)
    build = ORDER[index]
    native = build == "native"
    save(
        path / "result.json",
        {
            "build": build,
            "sha256": build,
            "source": "LAN",
            "requested": True,
            "mode": "hevc",
            "seconds": 30,
            "requested_size": "3840x2160",
            "theme": "system",
            "language": "en",
            "driver_enabled": True,
            "keep_awake": True,
            "errors": [],
            "started_ns": launch,
            "qpc_hz": NS,
            "initial_codec": "hevc",
            "requested_codec": "hevc",
            "browser_mute_requested": not native,
            "separate_sampler": False,
            "discovery_hint_provided": True,
            "probe": {"qa_environment": {}, "disable_nvdec_set": False},
        },
    )
    save(
        path / "displays.json",
        {
            "begin_ns": launch + 9 * NS,
            "end_ns": launch + 15 * NS,
            "report": check_modes(trace()),
        },
    )
    save(
        path / "resources.json",
        [
            {
                **dict.fromkeys(RESOURCE, i),
                "sampled_ns": launch + i * NS,
                "nvdec": 1,
                "web_runtime": int(not native),
            }
            for i in range(32)
        ],
    )
    with (path / "present.bin").open("wb") as stream:
        for i in range(1, 31):
            # A repeat, then an unrelated jump. The source can be sparse.
            token = min(i, 10) if i < 12 else i * 17
            stream.write(struct.pack("<5q", launch + i * NS, *([token] * 4)))
    if native:
        save(
            path / "window.json",
            {
                "first_ready_ms": 1050,
                "ended": False,
                "retries": 0,
                "samples": [
                    {
                        "video": {
                            "backend": "nvdec-d3d11",
                            "codec": "Hevc",
                            "pixels": [3840, 2160],
                            "stripes": 4,
                            "commits": 30,
                        },
                        "audio": {**dict.fromkeys(COUNTERS, 0), "decoded": 80, "silent": True},
                        "awake": "active",
                    }
                ],
            },
        )


class LanQA(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.paths = [Path(tmp.name) / str(i) for i in range(4)]
        for i, path in enumerate(self.paths):
            fixture(path, i)
        self.runs = [run_summary(p) for p in self.paths]

    def test_sparse_updates_are_not_losses(self):
        result = compare(self.runs)
        self.assertEqual(result["errors"], [])
        stats = result["runs"][0]
        self.assertNotIn("capture_ns", stats)
        self.assertEqual(stats["presentation"]["same_as_previous"], 1)
        self.assertNotIn("loss", stats["presentation"])
        self.assertEqual(stats["live_observation_ms"], [8000, 14000])
        self.assertEqual(stats["steady_resources"]["cpu_cores"]["min"], 5)
        self.assertEqual(stats["steady_resources"]["cpu_cores"]["max"], 29)

    def test_display_change_hidden_refresh_and_sleep(self):
        view = self.runs[2]["display"]
        view["modes"][0]["displays"]["0"]["RefreshRate"] = 120
        self.assertIn("session 3 display mode changed", compare(self.runs)["errors"])
        view["unknown_refresh"] = True
        self.assertIsNone(display_signature(view))
        view["unknown_refresh"] = False
        view["inactive_samples"] = 1
        self.assertIsNone(display_signature(view))
        self.assertIn("known refresh", compare(self.runs)["errors"][0])

    def test_display_probe_must_overlap_the_same_presentation_window(self):
        for marker in ("begin_ns", "end_ns"):
            p = self.paths[0] / "displays.json"
            d = json.loads(p.read_bytes())
            d[marker] = 0 if marker == "begin_ns" else 101 * NS
            p.write_text(json.dumps(d))
            self.assertIn(
                "CoreGraphics probe outside submission window", run_summary(p.parent)["errors"]
            )
            d[marker] = 10 * NS if marker == "begin_ns" else 16 * NS
            p.write_text(json.dumps(d))

    def test_native_errors_and_an_earlier_lease_failure_are_retained(self):
        p = self.paths[1] / "window.json"
        d = json.loads(p.read_bytes())
        d["samples"].insert(0, {"audio": {"underflows": 1}, "awake": "failed"})
        d["samples"][-1]["video"]["codec"] = "H264"
        p.write_text(json.dumps(d))
        self.assertEqual(
            run_summary(p.parent)["errors"],
            [
                "incomplete or changed native media path",
                "native silent audio continuity",
                "native display lease",
            ],
        )

    def test_ambiguous_resources_and_per_arm_changes_are_rejected(self):
        self.runs[2]["steady_resources"]["web_runtime"]["max"] = 1
        self.runs[2]["probe"]["qa_environment"]["AUDIO_DRIFT"] = "1"
        self.runs[0]["schedule"]["language"] = "zh-CN"
        self.runs[3]["sha256"] = "other"
        self.runs[2]["capture_ns"] = self.runs[1]["capture_ns"]
        errors = "\n".join(compare(self.runs)["errors"])
        for term in (
            "overlapping",
            "unexpected web_runtime",
            "non-default",
            "settings",
            "decoder changed within reference",
            "decoder changed within native",
        ):
            self.assertIn(term, errors)
        with self.assertRaises(ValueError):
            resource_window([{"sampled_ns": 5}, {"sampled_ns": 5}], 0, 10)

    def test_missing_and_partial_records_fail_closed(self):
        p = self.paths[1] / "present.bin"
        p.write_bytes(b"123")
        with self.assertRaises(struct.error):
            run_summary(p.parent)
        p.unlink()
        self.assertIn("short media session", run_summary(p.parent)["errors"])


if __name__ == "__main__":
    unittest.main()
