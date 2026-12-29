"""Capture process-tree resources without putting Studio on the active desktop."""

from __future__ import annotations

import ctypes
import msvcrt
import os
import re
import subprocess
import tempfile
import threading
import time
import uuid
from contextlib import closing, contextmanager
from pathlib import Path

import pywintypes
import win32api
import win32con
import win32event
import win32gui
import win32job as job
import win32pdh as pdh
import win32process as process
import win32service
from lan import MIB, ROOT, Sampler, closing_handle

SIGNAL = re.compile(
    rb"^HU:(WINDOW:\d+|LOGIN|AUTHENTICATED|CONSENT|APPROVED|DISPLAY|MANUAL)\r?$", re.MULTILINE
)


@contextmanager
def isolated():
    """A temporary, invisible desktop and an automatically retired child tree."""
    name = "HuAB_" + uuid.uuid4().hex
    desktop = win32service.CreateDesktop(name, 0, 0x1FF, None)
    try:
        with closing_handle(job.CreateJobObject(None, name)) as group:
            kind = job.JobObjectExtendedLimitInformation
            limits = job.QueryInformationJobObject(group, kind)
            limits["BasicLimitInformation"]["LimitFlags"] |= job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            job.SetInformationJobObject(group, kind, limits)
            # Keep only this run awake. Do not wake the monitor or edit a power plan.
            execution = ctypes.windll.kernel32.SetThreadExecutionState
            execution.argtypes = [ctypes.c_ulong]
            execution.restype = ctypes.c_ulong
            previous = execution(0x80000001)
            try:
                yield name, desktop, group
            finally:
                if previous:
                    execution(previous | 0x80000000)
    finally:
        desktop.CloseDesktop()


def gpu_load(counters, prefixes):
    """Return busiest engine per type. Never conflate different GPUs or engine indices."""
    values = {}
    for label, include in (
        ("host_gpu_", lambda _: True),
        ("background_gpu_", lambda k: not k.startswith(prefixes)),
        ("gpu_", lambda k: k.startswith(prefixes)),
    ):
        totals = {}
        for key, sample in counters.items():
            # pid_<PID>_luid_<...>_phys_<N>_eng_<N>_engtype_<type>
            if key.startswith("pid_") and "_engtype_" in key and include(key):
                engine = key.split("_", 2)[2]
                totals[engine] = totals.get(engine, 0) + sample
        for engine, sample in totals.items():
            name = label + engine.split("_engtype_", 1)[-1] + "_pct"
            values[name] = max(values.get(name, 0), sample)
    return values


_handle_count = ctypes.windll.kernel32.GetProcessHandleCount
_handle_count.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ulong)]
_handle_count.restype = ctypes.c_int
_gui_resources = ctypes.windll.user32.GetGuiResources
_gui_resources.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
_gui_resources.restype = ctypes.c_ulong


class TreeSampler(Sampler):
    """CPU time includes exited children. Working set sums can include shared pages."""

    def __init__(self, group, handle, pid):
        self.group = group
        super().__init__(handle, pid)
        self.host_cpu = None
        self.host_vram = None
        try:
            self.host_vram = pdh.AddEnglishCounter(
                self.q, r"\GPU Adapter Memory(*)\Dedicated Usage"
            )
        except pywintypes.error:
            pass
        try:
            self.host_cpu = pdh.AddEnglishCounter(
                self.q, r"\Processor Information(_Total)\% Processor Time"
            )
            pdh.CollectQueryData(self.q)
        except pywintypes.error:
            pass

    def times(self):
        cpu = job.QueryInformationJobObject(self.group, job.JobObjectBasicAccountingInformation)
        return time.monotonic(), (cpu["TotalKernelTime"] + cpu["TotalUserTime"]) / 1e7

    def read(self):
        now, cpu = self.times()
        before, old = self.previous
        self.previous = now, cpu
        pids = set(job.QueryInformationJobObject(self.group, job.JobObjectBasicProcessIdList))
        values = {
            "elapsed_s": now - self.start,
            "processes": len(pids),
            "memory_pids": 0,
            "cpu_cores": (cpu - old) / max(0.000001, now - before),
        }
        prefixes = tuple(f"pid_{p}_" for p in pids)
        if prefixes:
            try:
                pdh.CollectQueryData(self.q)
                for label, counter in self.gpu.items():
                    raw = pdh.GetFormattedCounterArray(counter, pdh.PDH_FMT_DOUBLE)
                    if label == "engine":
                        values.update(gpu_load(raw, prefixes))
                    else:
                        data = [v for k, v in raw.items() if k.startswith(prefixes)]
                        if data:
                            values[label + "_mib"] = sum(data) / MIB
                if self.host_cpu is not None:
                    _, value = pdh.GetFormattedCounterValue(self.host_cpu, pdh.PDH_FMT_DOUBLE)
                    values["host_cpu_pct"] = value
                # Adapter totals avoid double-counting allocations shared
                # across clients, eg. a DXGI chain and the compositor.
                if self.host_vram is not None:
                    amounts = pdh.GetFormattedCounterArray(self.host_vram, pdh.PDH_FMT_DOUBLE)
                    if amounts:
                        values["host_vram_mib"] = sum(amounts.values()) / MIB
            except pywintypes.error:
                pass
        modules = set()
        ws = private = inspected = 0
        handles = gdi = user = counted = 0
        for pid in pids:
            try:
                with closing_handle(win32api.OpenProcess(0x410, False, pid)) as handle:
                    mem = process.GetProcessMemoryInfo(handle)
                    ws += mem["WorkingSetSize"]
                    private += mem["PagefileUsage"]
                    values["memory_pids"] += 1
                    count = ctypes.c_ulong()
                    if _handle_count(int(handle), ctypes.byref(count)):
                        handles += count.value
                        gdi += _gui_resources(int(handle), 0)
                        user += _gui_resources(int(handle), 1)
                        counted += 1
                    names = {
                        Path(process.GetModuleFileNameEx(handle, h)).name.lower()
                        for h in process.EnumProcessModules(handle)
                    }
                    modules.update(names)
                    inspected += 1
            except pywintypes.error:
                continue
        if values["memory_pids"] == len(pids):
            values.update(working_set_mib=ws / MIB, private_mib=private / MIB)
        if counted == len(pids) and counted:
            values.update(handles=handles, gdi_objects=gdi, user_objects=user)
        values["module_pids"] = inspected
        for feature, names in {
            "web_runtime": {
                "msedge.dll",
                "libcef.dll",
                "chakra.dll",
                "node.dll",
                "v8.dll",
                "webview2loader.dll",
                "msedgewebview2.exe",
            },
            "nvdec": {"nvcuvid.dll"},
            # In-process Microsoft H.264 decoder MFT. By itself this snapshot
            # cannot distinguish a capability probe from active DXVA work.
            "mf_h264": {"msmpeg2vdec.dll"},
            "native_aac": {"hu-avcodec-aac.dll"},
        }.items():
            if modules.intersection(names):
                values[feature] = 1
            elif inspected == len(pids) and inspected:
                values[feature] = 0
        return values


def _request_close(pid, signals):
    for signal in signals:
        if signal.startswith("WINDOW:"):
            hwnd = int(signal[7:])
            if win32gui.IsWindow(hwnd) and process.GetWindowThreadProcessId(hwnd)[1] == pid:
                win32gui.PostMessage(hwnd, win32con.WM_CLOSE, 0, 0)
                return True
    return False


def close_child(desktop, pid, signals):
    sent = []

    def request():
        # Window functions must execute in the child's window station and
        # desktop. Only this short-lived thread enters it, never the display.
        desktop.SetThreadDesktop()
        sent.append(_request_close(pid, signals))

    thread = threading.Thread(target=request)
    thread.start()
    thread.join()
    return any(sent)


def run(
    argv,
    env,
    credentials,
    deadline_s,
    log,
    finished=None,
    sample_ms=500,
    *,
    private_driver=None,
    separate_sampler=False,
):
    """Verify the child PID before WM_CLOSE. Optional QA drivers stay on the private desktop."""
    # The launcher reads only stdout. Sharing one handle with stderr lets
    # a partial diagnostic line swallow a real login or window notification.
    with tempfile.TemporaryFile() as diagnostics, isolated() as (name, desktop, group):
        with log.open("wb") as output:
            rd, wr = os.pipe()
            try:
                start = process.STARTUPINFO()
                start.lpDesktop = name
                start.dwFlags = 0x100
                start.hStdInput = msvcrt.get_osfhandle(rd)
                start.hStdOutput = msvcrt.get_osfhandle(output.fileno())
                start.hStdError = msvcrt.get_osfhandle(diagnostics.fileno())
                os.set_inheritable(rd, True)
                os.set_inheritable(output.fileno(), True)
                os.set_inheritable(diagnostics.fileno(), True)
                t0 = time.monotonic()
                started_ns = time.perf_counter_ns()
                ph, th, pid, _ = process.CreateProcess(
                    str(argv[0]),
                    subprocess.list2cmdline(argv),
                    None,
                    None,
                    True,
                    0x08000004,
                    dict(env, HU_QA_PRIVATE_DESKTOP=name),
                    str(ROOT),
                    start,
                )
            except BaseException:
                os.close(wr)
                raise
            finally:
                os.close(rd)
                os.set_inheritable(diagnostics.fileno(), False)
        rows = []
        events = []
        requested = timed_out = forced = False
        with closing_handle(ph), closing_handle(th), os.fdopen(wr, "wb") as pipe:
            try:
                job.AssignProcessToJobObject(group, ph)
                process.ResumeThread(th)
                pipe.write(credentials)
                pipe.close()
                if separate_sampler:
                    from sample_job import ProcessSampler

                    provider = ProcessSampler(name, pid)
                else:
                    provider = TreeSampler(group, ph, pid)
                with closing(provider) as sampler:
                    while True:
                        exited = (
                            win32event.WaitForSingleObject(ph, sample_ms) != win32event.WAIT_TIMEOUT
                        )
                        elapsed = time.monotonic() - t0
                        signals = [s.decode() for s in SIGNAL.findall(log.read_bytes())]
                        events.extend(
                            [s.split(":")[0], round(elapsed, 4)] for s in signals[len(events) :]
                        )
                        if exited:
                            break
                        if private_driver is not None:
                            private_driver.observe(desktop, group, pid, signals)
                        rows.append(dict(sampler.read(), sampled_ns=time.perf_counter_ns()))
                        if elapsed >= deadline_s or (finished and finished(events, elapsed)):
                            timed_out = elapsed >= deadline_s
                            requested = close_child(desktop, pid, signals)
                            if win32event.WaitForSingleObject(ph, 5000) == win32event.WAIT_TIMEOUT:
                                forced = True
                                process.TerminateProcess(ph, 127)
                                win32event.WaitForSingleObject(ph, 3000)
                            break
                code = process.GetExitCodeProcess(ph)
                deadline = time.monotonic() + 4
                while time.monotonic() < deadline:
                    if not job.QueryInformationJobObject(group, job.JobObjectBasicProcessIdList):
                        break
                    time.sleep(0.04)
                remain = len(job.QueryInformationJobObject(group, job.JobObjectBasicProcessIdList))
                # Keep both streams for post-run checks, ordered within each.
                diagnostics.seek(0)
                with log.open("ab") as output:
                    output.write(diagnostics.read())
                hz = ctypes.c_longlong()
                if not ctypes.windll.kernel32.QueryPerformanceFrequency(ctypes.byref(hz)):
                    raise OSError("cannot read performance counter frequency")
                return {
                    "code": code,
                    "events": events,
                    "started_ns": started_ns,
                    "qpc_hz": hz.value,
                    "timed_out": timed_out,
                    "forced": forced,
                    "worker_failed": b"HU:WORKER_FAILED" in log.read_bytes(),
                    "requested": requested,
                    "children_left": remain,
                }, rows
            finally:
                if private_driver is not None:
                    private_driver.finish()
                if win32event.WaitForSingleObject(ph, 0) == win32event.WAIT_TIMEOUT:
                    process.TerminateProcess(ph, 127)
                    win32event.WaitForSingleObject(ph, 3000)
