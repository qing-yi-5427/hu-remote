import io
import queue
import unittest
from types import SimpleNamespace

from sample_job import ProcessSampler, verify_target


class SamplerTests(unittest.TestCase):
    def test_requires_named_job_and_active_member(self):
        name = "HuAB_" + "1a" * 16
        verify_target(name, 123, (12, 123))
        for other, pid in [(name, 0), (name, True), (name, 124), (name[:-1], 12), ("other", 12)]:
            with self.subTest(name=other, pid=pid), self.assertRaises(ValueError):
                verify_target(other, pid, (12, 123))

    def reader(self, reply):
        obj = ProcessSampler.__new__(ProcessSampler)
        obj.rows = queue.SimpleQueue()
        obj.process = SimpleNamespace(stdin=io.BytesIO(), stdout=io.BytesIO(reply))
        obj._receive()
        return obj

    def test_pipe_accepts_only_finite_numeric_aggregates(self):
        reply = b'{"cpu_cores":0.25,"processes":2}\n'
        probe = self.reader(reply)
        self.assertEqual(probe.read(), {"cpu_cores": 0.25, "processes": 2})
        self.assertEqual(probe.process.stdin.getvalue(), b"sample\n")
        with self.assertRaises(RuntimeError):
            probe.read()
        for bad in (
            b'{"processes":1}',
            b'{"processes":1,"cpu_cores":NaN}',
            b'{"processes":true,"cpu_cores":0}',
            b'{"processes":1,"cpu_cores":"value"}',
            b'{"processes":1,"cpu_cores":0,"status":"invalid"}',
            b'{"processes":0,"cpu_cores":0}',
            b'{"processes":1,"cpu_cores":-0.1}',
            b"[]",
            b"garbled",
            b"",
        ):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                self.reader(bad).read()


if __name__ == "__main__":
    unittest.main()
