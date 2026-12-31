"""Local fixture sockets and simulated packets. No ADB, LAN or account access."""

import base64
import json
from unittest import TestCase
from unittest.mock import Mock, patch

if __package__:
    from . import lan_forward, lan_observe, probe
else:
    import lan_forward
    import lan_observe
    import probe


class LanSafety(TestCase):
    def test_exact_payload_layout_rejects_truncation(self):
        pin = bytes(range(32))
        data = lan_observe.block(pin, b"fixture\r\nfixture-pass\r\n")
        self.assertEqual(len(data), 160)
        self.assertEqual(data[:2], b"\x07\x0c")
        self.assertEqual(data[2:34], pin)
        self.assertEqual(data[34:41], b"fixture")
        self.assertEqual(data[97:109], b"fixture-pass")
        for invalid in (
            b"",
            b"text\n",
            b"\ntest",
            b"x\ny\nextra",
            b"x\0y\nz",
            b"a" * 64 + b"\ntest",
        ):
            with self.assertRaises(probe.ProbeError):
                lan_observe.block(pin, invalid)
        with self.assertRaises(probe.ProbeError):
            lan_observe.block(b"bad", b"x\ny")

    def test_windows_text_stdin_cannot_shorten_the_checked_fifo_block(self):
        emulator = Mock(serial="emulator-5588")
        emulator.shell.return_value = "fifo"
        running = Mock()
        running.poll.return_value = None
        for pin in (bytes(range(32)), b"\r\n" * 16, b"\x1a" * 32):
            payload = lan_observe.block(pin, b"fixture\nfixture-pass")
            written = []

            def sink(args, payload=payload, written=written, **values):
                encoded = values["input"]
                self.assertNotIn("fixture", " ".join(args))
                self.assertIn("test -p /proc/self/fd/3 && base64 -d >&3", args[-1])
                self.assertTrue(encoded.isascii())
                self.assertFalse(any(b in encoded for b in b"\r\n\x1a"))
                self.assertEqual(base64.b64decode(encoded, validate=True), payload)
                written.append(encoded)
                return Mock(returncode=0)

            with patch.object(lan_observe.subprocess, "run", side_effect=sink):
                lan_observe.Emulator.write_pipe(emulator, "a" * 24, payload, running)
            self.assertEqual(len(written), 1)
            self.assertEqual(written[0], bytes(len(written[0])))

    def test_only_private_lan_addresses_on_live_path(self):
        for allowed in ("192.168.0.1", "10.1.2.3", "172.31.1.2"):
            self.assertEqual(lan_observe.private_v4(allowed), allowed)
        for denied in (
            "127.0.0.1",
            "169.254.1.1",
            "192.0.2.1",
            "172.32.0.1",
            "0.0.0.0",
            "224.0.0.251",
        ):
            with self.assertRaises(probe.ProbeError):
                lan_observe.private_v4(denied)

    def test_fixture_keeps_host_media_ports_free(self):
        with lan_forward.Forward(("127.0.0.1", 5900), True, Mock()) as bridge:
            self.assertEqual(len(bridge.udp), 2)
            for sock in bridge.udp:
                address, port = sock.getsockname()
                self.assertEqual(address, "127.0.0.1")
                self.assertNotIn(port, (0, 5900, 5901))

    def test_media_ingress_cannot_change_feedback_target(self):
        peer = "192.168.10.8"
        bridge = lan_forward.Forward((peer, 5900), True)
        bridge.udp = [Mock(), Mock()]
        data = b"x" * 50
        for address in (("127.0.0.1", 5900), (peer, 80)):
            self.assertIsNone(bridge.packet(0, data, address))
        self.assertIsNone(bridge.packet(0, b"short", (peer, 5000)))
        self.assertIsNone(bridge.packet(0, b"x" * 4097, (peer, 5000)))
        bridge.feedback(0, b"demo")
        bridge.udp[0].sendto.assert_not_called()
        self.assertEqual(bridge.packet(1, data, (peer, 5901)), b"\x01\x17\x0d\x00\x32" + data)
        self.assertIsNone(bridge.packet(1, data, (peer, 5931)))
        bridge.feedback(1, b"demo")
        bridge.udp[1].sendto.assert_called_once_with(b"demo", (peer, 5901))

    def test_surface_measurements_only_use_the_observer_and_selected_layer(self):
        sampler = lan_observe.ObserverSurface(None)
        component = lan_observe.TARGET + "/top.qyvega.hu.input.InputTestActivity"
        main = component + "#167"
        direct = "SurfaceView[" + component + "](BLAST)#32"
        other = main.replace("input.InputTestActivity", "MainActivity")
        self.assertEqual(sampler._layers(f"{other}\n{main}\n{direct}"), [main, direct])
        start = 7_000_000_000
        end = start + 15_000_000_000
        for name, step in ((main, 20_000_000), (direct, 10_000_000)):
            slots = "\n".join(f"0 {t} 0" for t in range(start, end + 1, step))
            sampler.observe(name, f"{step}\n" + slots)
        sample = {"sampleMs": 15000, "passed": True, "sampleVisible": True, "directLayer": True}
        self.assertEqual(sampler.summarize(sample, start, end)["fps"], 100)
        sample["directLayer"] = False
        self.assertEqual(sampler.summarize(sample, start, end)["fps"], 50)
        for field in ("directLayer", "sampleVisible", "sampleMs", "passed"):
            invalid = dict(sample)
            del invalid[field]
            self.assertFalse(sampler.summarize(invalid, start, end)["valid"])
        self.assertFalse(sampler.summarize(sample, start + 500_000_000, end)["valid"])

    def test_report_has_no_untrusted_fields(self):
        def show(row, code=-1):
            return (f"INSTRUMENTATION_RESULT: huLan={json.dumps(row)}\nINSTRUMENTATION_CODE: {code}").encode()

        summary = {
            "passed": True,
            "stage": "done",
            "authMs": 41,
            "sessionCode": -1,
            "sampleMs": 5002,
        }
        self.assertEqual(lan_observe.observation(show(summary)), summary)
        for invalid in (
            {"secret": "demo"},
            {"authMs": "x"},
            {"authMs": float("nan")},
            {"stage": "other"},
        ):
            with self.assertRaises(probe.ProbeError):
                lan_observe.observation(show({**summary, **invalid}))
        with self.assertRaises(probe.ProbeError):
            lan_observe.observation(show(summary, 0))

    def test_identity_mismatch_needs_exact_host_error_and_no_login(self):
        bridge = lan_forward.Forward(("127.0.0.1", 5900), False)
        bridge.counters["tcpAccepted"] = 1
        report = {
            "forward": bridge.counters,
            "mismatchPin": True,
            "fixtureStats": {"authenticated": False},
            "android": {"passed": False, "sessionCode": 3},
        }
        self.assertTrue(lan_observe.assess(report))
        for code in (1, 2, 4, 5, -1):
            self.assertFalse(lan_observe.assess(dict(report, android={"passed": False, "sessionCode": code})))
        report["fixtureStats"]["authenticated"] = True
        self.assertFalse(lan_observe.assess(report))

    def test_fixture_interactions_and_dropped_packets_fail_the_run(self):
        bridge = lan_forward.Forward(("127.0.0.1", 5900), True)
        bridge.counters.update(tcpAccepted=1, video=10, videoFeedback=2)
        stats = {"authenticated": True, "encrypted": True}
        report = {
            "forward": bridge.counters,
            "android": {"passed": True, "sampleMs": 5100, "commits": 1, "payloadType": 123},
            "mismatchPin": False,
            "fixtureStats": stats,
            "mode": "h264",
            "seconds": 5,
            "synthetic": True,
        }
        self.assertTrue(lan_observe.assess(report))
        self.assertFalse(lan_observe.assess(dict(report, mode="hevc")))
        self.assertTrue(lan_observe.assess(dict(report, mode="auto")))
        hevc = dict(report, android={**report["android"], "payloadType": 100})
        for variant in ("baseline", "cadence", "parallel", "combined", "planes"):
            actual = dict(
                hevc["android"],
                activeCadence=variant in ("cadence", "combined", "planes"),
                videoStarts=1,
                videoEnds=1,
                mediaThreads=0,
                releaseErrors=0,
                planarHevc=True,
                planeSlots=variant == "planes",
                parallelHevc=variant in ("parallel", "combined", "planes"),
            )
            attempt = dict(hevc, android=actual, mode="hevc", variant=variant)
            self.assertTrue(lan_observe.assess(attempt))
            for field in ("activeCadence", "parallelHevc", "planeSlots"):
                wrong = {**actual, field: not actual[field]}
                self.assertFalse(lan_observe.assess(dict(attempt, android=wrong)))
            for metric in (
                {"failureCode": 1},
                {"forwardingFailed": True},
                {"videoEnds": 0},
                {"videoStarts": 0, "videoEnds": 0},
                {"mediaThreads": 1},
                {"releaseErrors": 1},
            ):
                self.assertFalse(lan_observe.assess(dict(attempt, android={**actual, **metric})))
        self.assertFalse(lan_observe.assess(hevc))
        self.assertTrue(lan_observe.assess(dict(hevc, mode="hevc")))
        self.assertTrue(lan_observe.assess(dict(hevc, mode="auto")))
        for key in ("keys", "pointers", "clipboardToMac", "rejectedFeedback"):
            self.assertFalse(lan_observe.assess(dict(report, fixtureStats={**stats, key: 1})))
        bridge.counters["unmatched"] = 1
        self.assertFalse(lan_observe.assess(report))
