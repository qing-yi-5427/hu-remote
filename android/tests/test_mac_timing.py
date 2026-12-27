"""No network, subprocess, fixture credentials, or Mac required."""
from contextlib import nullcontext
import ctypes as C
import io
import json
import struct
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import mac_timing as timing
else:
    import mac_timing as timing

agent = timing.agent
PEER = "192.168.7.31"
TOKEN = "02af" * 8
PREFIX = b"HUT1" + bytes.fromhex(TOKEN)


class Simulation:
    def __init__(self):
        self.now = 0
        self.sent = []
        self.ready = 0

    def send(self, payload):
        self.sent.append(payload)
        self.now += 50_000
        return len(payload)

    def wait(self, delay):
        self.now += round(delay * 1e9)

    def start(self):
        self.ready += 1

    def run(self, seconds=1, tx=True):
        return agent.run(self, PREFIX, seconds, (lambda: self.now // 1000) if tx else None,
                         self.start, self.wait, lambda: self.now)


class TimingTests(unittest.TestCase):
    def test_only_fixed_private_timing_probes(self):
        self.assertEqual(agent.PORT, 15931)
        with patch.object(timing, "_remote") as remote:
            for args in (("127.0.0.1", TOKEN, 3), ("192.0.2.1", TOKEN, 3), ("host", TOKEN, 3),
                         (PEER, "00" * 15, 3), (PEER, "x" * 32, 3), (PEER, TOKEN, 211),
                         (PEER, TOKEN, False), (PEER, TOKEN, 1.0), (PEER, TOKEN, 0)):
                with self.assertRaises(ValueError), timing.mac_timing(*args):
                    pass
            remote.assert_not_called()
        self.assertEqual(agent.configuration(PEER, TOKEN, 210), PREFIX)

    def test_deadlines_and_size_at_ceiling(self):
        sim = Simulation()
        result = sim.run(210)
        self.assertEqual(sim.ready, 1)
        self.assertEqual(len(result["probes"]), 10500)
        self.assertEqual(len(result["tx"]), 20999)
        self.assertEqual(result["probes"][-1], [10499, 209980050])
        self.assertEqual(result["tx"][0], [10000, 10000])
        self.assertEqual(result["tx"][1], [20050, 10050])
        self.assertEqual(result["skippedSlots"], 0)
        for i, payload in enumerate(sim.sent):
            self.assertEqual(payload, PREFIX + i.to_bytes(4, "big"))
        self.assertEqual(timing._parse(json.dumps(result).encode() + b"\nHUT_CLEANED\n", 210), result)

    def test_delayed_wake_does_not_burst_or_fabricate_loss(self):
        sim = Simulation()
        advance = sim.wait

        def blocked(delay):
            advance(delay)
            if sim.now == 30_000_000:
                sim.now += 100_000_000

        sim.wait = blocked
        result = sim.run()
        self.assertEqual(result["probes"][:4], [[0, 50], [1, 20050], [2, 130050], [3, 140050]])
        self.assertEqual(result["tx"][2], [130050, 110000])
        self.assertEqual(result["txMissedSlots"], 10)
        self.assertEqual(result["skippedSlots"], 4)
        self.assertEqual(len(result["probes"]), 46)

    def test_counter_reset_and_unavailable_are_not_zero_traffic(self):
        sim = Simulation()
        counter = iter([150, 350, 320])
        result = agent.run(sim, PREFIX, 1, lambda: next(counter), sim.start, sim.wait, lambda: sim.now)
        self.assertEqual(result["tx"], [[10000, 200]])
        self.assertEqual((result["txAvailable"], result["txReadErrors"]), (0, 1))
        sim = Simulation()
        sim.wait = lambda _: len(sim.sent) == 1
        result = sim.run(tx=False)
        self.assertEqual((result["txAvailable"], result["tx"], result["probes"]), (0, [], [[0, 50]]))

    def test_indexed_ifmib_reads_only_selected_interface(self):
        lib = Mock()

        def sysctl(mib, count, data, size, write, write_len):
            self.assertEqual(list(mib), [4, 18, 0, 2, 7, 1])
            self.assertEqual((count, write, write_len), (6, None, 0))
            data.value = b"en7"
            struct.pack_into("=Q", data, 124, 2**36 + 12)
            C.cast(size, C.POINTER(C.c_size_t))[0] = 180
            return 0

        lib.sysctl.side_effect = sysctl
        read = agent.counter(lib, 7)
        with patch.object(agent.socket, "if_nametoindex", side_effect=[7, 2]):
            self.assertEqual(read(), 2**36 + 12)
            self.assertIsNone(read())

    def test_local_address_must_identify_one_interface(self):
        lib = Mock()
        local = C.create_string_buffer(b"\x10\x02\0\0\x0a\x00\x00\x02")
        other = C.create_string_buffer(b"\x10\x02\0\0\x0a\x00\x00\x03")
        matched = agent.IfAddr(None, b"en7", 1, C.addressof(local))
        first = agent.IfAddr(C.pointer(matched), b"en5", 1, C.addressof(other))

        def getifaddrs(head):
            C.cast(head, C.POINTER(C.POINTER(agent.IfAddr)))[0] = C.pointer(first)
            return 0

        lib.getifaddrs.side_effect = getifaddrs
        sock = Mock()
        sock.getsockname.return_value = ("10.0.0.2", 1234)
        with patch.object(agent.socket, "if_nametoindex", side_effect={"en7": 7, "en5": 5}.__getitem__) as lookup:
            self.assertEqual(agent.interface_index(lib, sock), 7)
            lookup.assert_called_once_with("en7")
            first.addr = C.addressof(local)
            self.assertIsNone(agent.interface_index(lib, sock))
            self.assertEqual(lib.freeifaddrs.call_count, 2)

    def test_transient_failure_has_no_send_stamp_or_phantom_sequence(self):
        sim = Simulation()
        send = sim.send

        def transient(packet):
            if sim.now == 20_000_000:
                raise BlockingIOError()
            return send(packet)

        sim.send = transient
        result = sim.run(tx=False)
        self.assertEqual(result["sendErrors"], 1)
        self.assertEqual(len(result["probes"]), 49)
        self.assertEqual(result["probes"][:2], [[0, 50], [1, 40050]])
        self.assertEqual(sim.sent[1], PREFIX + b"\0\0\0\1")

    def test_context_drains_and_checks_cleanup_on_caller_failure(self):
        process = Mock(returncode=0, stdin=io.BytesIO(), stdout=io.BytesIO(b"HUT_ARMED\nHUT_READY\n"))
        report = Simulation().run()
        process.communicate.return_value = (json.dumps(report).encode() + b"\nHUT_CLEANED\n", None)
        with patch.object(timing, "_remote", return_value=nullcontext(process)) as remote:
            with self.assertRaisesRegex(RuntimeError, "caller"), timing.mac_timing(PEER, TOKEN, 1) as probe:
                self.assertLessEqual(*probe.start_bounds_ns)
                raise RuntimeError("caller")
            self.assertEqual(probe.report, report)
            self.assertEqual(probe.stop(), report)
            process.communicate.assert_called_once()
            command = remote.call_args.args[0]
            self.assertNotIn(TOKEN, command)
            self.assertNotIn(PEER, command)
            self.assertEqual(process.stdin.getvalue(), f"{PEER} {TOKEN} 1\ngo\n".encode())

    def test_reject_missing_cleanup_unknown_fields_and_corrupt_rows(self):
        report = Simulation().run()
        with self.assertRaises(ValueError):
            timing._parse(json.dumps(report).encode() + b"\n", 1)
        for change in (dict(extra=7), dict(probes=[[0, 1], [2, 2]]), dict(tx=[[100, -1]]),
                       dict(tx=[[200, 3], [100, 5]]), dict(txAvailable=True)):
            with self.assertRaises(ValueError):
                timing._parse(json.dumps(dict(report, **change)).encode() + b"\nHUT_CLEANED\n", 1)
