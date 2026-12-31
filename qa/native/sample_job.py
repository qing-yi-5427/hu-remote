"""Keep PDH and module enumeration off the synthetic sender's Python GIL.

An anonymous pipe carries one request and one numeric aggregate at a time.
Only an existing private QA job is opened, with query-only access. The helper
never receives command lines, account names, passwords, or media.
"""

import json
import math
import queue
import re
import subprocess
import sys
import threading
from contextlib import closing
from pathlib import Path


def verify_target(name, pid, members):
    if not re.fullmatch("HuAB_[0-9a-f]{32}", name) or type(pid) is not int or pid <= 0:
        raise ValueError("invalid private job identity")
    if pid not in members:
        raise ValueError("target left private job")


def serve():
    import win32api
    import win32job as job
    from lan import closing_handle
    from process_tree import TreeSampler

    name, pid = json.loads(sys.stdin.buffer.readline(128))
    if not re.fullmatch("HuAB_[0-9a-f]{32}", name):
        raise ValueError("not a private QA job")
    with closing_handle(job.OpenJobObject(job.JOB_OBJECT_QUERY, False, name)) as group:
        verify_target(
            name, pid, job.QueryInformationJobObject(group, job.JobObjectBasicProcessIdList)
        )
        with (
            closing_handle(win32api.OpenProcess(0x410, False, pid)) as handle,
            closing(TreeSampler(group, handle, pid)) as sampler,
        ):
            print('{"ready":1}', flush=True)
            while sys.stdin.buffer.readline(8) == b"sample\n":
                print(
                    json.dumps(sampler.read(), allow_nan=False, separators=(",", ":")), flush=True
                )


class ProcessSampler:
    def __init__(self, name, pid):
        self.rows = queue.SimpleQueue()
        self.process = subprocess.Popen(
            [sys.executable, "-B", "-X", "utf8", str(Path(__file__).resolve())],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.reader = threading.Thread(target=self._receive, daemon=True)
        self.reader.start()
        try:
            if self._ask(json.dumps([name, pid]).encode()) != {"ready": 1}:
                raise RuntimeError("private sampler did not initialize")
        except BaseException:
            self.close()
            raise

    def _receive(self):
        try:
            while line := self.process.stdout.readline(65536):
                row = json.loads(line)
                if not isinstance(row, dict) or not all(
                    type(v) in (int, float) and math.isfinite(v) for v in row.values()
                ):
                    break
                self.rows.put(row)
        except (ValueError, OverflowError, OSError):
            # The consumer treats an invalid or truncated reply as a failed run.
            pass
        finally:
            self.rows.put(None)

    def _ask(self, message):
        self.process.stdin.write(message + b"\n")
        self.process.stdin.flush()
        try:
            row = self.rows.get(timeout=8)
        except queue.Empty as exc:
            raise TimeoutError("private sampler timed out") from exc
        if not row:
            raise RuntimeError("private sampler stopped")
        return row

    def read(self):
        row = self._ask(b"sample")
        if (
            row.get("cpu_cores", -1) < 0
            or type(row.get("processes")) is not int
            or row["processes"] < 1
        ):
            raise RuntimeError("private sampler returned incomplete data")
        return row

    def close(self):
        try:
            self.process.stdin.close()
        except BrokenPipeError:
            pass
        try:
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=3)
        finally:
            self.reader.join(timeout=2)
            self.process.stdout.close()
        if self.process.returncode or self.reader.is_alive():
            raise RuntimeError("private sampler cleanup failed")


if __name__ == "__main__":
    serve()
