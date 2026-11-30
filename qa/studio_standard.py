"""Use the same visible 30 Hz Safari workload and process-tree sampler as the legacy viewer."""
from contextlib import redirect_stdout
import argparse
import ctypes
from ctypes import wintypes
from pathlib import Path
from types import SimpleNamespace
from legacy_session import fixture_probe, wait_for
from studio_display import viewer, snapshot, window_handle


def match_legacy_window(dev, pid):
    api = ctypes.windll.user32
    context = api.SetThreadDpiAwarenessContext
    context.argtypes = [wintypes.HANDLE]
    context.restype = wintypes.HANDLE
    previous = context(wintypes.HANDLE(-4))
    try:
        hwnd = window_handle(pid)
        rect = wintypes.RECT()
        if not api.GetWindowRect(hwnd, ctypes.byref(rect)):
            raise RuntimeError("Could not measure client window")
        width, height, scale = dev.js("[innerWidth, innerHeight, devicePixelRatio]")
        target_width = rect.right - rect.left + round((679 - width) * scale)
        target_height = rect.bottom - rect.top + round((456 - height) * scale)
        if not api.SetWindowPos(hwnd, None, 0, 0, target_width, target_height, 0x16):
            raise RuntimeError("Could not match the legacy window size")
        wait_for(lambda: dev.js("innerWidth === 679 && innerHeight === 456 && devicePixelRatio === 1.5"),
                 5, "Local viewport differs from legacy benchmark")
    finally:
        if previous:
            context(previous)


def measure():
    with viewer("share", "physical", control=True) as (dev, pid):
        wait_for(lambda: snapshot(dev)["encrypted"] and snapshot(dev)["connected"], 25, "No encrypted Mac desktop")
        match_legacy_window(dev, pid)
        dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>{window.ardBenchUi=ui;window.ardBenchHpEvents=[];})")
        fixture_probe(dev, SimpleNamespace(pid=pid), None)


if __name__ == "__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--report", type=Path)
    options=parser.parse_args()
    if options.report:
        with options.report.open("w",encoding="utf-8") as report, redirect_stdout(report):
            measure()
    else:
        measure()
