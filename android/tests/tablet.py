"""Run Hu's Android regression suite against disposable, offline emulators only."""
import argparse
from contextlib import ExitStack, contextmanager
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
from xml.etree import ElementTree


HERE = Path(__file__).resolve().parent
RUNNER = "top.qyvega.hu.debug.test/androidx.test.runner.AndroidJUnitRunner"
SWITCHES = ("huMacFixture", "huSyntheticClipboard", "huSshFixture", "huUi", "huMedia",
            "huHpFixture", "huWindow", "huDiscoveryUi", "huPip")
HIDDEN = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def fixture(stack, name):
    # Resolve a cached interpreter first so the child we own is the listener,
    # not a package manager that could leave an orphan on shutdown.
    python, env = sys.executable, os.environ.copy()
    if name == "ssh" and importlib.util.find_spec("paramiko") is None:
        python, site = json.loads(subprocess.check_output(
            ["uv", "run", "--offline", "--with", "paramiko", "python", "-B", "-c",
             "import json,paramiko,sys,pathlib;print(json.dumps([sys._base_executable,"
             "str(pathlib.Path(paramiko.__file__).parent.parent)]))"], text=True, timeout=25))
        env["PYTHONPATH"] = site
    elif os.name == "nt" and sys.prefix != sys.base_prefix:
        # Windows venv launchers create a second process. Keep the fixture's
        # PID under direct control so killing its launcher cannot orphan it.
        python = sys._base_executable
        env["PYTHONPATH"] = os.pathsep.join(sys.path)
    proc = subprocess.Popen([python, "-B", str(HERE / f"{name}_fixture.py"), "--ephemeral"],
                            stdout=subprocess.PIPE, env=env, creationflags=HIDDEN)
    stack.callback(stop, proc)
    greeting = []

    def drain():
        with proc.stdout:
            greeting.append(proc.stdout.readline())
            for _ in proc.stdout:
                pass

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    deadline = time.monotonic() + 25
    while not greeting and time.monotonic() < deadline:
        reader.join(.05)
    if not greeting or not greeting[0]:
        raise RuntimeError(f"{name} fixture failed to start")
    ready = json.loads(greeting[0])
    if not ready.get("ready"):
        raise RuntimeError(f"{name} fixture not ready")
    return ready


class Tablet:
    def __init__(self, serial):
        if not re.fullmatch(r"emulator-\d{4,5}", serial):
            raise ValueError("Specify a disposable Android emulator, e.g. emulator-5574")
        self.adb = ["adb", "-s", serial]
        if self.run("shell", "getprop", "ro.kernel.qemu") != "1":
            raise RuntimeError("This suite never runs on a physical device")
        if (self.run("shell", "cmd", "connectivity", "airplane-mode") != "enabled" or
                self.run("shell", "settings", "get", "global", "wifi_on") not in ("0", "3")):
            raise RuntimeError("Use airplane mode with Wi-Fi off on the disposable emulator")
        if RUNNER not in self.run("shell", "pm", "list", "instrumentation"):
            raise RuntimeError("Install Hu Debug and its matching AndroidTest APK first")

    def run(self, *args):
        return subprocess.check_output(self.adb + list(args), encoding="utf-8", timeout=12).strip()

    @contextmanager
    def software_keyboard(self):
        # The full suite asks for an actual on-screen IME, even when the AVD
        # also emulates a hardware keyboard. Never change a physical device.
        key = "show_ime_with_hard_keyboard"
        read = ("shell", "settings", "get", "secure", key)
        previous = self.run(*read)
        if previous not in ("0", "null"):
            yield
            return
        restore = ("delete", "secure", key) if previous == "null" else ("put", "secure", key, previous)
        try:
            self.run("shell", "settings", "put", "secure", key, "1")
            print("Enabled the emulator's on-screen keyboard for the UI suite.", flush=True)
            yield
        finally:
            if self.run(*read) == "1":
                self.run("shell", "settings", *restore)

    def map(self, stack, remote, local):
        src, dst = f"tcp:{remote}", f"tcp:{int(local)}"
        self.run("reverse", "--no-rebind", src, dst)

        def unmap():
            if any(row.split()[-2:] == [src, dst] for row in self.run("reverse", "--list").splitlines()):
                self.run("reverse", "--remove", src)

        stack.callback(unmap)

    def full_screen_tip(self):
        # Android's one-time navigation hint takes focus from the test app.
        # Never confirm a permission, keyguard prompt or an app-owned dialog.
        windows = self.run("shell", "dumpsys window | grep -E 'mCurrentFocus=|mFocusedApp='")
        if "ImmersiveModeConfirmation" not in windows or "top.qyvega.hu.debug/" not in windows:
            return False
        dump = self.run("exec-out", "uiautomator", "dump", "/dev/tty")
        xml = re.search(r"<hierarchy\b.*?</hierarchy>", dump, re.S)
        if not xml:
            return False
        root = ElementTree.fromstring(xml[0])
        title = root.find(".//*[@package='android'][@resource-id='android:id/immersive_cling_title']")
        button = root.find(".//*[@package='android'][@resource-id='android:id/ok'][@clickable='true']")
        if title is None or button is None:
            return False
        x, y, right, bottom = map(int, re.findall(r"\d+", button.get("bounds")))
        if self.run("shell", "dumpsys window | grep -E 'mCurrentFocus=|mFocusedApp='") != windows:
            return False
        self.run("shell", "input", "tap", str((x + right) // 2), str((y + bottom) // 2))
        print("Dismissed Android's first-use full-screen hint.", flush=True)
        return True

    def test(self, arguments, expected):
        cmd = self.adb + ["shell", "am", "instrument", "-w", "-r", *arguments, RUNNER]
        with tempfile.TemporaryFile() as output:
            proc = subprocess.Popen(cmd, stdout=output, stderr=subprocess.STDOUT, creationflags=HIDDEN)
            try:
                start = time.monotonic()
                check_hint = self.run("shell", "settings", "get", "secure",
                                      "immersive_mode_confirmations") != "confirmed"
                while proc.poll() is None:
                    if check_hint and time.monotonic() - start < 20 and self.full_screen_tip():
                        check_hint = False
                    if time.monotonic() - start > 240:
                        raise TimeoutError("Android tests stalled")
                    time.sleep(.8)
            finally:
                if proc.poll() is None:
                    stop(proc)
                    self.run("shell", "am", "force-stop", "top.qyvega.hu.debug")
            output.seek(0)
            result = output.read().decode("utf-8", "replace")
        codes = [int(c) for c in re.findall(r"INSTRUMENTATION_STATUS_CODE: (-?\d+)", result)]
        if proc.returncode or codes.count(0) != expected or any(code < 0 for code in codes):
            if "huHpCycles" not in arguments:
                print(result[-4500:], file=sys.stderr)
            raise RuntimeError("Android suite failed or skipped a case")
        print(f"{expected} passed, no skips, {time.monotonic() - start:.1f}s", flush=True)

    def media(self):
        read = ("shell", "run-as", "top.qyvega.hu.debug", "cat", "files/hp-loopback.json")
        # The instrumentation can fail before it replaces a previous report.
        try:
            previous = self.run(*read, "2>/dev/null || true")
        except Exception:
            previous = None
        try:
            self.test(["-e", "huHpFixture", "true", "-e", "huHpCycles", "3",
                       "-e", "class", "top.qyvega.hu.HpLoopbackAndroidTest"], 1)
        except Exception:
            try:
                current = self.run(*read, "2>/dev/null || true")
                if previous is not None and current and current != previous:
                    sample = json.loads(current)["cycles"][-1]
                    fields = ("sampleMs", "picturesHz", "decodedHz", "commitsHz", "updatesHz",
                              "audioFramesHz", "audioUnderruns", "audioErrors", "feedback",
                              "batches", "videoPackets", "audioPackets",
                              "rejected", "relayErrors", "audioRunning", "streaming",
                              "encrypted", "virtual", "nativeSrtp")
                    safe = {key: sample[key] for key in fields if type(sample.get(key)) in (int, float, bool)}
                    if sample.get("error") in ("media-verification", "session-ended", "timeout",
                                                "activity-unavailable", "import", "media-link"):
                        safe["error"] = sample["error"]
                    if safe:
                        print("Media diagnostics", json.dumps(safe, allow_nan=False), file=sys.stderr)
            except Exception:
                pass  # A missing or malformed report must not mask the test failure.
            raise
        result = json.loads(self.run(*read))
        if len(result["cycles"]) != 3:
            raise RuntimeError("Incomplete media report")
        for i, sample in enumerate(result["cycles"], 1):
            print(f"Session {i}: {sample['renderer']}, {sample['commitsHz']} submissions/s, "
                  f"{sample['updatesHz']} callbacks/s, {sample['audioUnderruns']} audio underruns")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True,
                        help="Replaces test app preferences and the emulator's clipboard")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--repeat-media", action="store_true", help="Follow the suite with three media sessions")
    group.add_argument("--media-only", action="store_true", help="Only run three consecutive media sessions")
    args = parser.parse_args()
    tablet = Tablet(args.disposable_emulator)
    with ExitStack() as stack:
        services = [("hp", 15910)]
        if not args.media_only:
            services.extend([("mac", 15900), ("ssh", 15922)])
        for name, port in services:
            server = fixture(stack, name)
            tablet.map(stack, port, server["port"])
            if name == "hp":
                tablet.map(stack, 15911, server["bridge"])
        if not args.media_only:
            with tablet.software_keyboard():
                tablet.test([arg for flag in SWITCHES for arg in ("-e", flag, "true")], 20)
        if args.repeat_media or args.media_only:
            tablet.media()


if __name__ == "__main__":
    main()
