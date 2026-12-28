"""Require 32 ordered Android uploads on one disposable encrypted loopback session."""

import argparse
import json
import queue
from contextlib import ExitStack, contextmanager
from pathlib import Path

if __package__:
    from . import tablet
else:
    import tablet

TEST = "top.qyvega.hu.NativeDesktopAndroidTest#uploadAllPickedItems"
SIZES = list(range(4096, 4096 + 32))


def audit(line):
    try:
        session = json.loads(line)
        sizes = [entry["bytes"] for entry in session["uploads"]]
        valid = (
            all(session[field] is True for field in ("authenticated", "encrypted", "closed"))
            and not session.get("error") and session["frames"] > 0
            and session["downloads"] == [] and all(session[field] == 0 for field in (
                "clipboardToMac", "clipboardFromMac", "imageToMac", "imageFromMac", "finderCopies",
            ))
        )
        if any(type(size) is not int or not 0 <= size <= 134217728 for size in sizes):
            raise ValueError()
        return dict(count=len(sizes), bytes=sum(sizes), ordered=sizes == SIZES,
                    sessionOk=valid, passed=valid and sizes == SIZES)
    except (TypeError, KeyError, ValueError, UnicodeError):
        return {"passed": False}


@contextmanager
def fixture(device, report=None):
    if not device.native:
        raise ValueError("Use the native QA app")
    sessions = queue.SimpleQueue()
    with ExitStack() as stack:
        server = tablet.fixture(stack, "mac", observe=lambda line: sessions.put(audit(line)))
        device.map(stack, 15936, server["port"])
        yield
        try:
            result = sessions.get(timeout=5)
        except queue.Empty:
            result = {"passed": False}
        if not sessions.empty():
            result["passed"] = False
        if report is not None:
            with report.open("x", encoding="utf-8") as output:
                json.dump(result, output)
        if not result["passed"]:
            raise RuntimeError("Synthetic ordered upload audit failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if args.report.exists():
        raise FileExistsError("An unused report path is required")
    args.report.parent.mkdir(exist_ok=True, parents=True)
    device = tablet.Tablet(args.disposable_emulator, native=True)
    with fixture(device, args.report):
        device.test(["-e", "huMacFixture", "true", "-e", "class", TEST], 1, timeout=70)


if __name__ == "__main__":
    main()
