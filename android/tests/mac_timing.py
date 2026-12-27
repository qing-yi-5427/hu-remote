"""Opt-in companion to an authorized passive Mac office fixture.

Add qa/ and android/tests/ to sys.path. Start the matching HUT1 tablet receiver first, then nest
    with mac_timing(tablet_ip, token_hex, seconds=180) as probe:
        ...  # the already verified virtual screen workload
    result = probe.report

probes = [sequence, us after successful UDP send relative to probe start].
tx = [relative sample us, bytes since prior sample] on the selected interface
only, first baseline at txStartUs. Includes other traffic, the probes and SSH.
Neither metric is a timestamp of an individual screen-sharing datagram.
"""
from contextlib import contextmanager
import importlib.util
import json
from pathlib import Path
import shlex
import subprocess
import threading
import time

if __package__:
    from . import mac_timing_agent as agent
else:
    import mac_timing_agent as agent


def _remote(command):
    # The Android synthetic fixture is also called mac_fixture.py. Resolve
    # the project's existing SSH helper explicitly. qa/ supplies legacy_session.
    path = Path(__file__).resolve().parents[2] / "qa" / "mac_fixture.py"
    spec = importlib.util.spec_from_file_location("hu_timing_fixture", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.remote_fixture_process(command)


def _parse(output, seconds):
    if len(output) > 2_000_000:
        raise ValueError("Oversized timing report")
    payload, marker = output.splitlines()
    if marker != b"HUT_CLEANED":
        raise ValueError("Missing cleanup confirmation")
    report = json.loads(payload)
    fields = {"durationUs", "skippedSlots", "sendErrors", "maxSendCostUs", "txAvailable",
              "txStartUs", "txMissedSlots", "txReadErrors", "maxTxReadCostUs"}
    if (not isinstance(report, dict) or report.keys() != fields | {"probes", "tx"} or
            not all(type(report[k]) is int and 0 <= report[k] <= 300_000_000 for k in fields) or
            report["txAvailable"] > 1 or report["txStartUs"] > report["durationUs"]):
        raise ValueError("Invalid timing counters")
    for key in ("probes", "tx"):
        rows = report[key]
        sending = key == "probes"
        if not isinstance(rows, list) or len(rows) > seconds * (50 if sending else 100):
            raise ValueError("Invalid timing samples")
        last = 0 if sending else report["txStartUs"]
        for i, row in enumerate(rows):
            if not isinstance(row, list) or len(row) != 2 or not all(type(v) is int for v in row):
                raise ValueError("Invalid timing row")
            stamp, value = row[::-1] if sending else row
            if (not last <= stamp <= report["durationUs"] or
                    (value != i if sending else not 0 <= value < 2**64)):
                raise ValueError("Invalid timing sequence")
            last = stamp
    if (not report["probes"] or len(report["probes"]) + report["sendErrors"] +
            report["skippedSlots"] > seconds * 50):
        raise ValueError("Missing or excess timing samples")
    return report


class _Probe:
    def __init__(self, process, seconds):
        self._process = process
        self._seconds = seconds
        self.start_bounds_ns = None
        self.report = None

    def start(self, config):
        process = self._process
        watchdog = threading.Timer(20, process.kill)
        watchdog.daemon = True
        watchdog.start()
        try:
            process.stdin.write(config)
            process.stdin.flush()
            if process.stdout.readline(64).strip() != b"HUT_ARMED":
                raise RuntimeError("Mac timing helper unavailable")
            before = time.perf_counter_ns()
            process.stdin.write(b"go\n")
            process.stdin.flush()
            if process.stdout.readline(64).strip() != b"HUT_READY":
                raise RuntimeError("Mac timing probe did not start")
            self.start_bounds_ns = (before, time.perf_counter_ns())
        finally:
            watchdog.cancel()

    def stop(self):
        process, self._process = self._process, None
        if process is None:
            return self.report
        try:
            # EOF wakes the helper even if the host test failed. At its
            # own deadline it closes the socket before writing the report.
            output, _ = process.communicate(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.communicate()
            raise RuntimeError("Mac timing cleanup not confirmed") from None
        if self.start_bounds_ns is not None:
            if process.returncode:
                raise RuntimeError("Mac timing helper failed")
            try:
                self.report = _parse(output, self._seconds)
            except (TypeError, ValueError):
                raise RuntimeError("Invalid Mac timing result or missing cleanup confirmation") from None
        return self.report


@contextmanager
def mac_timing(tablet_ip, token_hex, seconds=180):
    agent.configuration(tablet_ip, token_hex, seconds)
    # No files, credential arguments, network destinations or tokens in the
    # command line. Python is part of the same developer tools as the fixture.
    source = Path(__file__).with_name("mac_timing_agent.py").read_text(encoding="utf-8")
    command = ("/usr/bin/xcode-select -p >/dev/null 2>&1 || exit 2\n"
               "exec /usr/bin/python3 -I -B -u -c " + shlex.quote(source))
    with _remote(command) as process:
        probe = _Probe(process, seconds)
        try:
            probe.start(f"{tablet_ip} {token_hex} {seconds}\n".encode("ascii"))
            yield probe
        finally:
            probe.stop()
