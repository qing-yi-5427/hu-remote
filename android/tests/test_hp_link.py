"""Offline timing checks. No sockets, subprocesses or device access."""
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import hp_link
    from .hp_link import private_address, read_trace, timing
    from .link_correlation import compare_scans
    from .link_wifi_trial import phases, radio_samples
else:
    import hp_link
    from hp_link import private_address, read_trace, timing
    from link_correlation import compare_scans
    from link_wifi_trial import phases, radio_samples


MS = 1_000_000


def rows(times, ages=None):
    return [[i, t*MS, (ages[i]*MS if ages else 0), 0, 0] for i, t in enumerate(times)]


def sent(times):
    return [[i, t*1000] for i, t in enumerate(times)]


def radio_series(*snapshots):
    lines = []
    for i, snapshot in enumerate(snapshots):
        parts = [f"timestamp_ms={5000+i*100},rssi=-55,is_low_latency_activated=true"]
        for radio, total, extra in snapshot:
            parts.append(f"Radio Stats from radio_id={radio},scan_time_ms={total},{extra}")
        parts.append(f"total_radio_on_time_ms=10000,total_scan_time_ms={200+i*10},"
                     f"total_roam_scan_time_ms={90+i},radio_id=0,ssid=NEVER_EXPORT")
        lines.append(",".join(parts))
    return radio_samples("\n".join(lines), 4000*MS, [(0, 4000*MS, 5000*MS)], 6000*MS)


class LinkTimingTest(unittest.TestCase):
    def test_radio_samples_only_keep_relative_time_and_consecutive_scan_deltas(self):
        def row(at, active, rssi, totals):
            return (f"timestamp_ms={at} rssi={rssi} is_low_latency_activated={active} "
                    + " ".join(f"scan_time_ms={v}" for v in totals)
                    + " ssid=NOT_FOR_EXPORT roam_scan_time_ms=1000")
        log = "\n".join([
            row(2999, "false", -45, [1, 2]),
            row(3001, "false", -41, [8, 12]),
            row(3002, "true", 0, [11, 13]),
            row(3020, "true", -41, [8, 17]),
            row(3020, "true", -41, [8, 18]),
            row(3030, "false", -41, [5, 10]),
            row(3040, "false", -41, [6]),
            row(6000, "false", -41, [7]),
        ])
        clocks = [(0, 2000*MS, 3000*MS), (1, 3000*MS, 4000*MS)]
        self.assertEqual(radio_samples(log, 2000*MS, clocks, 4000*MS), [
            dict(atMs=1.0, active=False, scanDeltaMs=None),
            dict(atMs=20.0, active=True, scanDeltaMs=[0, 5]),
            dict(atMs=30.0, active=False, scanDeltaMs=None),
            dict(atMs=40.0, active=False, scanDeltaMs=None),
        ])
        self.assertEqual(radio_samples(log, 2000*MS, clocks+[(2,3100*MS,4150*MS)], 4000*MS), [])
        self.assertEqual(radio_samples(log, 2000*MS, [], 4000*MS), [])

    def test_radio_types_pair_by_id_and_never_double_count_or_export_identifiers(self):
        def radio(ident, n):
            return (ident, n*12, f"roam_scan_time_ms={n},background_scan_time_ms={n*2},"
                    f"nan_scan_time_ms=0,pno_scan_time_ms={n*3},hotspot_2_scan_time_ms={n*4}")
        series = radio_series([radio(4, 10), radio(2, 5)], [radio(2, 6), radio(4, 12)])
        self.assertEqual(series, [
            dict(atMs=0, active=True, scanDeltaMs=None),
            dict(atMs=100, active=True, scanDeltaMs=[12, 24],
                 scanByTypeMs=dict(roam=3, background=6, nan=0, pno=9, hotspot2=12)),
        ])
        times = [0, 20, 40, 60, 80, 100]
        report = dict(pc=rows(times), sent=sent(times), uncertaintyMs=0, radio=series)
        enriched = compare_scans(report)
        del series[1]["scanByTypeMs"]
        self.assertEqual(enriched, compare_scans(report))
        self.assertEqual(enriched["pc"]["counts"]["increased"]["complete"], 1)

    def test_radio_types_require_two_complete_monotonic_samples_for_each_counter(self):
        def snapshot(a, b):
            return [(0, 100, f"pno_scan_time_ms=2,roam_scan_time_ms={a}"),
                    (1, 200, "pno_scan_time_ms=3," + b)]
        series = radio_series(snapshot(4, "roam_scan_time_ms=10"),
                              snapshot(14, "roam_scan_time_ms=0"),  # a reset hidden by the sum
                              snapshot(14, ""), snapshot(14, "roam_scan_time_ms=1"),
                              snapshot(14, "roam_scan_time_ms=1,roam_scan_time_ms=1"),
                              snapshot(14, "roam_scan_time_ms=1"), snapshot(14, "roam_scan_time_ms=2"))
        for sample in series[1:-1]:
            self.assertEqual(sample["scanByTypeMs"], dict(pno=0))
        self.assertEqual(series[-1]["scanByTypeMs"], dict(pno=0, roam=1))

    def test_radio_reset_or_ambiguous_identity_invalidates_full_interval(self):
        def radio(ident, n):
            return (ident, n, "roam_scan_time_ms=10")
        start = [radio(1, 50), radio(2, 60)]
        for other in ([radio(1, 20), radio(2, 90)], [radio(1, 50), radio(3, 60)],
                      [radio(1, 50), radio(1, 60)], [radio(1, 50), radio(2, -1)]):
            with self.subTest(other=other):
                _, sample = radio_series(start, other)
                self.assertEqual(sample, dict(atMs=100, active=True, scanDeltaMs=None))

    def test_scheduling_gap(self):
        # The driver still delivered each marker on time, but three
        # buffered packets were read together after a deschedule.
        result = timing(rows([0, 110, 111, 112], [0, 90, 71, 52]), sent([0, 20, 40, 60]))
        self.assertEqual(result["readsMs"]["over50"], 1)
        self.assertEqual(result["kernelMs"]["over50"], 0)
        self.assertEqual(result["queueMs"]["maximum"], 90)
        self.assertEqual(result["gaps"][0]["kernelMs"], 20)

    def test_network_gap_before_kernel(self):
        result = timing(rows([0, 103, 104, 105]), sent([0, 20, 40, 60]))
        self.assertEqual(result["excessMs"]["maximum"], 83)
        self.assertEqual(result["kernelMs"]["over50"], 1)
        self.assertEqual(result["queueMs"]["over50"], 0)

    def test_sender_gap(self):
        result = timing(rows([0, 100, 120]), sent([0, 100, 120]))
        self.assertEqual(result["sendsMs"]["over50"], 1)
        self.assertEqual(result["excessMs"]["maximum"], 0)

    def test_drop_is_not_a_matched_stall(self):
        samples = rows([0, 20, 40, 60, 80])
        result = timing([samples[0], samples[3], samples[4]], sent([0, 20, 40, 60, 80]))
        self.assertEqual((result["missing"], result["matchedIntervals"]), (2, 1))
        self.assertFalse(result["gaps"][0]["matched"])
        self.assertIsNone(result["gaps"][0]["excessMs"])

    def test_step_or_suspend(self):
        for field in (3, 4):
            with self.subTest(field=field):
                samples = rows([0, 102, 122])
                samples[1][field] = samples[2][field] = 4*MS
                report = timing(samples, sent([0, 20, 40]))
                self.assertIsNone(report["gaps"][0]["kernelMs"])
                self.assertEqual(report["invalidIntervals"], 1)

    def test_repeated_endpoint_outside_window_is_still_ambiguous(self):
        obs = rows([0, 75, 76, 77, 97])
        for row in obs[2:]:
            row[0] -= 1
        tx = sent([0, 20, 40, 60])
        result = timing(obs, tx)
        self.assertEqual(result["duplicates"], 1)
        self.assertEqual(result["matchedIntervals"], 1)
        self.assertFalse(result["gaps"][0]["matched"])
        self.assertEqual(result["kernelMs"]["over50"], 0)
        cropped = timing(obs, tx, 0, 76*MS)
        self.assertFalse(cropped["gaps"][0]["matched"])
        self.assertEqual(cropped["matchedIntervals"], 0)

    def test_missing_and_reversed_stamps(self):
        for age in (-1, 60*MS):
            samples = rows([0, 20, 40])
            samples[1][2] = age
            report = timing(samples, sent([0, 20, 40]))
            self.assertEqual(report["invalidIntervals"], 2 if age == -1 else 1)

    def test_exact_fifty_is_not_counted(self):
        self.assertEqual(timing(rows([0, 50]), sent([0, 50]))["gaps"], [])

    def test_boundaries_are_not_joined(self):
        x = timing(rows([0, 100, 120, 140, 240]), sent([0, 20, 40, 60, 80]), 100*MS, 200*MS)
        self.assertEqual(x["received"], 3)
        self.assertEqual(x["missing"], 0)
        self.assertFalse(x["gaps"])

    def test_trace_framing(self):
        x = read_trace("R 0 1 3000 300 0 0\nR 1 1 4000 100 1 0\nEND 2 30 0 0 1\n")
        self.assertEqual((len(x["pc"]),len(x["mac"])), (1,1))
        for suffix in ("", "END 1 0 0 0 0", "END 2 0 0 0 1", "END 1 0 1 0 1", "END 1 0 0 0 1\nx"):
            with self.assertRaises(ValueError):
                read_trace("R 0 1 3000 300 0 0\n"+suffix)

    def test_control_is_private_only(self):
        for addr in ("::1", "127.0.0.1", "169.254.12.1", "255.255.255.255", "192.0.2.1", "router.local"):
            with self.assertRaises(ValueError):
                private_address(addr)
        self.assertEqual(private_address("10.12.10.4"), "10.12.10.4")

    def test_four_blocks_only(self):
        lines = ["READY", "BLOCK 0 false 0","BLOCK 1 true 4000000000","BLOCK 2 true 8000000000",
                 "BLOCK 3 false 12000000000","END 16000000000"]
        self.assertEqual(len(phases("\n".join(lines),"abba",4)),4)
        for bad in (lines[:-1],lines+["ABORT 16000000001"],lines[:3]+lines[4:],lines[:3]+lines[2:]):
            with self.assertRaises(ValueError if "ABORT" not in bad[-1] else RuntimeError):
                phases("\n".join(bad),"abba",4)


class DuplexTest(unittest.TestCase):
    @staticmethod
    def trace(burst=True):
        # Android relative times lead the PC by 500 ms. A 2 ms path
        # each way bounds the offset to a 4 ms interval.
        times = list(range(0, 1000, 20))
        arrivals = [502+t for t in times]
        arrivals[10:15] = range(782, 787)
        up = [[i, (522+t)*MS] for i, t in enumerate(times)]
        returned = [[i, (24+t)*MS] for i, t in enumerate(times)]
        if burst:
            for i in range(9, 14):
                returned[i][1] = (284+i-9)*MS
        return dict(pc=rows(arrivals), sent=sent(times), uplink=dict(
            sent=up, received=returned, invalid=0, skippedSlots=0, errors=[]))

    def test_paired_kernel_and_pc_read_gap(self):
        s = hp_link.duplex_timing(self.trace())
        self.assertEqual(s["offsetBasis"], "legacy-send-return-estimate")
        self.assertEqual((s["downlinkGaps"], s["paired"], s["inconclusive"]), (1, 1, 0))
        e, = s["events"]
        self.assertEqual((e["offsetWidthMs"], e["readMs"], e["sendMs"]), (4, 100, 20))

    def bracketed(self):
        d = self.trace()
        # Send returns 6 ms after entry, even though packets can arrive
        # after just 2 ms. Return-based clock constraints would cross.
        for lane, unit in [(d, 1000), (d["uplink"], 1)]:
            lane["sendStartedNs"] = [[seq, t*unit] for seq, t in lane["sent"]]
            for stamp in lane["sent"]:
                stamp[1] += 6*MS//unit
        return d

    def test_delivery_before_send_returns_still_bounds_clocks(self):
        d = self.bracketed()
        for row in d["pc"]:
            row[1] += MS
            row[2] += MS
        result = hp_link.duplex_timing(d)
        self.assertEqual(result["offsetBasis"], "send-start-and-read")
        e, = result["events"]
        self.assertIs(e["paired"], True)
        # The additional reader delay widens the range, not the kernel gap.
        self.assertEqual((e["offsetWidthMs"], e["kernelMs"]), (5, 100))

    def test_slow_send_may_hide_a_sender_gap(self):
        d = self.bracketed()
        d["sendStartedNs"][9][1] = 169*MS
        d["sent"][10][1] = 219_000  # truncated us: possibly > 50 ms from prior start
        e, = hp_link.duplex_timing(d)["events"]
        self.assertTrue(e["sendUncertain"])
        self.assertIsNone(e["paired"])
        d = self.bracketed()
        d["uplink"]["sendStartedNs"][8][1] = 668*MS
        d["uplink"]["sent"][9][1] = 719*MS
        self.assertEqual(hp_link.duplex_timing(d)["inconclusive"], 1)

    def test_incomplete_or_overlapping_send_windows_rejected(self):
        for change in ("mixed", "missing", "overlap", "reversed", "sequence"):
            d = self.bracketed()
            starts = d["sendStartedNs"]
            if change == "mixed":
                del d["uplink"]["sendStartedNs"]
            elif change == "missing":
                starts.pop()
            elif change == "overlap":
                starts[1][1] = 3*MS
            elif change == "reversed":
                starts[1][1] = 27*MS
            else:
                starts[1][0] = 2
            with self.subTest(change=change), self.assertRaises(ValueError):
                hp_link.duplex_timing(d)

    def test_sender_stamps_before_and_after_send(self):
        s = hp_link.Sender.__new__(hp_link.Sender)
        s.reader, s.sock, s.stop = Mock(), Mock(), Mock()
        s.stop.is_set.side_effect = [False, True]
        s.duration, s.loaded, s.tag = 2, False, bytes(16)
        s.sent, s.send_started_ns, s.problem = [], [], None
        stamps = iter([100, 101, 123, 456, 6100])
        # Consume a clock tick inside the mock call to assert stamp order.
        s.sock.send.side_effect = lambda _: next(stamps)
        with patch.object(hp_link.time, "perf_counter_ns", side_effect=stamps):
            s._run()
        self.assertIsNone(s.problem)
        self.assertEqual(s.send_started_ns, [[0, 23]])
        self.assertEqual(s.sent, [[0, 6]])

    def test_downlink_only(self):
        s = hp_link.duplex_timing(self.trace(False))
        self.assertEqual((s["downlinkGaps"], s["paired"], s["inconclusive"]), (1, 0, 0))
        self.assertEqual(s["events"][0]["maxReadMs"], 20)

    def test_unknown_on_sender_pause_loss_or_clock_uncertainty(self):
        for reason in ("pause", "drop", "clock", "empty", "duplicate"):
            with self.subTest(reason=reason):
                d = self.trace(False)
                up = d["uplink"]
                if reason == "pause":
                    for lane in ("sent", "received"):
                        for r in up[lane][9:]:
                            r[1] += 80*MS
                elif reason == "drop":
                    del up["received"][9:13]
                elif reason == "clock":
                    for r in up["received"]:
                        r[1] += 50*MS
                elif reason == "empty":
                    up["received"].clear()
                else:
                    up["received"].insert(9, up["received"][9])
                s = hp_link.duplex_timing(d)
                self.assertEqual((s["paired"], s["inconclusive"]), (0, 1))
                self.assertIsNone(s["events"][0]["paired"])

    def test_uplink_framing_and_error_counts(self):
        pre = "R 0 0 1000000 400 0 0\n"
        end = "END 1 0 0 0 1\n"
        samples = "U 0 21000000 0\nU 1 41000000 11\nUP 2 1\n"
        x = read_trace(pre+samples+end, duplex=True)["uplink"]
        self.assertEqual(x, dict(sent=[[0, 21*MS]], errors=[[1, 41*MS, 11]], skippedSlots=1))
        v2 = "U 0 21000000 0 20000000\nU 1 41000000 11 40000000\nUP 2 1\n"
        y = read_trace(pre+v2+end, duplex=True)["uplink"]
        self.assertEqual(y, dict(x, sendStartedNs=[[0, 20*MS]]))
        for bad in ("U 0 21000000 0 22000000\nUP 1 0\n", v2.replace(" 40000000", ""),
                    v2.replace(" 40000000", " 19000000")):
            with self.assertRaises(ValueError):
                read_trace(pre+bad+end, duplex=True)
        with self.assertRaises(ValueError):
            read_trace(pre+samples+end)
        for bad in ("", "UP 1 0\n", "U 1 21000000 0\nUP 1 0\n", "UP 0 18001\n",
                    "U 0 21000000 0\nU 1 21000000 0\nUP 2 0\n", "UP 0 0\nUP 0 0\n"):
            with self.assertRaises(ValueError):
                read_trace(pre+bad+end, duplex=True)

    def test_pc_reader_checks_session_and_format_without_socket(self):
        s = hp_link.Sender.__new__(hp_link.Sender)
        s.tag, s.origin_ns = b"x"*16, 100
        s.received, s.invalid, s.problem = [], 0, None
        s.sock, s.read_stop = Mock(), Mock()
        valid = b"HUU1" + s.tag + bytes(4)
        packets = [b"", valid+b"!", b"HUT1"+valid[4:], b"HUU1"+bytes(20), valid]
        s.sock.recv.side_effect = packets
        s.read_stop.is_set.side_effect = [False]*len(packets)+[True]
        with patch.object(hp_link.select, "select", return_value=([s.sock], [], [])), \
                patch.object(hp_link.time, "perf_counter_ns", return_value=400):
            s._read()
        self.assertIsNone(s.problem)
        self.assertEqual((s.received, s.invalid), ([[0, 300]], 4))

    def test_duplex_cannot_be_combined_with_mac(self):
        with patch.object(hp_link, "tablet") as device:
            with self.assertRaises(ValueError):
                with hp_link.link_trace([], None, 5, mac="10.0.0.1", duplex=True):
                    self.fail("A mixed test must never start")
            device.assert_not_called()

    def test_session_keeps_phone_and_time_origins(self):
        # Mock every external boundary, including path checks and process cleanup.
        for duplex in (False, True):
            with self.subTest(duplex=duplex), patch.object(hp_link, "Path") as path, \
                    patch.object(hp_link, "tablet", return_value="10.0.0.1") as device, \
                    patch.object(hp_link, "adb_call") as adb, patch.object(hp_link, "Sender") as create, \
                    patch.object(hp_link.subprocess, "Popen") as start:
                binary = path.return_value
                binary.name, binary.stat.return_value.st_size = "hp-link", 1
                binary.is_symlink.return_value = False
                binary.read_bytes.return_value = b"x"
                adb.return_value = hp_link.hashlib.sha256(b"x").hexdigest()
                sender = create.return_value
                sender.pc, sender.origin_ns, sender.problem = "10.0.0.2", 777, None
                sender.sent, sender.bulks, sender.bulk_times = sent([0, 20]), 0, []
                sender.sock.getsockname.return_value = (sender.pc, 54321)
                sender.reader = Mock() if duplex else None
                sender.received, sender.invalid = [[0, 23*MS]], 0
                proc = start.return_value
                proc.returncode = 0
                proc.stdout.readline.return_value = b"READY 999 35 0\n"
                trace = b"R 0 0 1000000 0 0 0\nR 0 1 21000000 0 0 0\n"
                if duplex:
                    trace += b"U 0 21000000 0\nUP 1 0\n"
                proc.communicate.return_value = (trace+b"END 2 0 0 0 1\n", b"")
                with hp_link.link_trace([], "hp-link", 5, phone=True, duplex=duplex) as (data, _, _):
                    sender.worker.start.assert_called_once_with()
                device.assert_called_once_with([], phone=True)
                sender.finish.assert_called_once_with()
                self.assertEqual((data["originNs"], data["senderOriginNs"]), (999, 777))
                self.assertEqual("uplink" in data, duplex)
                command = start.call_args.args[0]
                if duplex:
                    self.assertEqual(command[-2:], ["--duplex", "54321"])
                    self.assertEqual(data["uplink"]["summary"]["received"], 1)
                else:
                    self.assertNotIn("--duplex", command)
