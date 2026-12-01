"""Independent DXGI Present-call ETW. These events do not report display outcomes."""

from contextlib import contextmanager
import ctypes as c
import os
from pathlib import Path
import struct
import subprocess
import tempfile
from threading import Event, Timer
import time
import uuid

from hp_present_etw import Capture, MAX_ROWS, _qpc_frequency, _run


ROW_FIELDS = ('presentQpc', 'presentQpcMs', 'displayQpcMs', 'dropped', 'presentMode',
              'syncInterval', 'presentFlags', 'apiReturnQpcMs', 'apiResult')
DXGI = uuid.UUID('ca11c036-0102-4a2d-a6ad-f03cfed5d3c9').bytes_le
PRESENT_START, PRESENT_STOP = 42, 43
RAW_EVENT_RECORD = 0x10001000


class _FileHeader(c.Structure):
    _fields_ = [('buffer_version_provider_cpus', c.c_uint32 * 4), ('end', c.c_int64),
                ('resolution_max_mode_written', c.c_uint32 * 4), ('instance', c.c_ubyte * 16),
                ('logger', c.c_void_p), ('file', c.c_void_p), ('zone', c.c_int32 * 43),
                ('boot', c.c_int64), ('frequency', c.c_int64), ('start', c.c_int64),
                ('clock', c.c_uint32), ('lost_buffers', c.c_uint32)]


class _Logfile(c.Structure):
    # EVENT_TRACE_LOGFILEW, with the unused legacy EVENT_TRACE kept opaque.
    _fields_ = [('filename', c.c_wchar_p), ('logger', c.c_wchar_p), ('time', c.c_int64),
                ('buffers_read', c.c_uint32), ('mode', c.c_uint32), ('legacy_event', c.c_uint64 * 11),
                ('header', _FileHeader), ('buffer_callback', c.c_void_p), ('buffer_size', c.c_uint32),
                ('filled', c.c_uint32), ('events_lost', c.c_uint32), ('event_callback', c.c_void_p),
                ('kernel', c.c_uint32), ('context', c.c_void_p)]


class _Record(c.Structure):
    # EVENT_RECORD containing EVENT_HEADER and EVENT_DESCRIPTOR.
    _fields_ = [('event_size', c.c_uint16), ('header_type', c.c_uint16), ('flags', c.c_uint16),
                ('properties', c.c_uint16), ('tid', c.c_uint32), ('pid', c.c_uint32),
                ('qpc', c.c_int64), ('provider', c.c_ubyte * 16), ('event_id', c.c_uint16),
                ('version', c.c_uint8), ('channel', c.c_uint8), ('level', c.c_uint8), ('opcode', c.c_uint8),
                ('task', c.c_uint16), ('keyword', c.c_uint64), ('processor_time', c.c_uint64),
                ('activity', c.c_ubyte * 16), ('buffer_context', c.c_uint32),
                ('extended_count', c.c_uint16), ('length', c.c_uint16), ('extended', c.c_void_p),
                ('data', c.c_void_p), ('context', c.c_void_p)]


def _read_etl(path, pid, frequency):
    if c.sizeof(_Logfile) != 448 or c.sizeof(_Record) != 112:
        raise OSError('The DXGI ETW reader requires a 64-bit Windows Python')
    events = []
    rejected = 0
    truncated = False

    @c.WINFUNCTYPE(None, c.POINTER(_Record))
    def collect(pointer):
        nonlocal rejected, truncated
        record = pointer.contents
        if (record.pid != pid or record.event_id not in (PRESENT_START, PRESENT_STOP) or
                bytes(record.provider) != DXGI):
            return
        if len(events) >= 2 * MAX_ROWS:
            truncated = True
            return
        # Version 0 Event 42 begins with pIDXGISwapChain, Flags, SyncInterval.
        # Event 43 carries the HRESULT. Separate logging 178/179 are duplicates.
        layout = '<I' if record.event_id == PRESENT_STOP else '<IIi' if record.flags & 0x20 else '<QIi'
        length = struct.calcsize(layout)
        if record.version != 0 or not record.data or record.length < length:
            rejected += 1
            return
        values = struct.unpack(layout, c.string_at(record.data, length))
        events.append((record.qpc, record.tid, record.event_id, values))

    advapi = c.WinDLL('advapi32.dll', use_last_error=True)
    advapi.OpenTraceW.argtypes = [c.POINTER(_Logfile)]
    advapi.OpenTraceW.restype = c.c_uint64
    advapi.ProcessTrace.argtypes = [c.POINTER(c.c_uint64), c.c_uint32, c.c_void_p, c.c_void_p]
    advapi.ProcessTrace.restype = c.c_uint32
    advapi.CloseTrace.argtypes = [c.c_uint64]
    advapi.CloseTrace.restype = c.c_uint32
    source = _Logfile(filename=str(path), mode=RAW_EVENT_RECORD,
                      event_callback=c.cast(collect, c.c_void_p))
    handle = c.c_uint64(advapi.OpenTraceW(c.byref(source)))
    if handle.value == 0xffffffffffffffff:
        raise c.WinError(c.get_last_error())
    try:
        if source.header.frequency != frequency or source.header.clock != 1:
            raise OSError('DXGI trace does not use the current system QPC clock')
        code = advapi.ProcessTrace(c.byref(handle), 1, None, None)
        if code:
            raise c.WinError(code)
    finally:
        advapi.CloseTrace(handle)

    chains = {}
    open_by_thread = {}
    starts = 0
    unmatched_stops = 0
    for tick, thread, event, values in sorted(events):
        milliseconds = tick * 1000 / frequency
        if event == PRESENT_START:
            chain, flags, interval = values
            address = f'0x{chain:x}'
            row = [tick, milliseconds, None, None, None, interval, flags, None, None]
            rows = chains.setdefault(address, [])
            rows.append(row)
            open_by_thread.setdefault(thread, []).append(row)
            starts += 1
        elif pending := open_by_thread.get(thread):
            row = pending.pop()
            row[-2:] = milliseconds, values[0]
        else:
            unmatched_stops += 1  # a call may have started before tracing opened
    return dict(swapChains=[{'address': address, 'presentCount': len(rows), 'displayedCount': None,
                             'droppedCount': None, 'rows': rows}
                            for address, rows in sorted(chains.items(), key=lambda item: -len(item[1]))],
                targetPresentCount=starts, rowsTruncated=truncated, excludedPidRows=0,
                eventsLost=source.events_lost, buffersLost=source.header.lost_buffers, invalidEvents=rejected,
                unmatchedStarts=sum(map(len, open_by_thread.values())), unmatchedStops=unmatched_stops)


@contextmanager
def capture_dxgi_etw(pid, *, timeout=180):
    """Capture one PID's Present start and HRESULT on the WGC/QPC clock."""
    capture = Capture(dict(state='unavailable', processId=pid, observer='Microsoft-Windows-DXGI',
                           evidence='dxgi-api-only', rowFields=ROW_FIELDS, swapChains=[]))
    if os.name != 'nt':
        capture.result['reason'] = 'Windows ETW is unavailable on this platform'
        yield capture
        return
    if not isinstance(pid, int) or not 0 < pid <= 0xffffffff or not 1 <= timeout <= 600:
        raise ValueError('DXGI ETW requires one live Windows PID and a 1–600 second limit')
    session = 'HuDxgiQa-' + uuid.uuid4().hex
    logman = Path(os.environ['SystemRoot']) / 'System32' / 'logman.exe'
    stop_command = [logman, 'stop', session, '-ets']
    expired = Event()

    def stop_on_deadline():
        expired.set()
        try:
            _run(stop_command)
        except (OSError, subprocess.SubprocessError):
            pass  # Context cleanup retries the stop.

    with tempfile.TemporaryDirectory(prefix='hu-dxgi-qa-') as temporary:
        path = Path(temporary) / 'dxgi.etl'
        started = False
        timer = Timer(timeout, stop_on_deadline)
        timer.daemon = True
        try:
            frequency = _qpc_frequency()
            started = _run([logman, 'start', session, '-ets', '-p', 'Microsoft-Windows-DXGI', '0x2', '5',
                            '-ct', 'perf', '-f', 'bin', '-max', '64', '-o', path]).returncode == 0
            if started:
                timer.start()
                capture.result.update(state='capturing', readyQpcMs=time.perf_counter_ns() / 1e6,
                                      qpcFrequency=frequency, sessionName=session)
            else:
                capture.result['reason'] = 'Could not start the temporary Microsoft-Windows-DXGI session'
        except (OSError, subprocess.SubprocessError) as error:
            capture.result['reason'] = str(error)
        try:
            yield capture
        finally:
            if started:
                capture.result['stopQpcMs'] = time.perf_counter_ns() / 1e6
                try:
                    timer.cancel()
                    timer.join()
                    stopped = _run(stop_command).returncode == 0
                    data = _read_etl(path, pid, frequency)
                    capture.result.update(data)
                    if (expired.is_set() or not stopped or data['eventsLost'] or data['buffersLost'] or data['invalidEvents'] or
                            data['rowsTruncated'] or path.stat().st_size >= 64 * 1024 * 1024):
                        capture.result.update(state='partial', reason='DXGI ETW trace stopped early or lost events')
                    else:
                        capture.result['state'] = 'ok' if data['targetPresentCount'] else 'no-presents'
                except (OSError, subprocess.SubprocessError) as error:
                    capture.result.update(state='unavailable', reason=str(error))
