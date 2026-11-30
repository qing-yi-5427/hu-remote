"""Verify the published Windows update from an isolated release candidate."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import time
import tomllib
from urllib.request import Request, urlopen

import pywintypes
import win32api
import win32con
import win32event
import win32gui
import win32process


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ("Cargo.toml", "Cargo.lock", "crates", "vendor", "tools/windows_resource.rs")
DESKTOP_MANIFEST = "crates/ard-desktop/Cargo.toml"
CURRENT = tomllib.loads((ROOT / DESKTOP_MANIFEST).read_text(encoding="utf-8"))["package"]["version"]
OLD = CURRENT + "-rc.1"
EXE = "hu-remote.exe"
MANIFEST = "https://raw.githubusercontent.com/qing-yi-5427/hu-remote/main/update.json"
MARKER = "official-upgrade-qa.json"
FOLDER_PREFIX = "hu-official-update-qa-"
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

query_image = ctypes.WinDLL("kernel32", use_last_error=True).QueryFullProcessImageNameW
query_image.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD))
query_image.restype = wintypes.BOOL


def hash_file(path):
    with path.open("rb") as contents:
        return file_digest(contents, "sha256").hexdigest()


def source_files(root):
    for name in SOURCE:
        location = root / name
        if location.is_file():
            yield location
            continue
        for file in location.rglob("*"):
            if file.is_file() and not {".git", "target", "__pycache__"}.intersection(file.relative_to(root).parts):
                yield file


def source_fingerprint(root):
    digest = sha256()
    for path in sorted(source_files(root)):
        digest.update(path.relative_to(root).as_posix().encode("utf-8"))
        digest.update(b"\0")
        digest.update(bytes.fromhex(hash_file(path)))
    return digest.hexdigest()


def write_json(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def verified_sandbox(path):
    temporary = Path(tempfile.gettempdir()).resolve()
    path = path.resolve()
    if path.parent != temporary or not path.name.startswith(FOLDER_PREFIX):
        raise RuntimeError(f"The QA sandbox must be a direct Windows temp folder named {FOLDER_PREFIX}…")
    return path


def ensure(condition, message):
    if not condition:
        raise RuntimeError(message)


def change_candidate_version(checkout):
    # Change precisely the desktop package's version and lock entry in the copy.
    sections = {
        DESKTOP_MANIFEST: rb'\[package\]',
        "Cargo.lock": rb'\[\[package\]\]',
    }
    for name, header in sections.items():
        path = checkout / name
        pattern = rb'(' + header + rb'\r?\nname = "ard-desktop"\r?\nversion = ")' + re.escape(CURRENT.encode("ascii")) + rb'(")'
        data, changes = re.subn(pattern, rb'\g<1>' + OLD.encode("ascii") + rb'\g<2>', path.read_bytes())
        ensure(changes == 1, "Expected exactly one desktop version in the copied Cargo inputs")
        path.write_bytes(data)


def build(sandbox):
    ensure(re.fullmatch(r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)", CURRENT),
           "A canonical stable desktop version is required for this test")
    ensure(not sandbox.exists(), "Choose a fresh temporary build folder")
    sandbox.mkdir()
    marker = sandbox / MARKER
    state = {"kind": FOLDER_PREFIX, "ready": False, "productionSourceFingerprint": source_fingerprint(ROOT)}
    write_json(marker, state)
    checkout, target = sandbox / "source", sandbox / "cargo-target"
    for original in source_files(ROOT):
        destination = checkout / original.relative_to(ROOT)
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(original, destination)
    ensure(source_fingerprint(checkout) == state["productionSourceFingerprint"], "The source changed during the copy")
    environment = {**os.environ, "CARGO_INCREMENTAL": "0"}
    args = ["cargo", "build", "--locked", "--offline", "--release", "-p", "ard-desktop", "--features", "qa",
            "--target-dir", str(target)]

    binaries = sandbox / "binaries"
    binaries.mkdir()
    built = {}
    for version in (CURRENT, OLD):
        if version == OLD:
            change_candidate_version(checkout)
        subprocess.run(args, cwd=checkout, env=environment, check=True, timeout=600)
        candidate = binaries / (version + ".exe")
        shutil.copy2(target / "release" / EXE, candidate)
        built[version] = hash_file(candidate)
    ensure(source_fingerprint(ROOT) == state["productionSourceFingerprint"], "Production source changed during the QA build")
    ensure(built[CURRENT] != built[OLD], "The two QA candidates must be distinct")
    state.update(ready=True, candidates=built)
    write_json(marker, state)
    print("Built isolated QA candidates for", CURRENT, "and", OLD)


def ready_state(sandbox):
    data = json.loads((sandbox / MARKER).read_text(encoding="utf-8"))
    ensure(data["kind"] == FOLDER_PREFIX, "Unknown temporary build folder")
    return data


def official_manifest(release):
    request = Request(MANIFEST, headers={"User-Agent": "hu-remote-official-qa", "Accept-Encoding": "identity"})
    with urlopen(request, timeout=15) as response:
        ensure(response.status == 200 and response.url == MANIFEST, "The official update manifest is unavailable")
        raw = response.read(4097)
    expected = {"version": CURRENT, "size": release.stat().st_size, "sha256": hash_file(release)}
    ensure(len(raw) <= 4096 and json.loads(raw) == expected, "The published manifest does not yet match the local release")
    return expected


def file_version(exe):
    info = win32api.GetFileVersionInfo(str(exe), "\\")
    major_minor = info["FileVersionMS"]
    patch_build = info["FileVersionLS"]
    return ".".join(map(str, (major_minor >> 16, major_minor & 0xffff, patch_build >> 16, patch_build & 0xffff)))


def image_path(handle):
    buffer = ctypes.create_unicode_buffer(32768)
    size = wintypes.DWORD(len(buffer))
    if not query_image(int(handle), 0, buffer, ctypes.byref(size)):
        return None
    return os.path.normcase(os.path.normpath(buffer.value))


def expected_path(exe):
    return os.path.normcase(os.path.normpath(str(exe.resolve())))


def running_expected(pid, exe):
    try:
        handle = win32api.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    except pywintypes.error:
        return False
    try:
        return image_path(handle) == expected_path(exe)
    finally:
        handle.Close()


def window_for(exe, *, pid=None, excluded_pids=()):
    windows = []

    def collect(hwnd, _):
        try:
            _, owner = win32process.GetWindowThreadProcessId(hwnd)
            if owner in excluded_pids or (pid is not None and owner != pid) or not win32gui.IsWindowVisible(hwnd):
                return True
            if running_expected(owner, exe) and win32gui.GetWindowText(hwnd).strip():
                x0, y0, x1, y1 = win32gui.GetClientRect(hwnd)
                if x1 - x0 > 100 and y1 - y0 > 100:
                    windows.append({"pid": owner, "windowHandle": hwnd, "clientPixels": [x1 - x0, y1 - y0]})
        except pywintypes.error:
            pass  # The window can disappear during process/window enumeration.
        return True

    win32gui.EnumWindows(collect, None)
    return windows[0] if windows else None


def close_verified(pid, exe):
    try:
        handle = win32api.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | win32con.SYNCHRONIZE | win32con.PROCESS_TERMINATE, False, pid)
    except pywintypes.error:
        return False
    try:
        if image_path(handle) != expected_path(exe):
            return False
        window = window_for(exe, pid=pid)
        if window and win32process.GetWindowThreadProcessId(window["windowHandle"])[1] == pid:
            win32gui.PostMessage(window["windowHandle"], win32con.WM_CLOSE, 0, 0)
        if win32event.WaitForSingleObject(handle, 3000) == win32con.WAIT_TIMEOUT:
            win32api.TerminateProcess(handle, 1)
        return win32event.WaitForSingleObject(handle, 5000) == win32con.WAIT_OBJECT_0
    finally:
        handle.Close()


def wait_for(check, seconds, failure):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(.08)
    raise RuntimeError(failure)


def qa_status(output):
    try:
        return json.loads((output / "update.json").read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None


def expected_phases(output, final, version, required):
    report = qa_status(output)
    if report is None:
        return None
    ensure(report["current_version"] == version, "The QA candidate reported the wrong package version")
    events = report["events"]
    phases = [event["phase"] for event in events]
    ensure(not {"check_failed", "update_failed"}.intersection(phases), "The production update UI reported failure")
    if final not in phases:
        return None
    ensure(all(phase in phases for phase in required), "The update UI did not report all required phases")
    order = [phases.index(phase) for phase in required]
    ensure(order == sorted(order), "The update UI phases arrived out of order")
    return events


@contextmanager
def launch(sandbox, job, version, mode):
    job.mkdir()
    target = job / EXE
    shutil.copy2(sandbox / "binaries" / (version + ".exe"), target)
    output = job / "qa"
    env = {name: value for name, value in os.environ.items()
           if not name.startswith(("MACDESK_QA_", "PERCHDESK_UPDATE_"))}
    env.update(LOCALAPPDATA=str(job / "appdata"), APPDATA=str(job / "roaming"),
               MACDESK_QA_UPDATE=mode, MACDESK_QA_SECONDS="180")
    if mode == "check":
        env["MACDESK_QA_SCREENSHOT"] = "1"
    with subprocess.Popen([str(target), "--qa-dir", str(output)], cwd=job, env=env,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            yield target, output, process
        finally:
            if process.poll() is None:
                ensure(close_verified(process.pid, target), "Could not close the exact temporary QA process")


def files_clean(folder):
    return not any(path.suffix in {".part", ".bak"} for path in folder.iterdir())


def run_upgrade(sandbox, folder, official, report):
    required = ("settings_entry", "check_clicked", "checking", "available", "install_clicked", "downloading", "restarting")
    with launch(sandbox, folder, OLD, "install") as (target, output, parent):
        started = time.monotonic()
        report["initialSha256"] = hash_file(target)
        ensure(report["initialSha256"] != official["sha256"], "The earlier candidate unexpectedly matches the stable release")
        report["oldWindow"] = wait_for(lambda: window_for(target, pid=parent.pid), 12, "The temporary candidate never showed a window")
        restarted = None
        try:
            events = wait_for(lambda: expected_phases(output, "restarting", OLD, required), 175,
                              "The temporary candidate never reached its restart phase")
            report["events"] = events
            for phase in ("available", "downloading"):
                ensure(next(event for event in events if event["phase"] == phase)["version"] == CURRENT,
                       "The UI announced a version other than the official release")
            ensure(parent.wait(timeout=12) == 0, "The old temporary process did not exit cleanly")
            restarted = wait_for(lambda: window_for(target, excluded_pids=(parent.pid,)), 25,
                                 "No new visible window appeared for the same temporary executable")
            report["newWindow"] = restarted
            report["restartMilliseconds"] = round((time.monotonic() - started) * 1000)
            report["installedSha256"] = hash_file(target)
            report["installedVersion"] = file_version(target)
            ensure(target.stat().st_size == official["size"] and report["installedSha256"] == official["sha256"],
                   "The replacement does not match the official executable")
            ensure(report["installedVersion"] == CURRENT + ".0", "The replacement version resource does not match the release")
            wait_for(lambda: files_clean(folder), 8, "The updater left a pending file or backup")
            report["updaterTemporaryFilesRemoved"] = True
        finally:
            # Search only the exact sandbox executable if the test threw before recording the restart.
            restarted = restarted or window_for(target, excluded_pids=(parent.pid,))
            if restarted:
                closed = close_verified(restarted["pid"], target)
                report["closedVerifiedRestartedProcess"] = closed
                ensure(closed, "Could not close the verified temporary restarted process")


def complete_png(path):
    try:
        image = path.read_bytes()
    except (FileNotFoundError, PermissionError):
        return None
    return image if image.startswith(b"\x89PNG\r\n\x1a\n") and image.endswith(b"IEND\xAE\x42\x60\x82") else None


def run_current(sandbox, folder, report, screenshot):
    required = ("settings_entry", "check_clicked", "checking", "current")
    with launch(sandbox, folder, CURRENT, "check") as (target, output, process):
        original = hash_file(target)
        report["window"] = wait_for(lambda: window_for(target, pid=process.pid), 12, "The current-version QA window did not open")
        report["events"] = wait_for(lambda: expected_phases(output, "current", CURRENT, required), 30,
                                    "The current candidate did not reach the up-to-date UI state")
        phases = {event["phase"] for event in report["events"]}
        ensure(not {"available", "install_clicked", "downloading", "restarting"}.intersection(phases),
               "The current version offered or attempted an update")
        ensure(hash_file(target) == original and files_clean(folder) and process.poll() is None,
               "The current-version check changed the executable or process")
        report["unchangedExecutableAndPid"] = True
        image = wait_for(lambda: complete_png(output / "capture.png"), 7, "The final settings view was not captured")
        screenshot.write_bytes(image)
        report["finalSettingsCapture"] = {"file": screenshot.name, "sha256": sha256(image).hexdigest(),
                                           "pixels": list(struct.unpack_from(">II", image, 16))}


def run(sandbox, release, evidence):
    state = ready_state(sandbox)
    ensure(state["ready"], "Build the isolated candidates first")
    source_hash = state["productionSourceFingerprint"]
    ensure(source_fingerprint(ROOT) == source_hash, "The QA candidates do not match the frozen production source")
    for version, digest in state["candidates"].items():
        ensure(hash_file(sandbox / "binaries" / (version + ".exe")) == digest, "A QA candidate changed after building")
    official = official_manifest(release)
    ensure(file_version(release) == CURRENT + ".0", "The local comparison executable is not the official release version")
    report = {"officialManifestUrl": MANIFEST, "officialManifestHttpStatus": 200, "official": official,
              "productionSourceFingerprint": source_hash, "qaCandidateSha256": state["candidates"],
              "upgrade": {}, "alreadyCurrent": {}, "passed": False}
    try:
        with tempfile.TemporaryDirectory(prefix="run-", dir=sandbox) as scratch:
            job = Path(scratch)
            run_upgrade(sandbox, job / "update", official, report["upgrade"])
            screenshot = evidence.with_name(evidence.stem + "-current.png")
            run_current(sandbox, job / "current", report["alreadyCurrent"], screenshot)
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        report["failure"] = error.args[0] if isinstance(error, RuntimeError) else "A temporary update process did not exit in time"
    finally:
        report["releaseFileUnchanged"] = hash_file(release) == official["sha256"]
        report["productionSourceUnchanged"] = source_fingerprint(ROOT) == source_hash
        report["passed"] = "failure" not in report and report["releaseFileUnchanged"] and report["productionSourceUnchanged"]
        write_json(evidence, report)
        print(json.dumps(report, ensure_ascii=True, indent=2))
    return 0 if report["passed"] else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("build", "run", "cleanup"))
    parser.add_argument("--sandbox", type=Path, required=True)
    parser.add_argument("--release", type=Path, default=ROOT / "dist" / EXE)
    parser.add_argument("--report", type=Path, default=ROOT / "qa/results/update-official.json")
    args = parser.parse_args()
    sandbox = verified_sandbox(args.sandbox)
    if args.stage == "build":
        build(sandbox)
    elif args.stage == "cleanup":
        ready_state(sandbox)
        shutil.rmtree(sandbox)
    else:
        return run(sandbox, args.release, args.report)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
