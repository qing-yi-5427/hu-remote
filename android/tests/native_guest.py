"""Drive the synthetic Android guest-approval matrix on a dedicated offline AVD.

The UI controls a separate loopback witness channel. This keeps the real
ARD banner and approval pending until the corresponding screen was checked.
The peer records counts only. It never accepts an account or a password.
"""

import argparse
import json
import select
import socket
import threading
import time
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path

if __package__:
    from . import guest_fixture as guest, mac_fixture as mac, tablet
else:
    import guest_fixture as guest
    import mac_fixture as mac
    import tablet

TEST = "top.qyvega.hu.NativeApprovalAndroidTest"


def result(case, stats):
    return dict(
        case=case, scheme=stats.get("scheme", 0), requested=bool(stats.get("request")),
        authenticated=stats["authenticated"], encrypted=stats["encrypted"],
        frames=stats["frames"], modes=stats.get("modes", []),
        keyDown=stats["keyDown"], keyUp=stats["keyUp"], held=stats["held"],
        other=any(stats.get(field) for field in (
            "virtual", "virtualRequest", "hpEncodings", "uploads", "downloads",
            "pointers", "gestures", "clipboardToMac", "clipboardFromMac",
        )),
    )


def failures(samples):
    problems = []
    if [sample["case"] for sample in samples] != list(guest.CASES):
        problems.append("scenario-order")
    for row in samples:
        case = row["case"]
        requested = case != "control-unsupported"
        granted = case in guest.GRANTED
        control = case in ("control", "control-disconnect")
        scheme = (31 if case.startswith("observe") else 32) if requested else 0
        if row["requested"] != requested or row["scheme"] != scheme:
            problems.append(case + "/request")
        if any(bool(row[key]) != granted for key in ("authenticated", "encrypted", "frames")):
            problems.append(case + "/session")
        if bool(row["modes"]) != granted or any(mode != int(control) for mode in row["modes"]):
            problems.append(case + "/mode")
        count = int(case == "control")
        if row["keyDown"] != count or row["keyUp"] != count or row["held"] or row["other"]:
            problems.append(case + "/access")
    return problems


class Peer(guest.Guest):
    def key_event(self, message):
        down = message[1] if message[0] == 4 else message[3]
        mac.check(self.stats["encrypted"] and mac.number(message[4:8]) == 0xFFC5, "F8")
        mac.check(down == 1 - self.stats["keys"], "key-order")
        super().key_event(message)

    def drain(self, *, wait_for_key=False, closing=False):
        until = time.monotonic() + 3
        while self.data or select.select([self.client], [], [], 0.1)[0] or closing or (
            wait_for_key and self.stats["keyUp"] == 0
        ):
            mac.check(time.monotonic() < until, "drain-timeout")
            if not self.data and not select.select([self.client], [], [], 0.1)[0]:
                continue
            try:
                self.dispatch(mac.client_message(self.read))
            except (EOFError, ConnectionError):
                mac.check(closing, "unexpected-close")
                return


def run_case(control, stream, index):
    case = guest.CASES[index]

    def expect(value):
        mac.check(control.recv(1) == bytes([value]), "unexpected-ui-state")

    def step(value):
        control.sendall(bytes([value]))
        expect(value)

    witnessed = False

    def status():
        # begin_session also reports its transition into encrypted mode.
        # Only the original pending state requires an acknowledgement.
        nonlocal witnessed
        if peer.stats.get("phase") == "pending":
            mac.check(not witnessed, "duplicate-pending")
            step(2)
            witnessed = True

    peer = Peer(stream, None, status)
    step(1)
    peer.request(case, approval_delay_s=0.12)
    mac.check(witnessed == (case != "control-unsupported"), "wrong-pending-state")
    if case in guest.GRANTED:
        peer.frame()
        expect(3)
        peer.drain(wait_for_key=case == "control")
        control.sendall(b"\x03")
        if case == "control-disconnect":
            stream.shutdown(socket.SHUT_RDWR)
        else:
            peer.drain(closing=True)
    else:
        try:
            mac.check(stream.recv(1) == b"", "unexpected-data")
        except ConnectionResetError:
            pass
    expect(4)
    return result(case, peer.stats)


@contextmanager
def fixture(device, report=None):
    if not device.native:
        raise ValueError("Use the native QA app on the dedicated offline emulator")
    samples, errors, active = [], [], []
    stopped = threading.Event()
    lock = threading.Lock()
    with ExitStack() as stack:
        def listen(port):
            listener = stack.enter_context(socket.socket())
            listener.bind(("127.0.0.1", 0))
            listener.listen(2)
            listener.settimeout(0.2)
            device.map(stack, port, listener.getsockname()[1])
            return listener

        guest_link, witness = listen(15928), listen(15929)

        @contextmanager
        def take(listener):
            while not stopped.is_set():
                try:
                    sock, _ = listener.accept()
                    break
                except TimeoutError:
                    continue
            else:
                raise EOFError
            with sock:
                with lock:
                    if stopped.is_set():
                        raise EOFError
                    active.append(sock)
                try:
                    sock.settimeout(10)
                    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    yield sock
                finally:
                    with lock:
                        active.remove(sock)

        def serve():
            try:
                for index, _ in enumerate(guest.CASES):
                    with take(witness) as control:
                        mac.check(control.recv(1) == bytes([index]), "scenario-order")
                        with take(guest_link) as client:
                            samples.append(run_case(control, client, index))
                        mac.check(not select.select([guest_link], [], [], 0)[0], "redial")
                        control.sendall(b"\x04")
            except Exception as error:
                errors.append(type(error).__name__)

        worker = threading.Thread(target=serve, daemon=True, name="hu-approval")
        worker.start()
        complete = False
        try:
            yield
            complete = True
        finally:
            stopped.set()
            worker.join(0.25)
            with lock:
                for connection in active:
                    with suppress(OSError):
                        connection.shutdown(socket.SHUT_RDWR)
            worker.join(3)
            if worker.is_alive() or active or select.select([guest_link, witness], [], [], 0)[0]:
                errors.append("unexpected-connection")
            errors.extend(failures(samples))
            if report:
                data = dict(complete=complete, emulator=True, passed=complete and not errors,
                            samples=samples, failures=errors)
                report.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
            if complete and errors:
                raise RuntimeError("Approval verification failed " + ", ".join(errors))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    if args.report.exists():
        raise FileExistsError("An unused report path is required")
    args.report.parent.mkdir(exist_ok=True, parents=True)
    device = tablet.Tablet(args.disposable_emulator, native=True)
    with fixture(device, args.report):
        device.test(["-e", "huGuestFixture", "true", "-e", "class", TEST], 1, timeout=100)


if __name__ == "__main__":
    main()
