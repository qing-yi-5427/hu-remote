"""Sample CPU time and private/working-set memory of one Windows process tree."""

import ctypes as c
from ctypes import wintypes as w
import time


class ProcessEntry(c.Structure):
    _fields_ = [('size', w.DWORD), ('usage', w.DWORD), ('pid', w.DWORD), ('heap', c.c_size_t),
                ('module', w.DWORD), ('threads', w.DWORD), ('parent', w.DWORD), ('priority', w.LONG),
                ('flags', w.DWORD), ('name', w.WCHAR * 260)]


class Memory(c.Structure):
    _fields_ = [('size', w.DWORD), ('faults', w.DWORD), ('peak_working', c.c_size_t),
                ('working', c.c_size_t), ('peak_paged', c.c_size_t), ('paged', c.c_size_t),
                ('peak_nonpaged', c.c_size_t), ('nonpaged', c.c_size_t), ('pagefile', c.c_size_t),
                ('peak_pagefile', c.c_size_t), ('private', c.c_size_t)]


def snapshot(root):
    kernel = c.windll.kernel32
    kernel.CreateToolhelp32Snapshot.restype = w.HANDLE
    kernel.OpenProcess.restype = w.HANDLE
    processes = kernel.CreateToolhelp32Snapshot(2, 0)
    if processes == c.c_void_p(-1).value:
        raise OSError('Could not enumerate processes for resource sampling')
    entries = {}
    entry = ProcessEntry(c.sizeof(ProcessEntry))
    try:
        more = kernel.Process32FirstW(w.HANDLE(processes), c.byref(entry))
        while more:
            entries[entry.pid] = entry.parent
            more = kernel.Process32NextW(w.HANDLE(processes), c.byref(entry))
    finally:
        kernel.CloseHandle(w.HANDLE(processes))
    family = {root}
    while children := {pid for pid, parent in entries.items() if parent in family} - family:
        family.update(children)

    cpu_ticks = working = private = count = 0
    for pid in family:
        handle = kernel.OpenProcess(0x1400, 0, pid)
        if not handle:
            continue
        handle = w.HANDLE(handle)
        try:
            start, exit_time, system, user = [w.FILETIME() for _ in range(4)]
            if kernel.GetProcessTimes(handle, c.byref(start), c.byref(exit_time), c.byref(system), c.byref(user)):
                cpu_ticks += sum((stamp.dwHighDateTime << 32) | stamp.dwLowDateTime for stamp in (system, user))
            memory = Memory(c.sizeof(Memory))
            if c.windll.psapi.GetProcessMemoryInfo(handle, c.byref(memory), memory.size):
                working += memory.working
                private += memory.private
            count += 1
        finally:
            kernel.CloseHandle(handle)
    return time.perf_counter(), cpu_ticks / 10_000_000, working, private, count


def difference(before, after):
    wall = after[0] - before[0]
    return {'intervalSeconds': round(wall, 3), 'cpuPercentOfOneLogicalProcessor': round((after[1] - before[1]) / wall * 100, 2),
            'workingSetMiB': round(after[2] / 2**20, 2), 'privateMemoryMiB': round(after[3] / 2**20, 2), 'processes': after[4]}
