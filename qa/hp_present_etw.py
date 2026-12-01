"""Capture QPC-stamped graphics ETW for one Windows PID with a local PresentMon CLI."""

from contextlib import contextmanager
import csv
import ctypes
from dataclasses import dataclass, field
import math
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import uuid


ROW_FIELDS = (
    'presentQpc', 'presentQpcMs', 'renderCompleteQpcMs', 'displayQpcMs',
    'dropped', 'presentMode', 'syncInterval', 'presentFlags',
)
MAX_ROWS = 100_000


@dataclass
class Capture:
    result: dict = field(default_factory=dict)


def _qpc_frequency():
    frequency = ctypes.c_int64()
    if not ctypes.windll.kernel32.QueryPerformanceFrequency(ctypes.byref(frequency)):
        raise OSError('QueryPerformanceFrequency failed')
    return frequency.value


def _find_presentmon(executable):
    if executable is not None:
        return Path(executable).resolve(strict=True)
    installed = shutil.which('PresentMon.exe')
    if installed:
        return Path(installed)
    vendor = Path(os.environ.get('ProgramFiles', r'C:\Program Files'))
    return (vendor / 'iGC.Lite' / 'PresentMon' / 'iGameCenter.PresentMon.exe').resolve(strict=True)


def _run(argv, timeout=5):
    return subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, timeout=timeout,
                          creationflags=subprocess.CREATE_NO_WINDOW)


def _dialect(executable):
    help_text = _run([executable, '--help']).stdout
    if b'--no_console_stats' in help_text and b'--v1_metrics' in help_text:
        return ['--no_console_stats', '--no_track_input', '--v1_metrics'], '--terminate_existing_session'
    if b'-no_top' in help_text and b'-qpc_time' in help_text:
        return ['--no_top'], '--terminate_existing'
    raise ValueError('PresentMon CLI lacks the required QPC and display metrics')


def _delta(row, name):
    try:
        value = float(row.get(name, ''))
    except (TypeError, ValueError):
        return None
    return value if math.isfinite(value) and value >= 0 else None


def _number(row, name):
    try:
        return int(row.get(name, ''), 0)
    except (TypeError, ValueError):
        return None


def _read_csv(path, pid, frequency):
    chains = {}
    rows = 0
    excluded_pid = 0
    if not path.exists() or not path.stat().st_size:
        return dict(swapChains=[], targetPresentCount=0, excludedPidRows=0, rowsTruncated=False)
    with path.open(encoding='utf-8-sig', errors='replace', newline='') as stream:
        reader = csv.DictReader(stream)
        names = {name.casefold() for name in (reader.fieldnames or [])}
        required = {'processid', 'swapchainaddress', 'dropped', 'presentmode', 'msuntildisplayed', 'qpctime'}
        if not required <= names:
            raise ValueError('PresentMon CSV lacks the 1.x Present-call QPCTime or display outcome')
        for raw in reader:
            row = {name.casefold(): value for name, value in raw.items() if name is not None}
            if _number(row, 'processid') != pid:
                excluded_pid += 1
                continue
            qpc = _number(row, 'qpctime')
            if qpc is None or qpc <= 0:
                raise ValueError('Invalid PresentMon raw QPC value')
            dropped = _number(row, 'dropped')
            if dropped not in (0, 1):
                raise ValueError('Unknown PresentMon display outcome')
            address = row['swapchainaddress']
            chain = chains.setdefault(address, dict(address=address, presentCount=0,
                                                      displayedCount=0, droppedCount=0, rows=[]))
            chain['presentCount'] += 1
            chain['droppedCount'] += dropped
            present_ms = qpc * 1000 / frequency
            render_delta = _delta(row, 'msuntilrendercomplete')
            display_delta = _delta(row, 'msuntildisplayed') if not dropped else None
            chain['displayedCount'] += display_delta is not None
            if rows < MAX_ROWS:
                chain['rows'].append([
                    qpc, present_ms,
                    present_ms + render_delta if render_delta is not None else None,
                    present_ms + display_delta if display_delta is not None else None,
                    bool(dropped), row['presentmode'], _number(row, 'syncinterval'), _number(row, 'presentflags'),
                ])
            rows += 1
    ordered = sorted(chains.values(), key=lambda chain: chain['presentCount'], reverse=True)
    for chain in ordered:
        chain['rows'].sort(key=lambda row: row[0])
    return dict(swapChains=ordered, targetPresentCount=rows, excludedPidRows=excluded_pid,
                rowsTruncated=rows > MAX_ROWS)


def _await_session(process, logman, session):
    deadline = time.monotonic() + 3
    while process.poll() is None and time.monotonic() < deadline:
        if _run([logman, 'query', session, '-ets']).returncode == 0:
            return True
        time.sleep(0.05)
    return False


def _stop(process, executable, stop_flag, logman, session):
    if process.poll() is not None:
        return False
    try:
        # Let the consumer drain and close its CSV. Stop our unique session only.
        if _run([executable, stop_flag, '--session_name', session]).returncode == 0:
            return process.wait(timeout=5) == 0
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        _run([logman, 'stop', session, '-ets'])
        process.wait(timeout=2)
    except (OSError, subprocess.SubprocessError):
        process.kill()
        process.wait(timeout=2)
    return False


@contextmanager
def capture_present_etw(pid, *, executable=None, timeout=180):
    """Yield a capture handle and populate .result at exit. QPC ms match WGC / 10_000."""
    capture = Capture(dict(state='unavailable', processId=pid, rowFields=ROW_FIELDS, swapChains=[]))
    if os.name != 'nt':
        capture.result['reason'] = 'Windows ETW is unavailable on this platform'
        yield capture
        return
    if not isinstance(pid, int) or not 0 < pid <= 0xffffffff or not 1 <= timeout <= 600:
        raise ValueError('PresentMon requires one live Windows PID and a 1–600 second limit')
    try:
        executable = _find_presentmon(executable)
        flags, stop_flag = _dialect(executable)
        frequency = _qpc_frequency()
        logman = Path(os.environ['SystemRoot']) / 'System32' / 'logman.exe'
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        capture.result['reason'] = str(error)
        yield capture
        return
    session = 'HuPresentQa-' + uuid.uuid4().hex
    with tempfile.TemporaryDirectory(prefix='hu-present-qa-') as temporary:
        output = Path(temporary) / 'present.csv'
        process = None
        ready = False
        capture.result.update(qpcFrequency=frequency, observer=executable.name, sessionName=session)
        try:
            process = subprocess.Popen([executable, '--process_id', str(pid), '--session_name', session,
                                        '--qpc_time', '--output_file', output, '--timed', str(timeout),
                                        '--terminate_after_timed', *flags], stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                       creationflags=subprocess.CREATE_NO_WINDOW)
            ready = _await_session(process, logman, session)
            if ready:
                capture.result.update(state='capturing', readyQpcMs=time.perf_counter_ns() / 1e6)
            else:
                capture.result['reason'] = 'PresentMon could not open its live ETW session'
        except (OSError, subprocess.SubprocessError) as error:
            capture.result['reason'] = str(error)
        try:
            yield capture
        finally:
            if process is not None:
                capture.result['stopQpcMs'] = time.perf_counter_ns() / 1e6
                try:
                    clean = _stop(process, executable, stop_flag, logman, session)
                    data = _read_csv(output, pid, frequency)
                    capture.result.update(data)
                    if ready and not clean:
                        capture.result.update(state='partial', reason='PresentMon ended without an observed clean stop')
                    elif ready:
                        capture.result['state'] = 'ok' if data['targetPresentCount'] else 'no-presents'
                except (OSError, ValueError, subprocess.SubprocessError) as error:
                    capture.result.update(state='unavailable', reason=str(error))
