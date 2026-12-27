"""One explicitly requested synthetic HP session on the authorized test LAN.

Generate media-fixtures.py --uhd first for 4K. Example (wired Windows PC):
python -B android/tests/hp_lan.py --allow-lan --pc $ethernetIPv4 --tablet $serial \
    --size 3840x2160 --seconds 60 --report android/.qa/lan-1.json

Connect the already paired lab tablet to the PC's TCP 15910. Use a fresh
test profile, fixture / fixture-pass, virtual screen, H.264, no clipboard,
saved password or reconnect. No adb reverse, external player or real Mac.
"""

import argparse
from contextlib import ExitStack, suppress
import ipaddress
import json
from pathlib import Path
import select
import socket
import subprocess
import threading
import time

from cryptography.hazmat.primitives import serialization

import hp_fixture as hp
import hp_link

PORT = 15910
WAIT = 60
UDP = (5900, 5901)  # audio, video


def wired_network(address):
    pc = hp_link.private_address(address)
    # Only the validated IPv4 literal is interpolated. Require a physical
    # Ethernet interface (IF_TYPE_ETHERNET_CSMACD), not Wi-Fi, VPN or vEthernet.
    script = """
    $ErrorActionPreference = 'Stop'
    $a = @(Get-NetIPAddress -AddressFamily IPv4 -IPAddress '%s' -AddressState Preferred)
    if ($a.Count -ne 1) { exit 1 }
    $n = @(Get-NetAdapter -Physical | Where-Object {
      $_.ifIndex -eq $a[0].InterfaceIndex -and $_.InterfaceType -eq 6 -and $_.Status -eq 'Up'
    })
    if ($n.Count -ne 1) { exit 1 }
    [Console]::Write($a[0].PrefixLength)
    """ % pc
    result = subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                            capture_output=True, timeout=12, check=True)
    return ipaddress.IPv4Network((pc, int(result.stdout)), strict=False)


def endpoints(pc, serial):
    pc = hp_link.private_address(pc)
    target = hp_link.private_address(hp_link.tablet(["adb", "-s", serial]))
    net = wired_network(pc)
    if (ipaddress.IPv4Address(target) not in net or pc == target or
            ipaddress.IPv4Address(target) in (net.network_address, net.broadcast_address)):
        raise ValueError("The selected tablet must be on the wired adapter's LAN")
    return pc, target


def accept_one(listener, target):
    deadline = time.monotonic() + WAIT
    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError
        listener.settimeout(left)
        client, peer = listener.accept()
        if peer[0] == target:
            return client
        client.close()  # No banner or application data for any other address.


class Media:
    def __init__(self, stack, pc, target):
        self.udp = []
        self.seen_peer = [False, False]
        self.registration = [False, False]
        for port in UDP:
            sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
            sock.bind((pc, 0))
            # Connected datagrams constrain feedback as well as the destination.
            sock.connect((target, port))
            sock.setblocking(False)
            self.udp.append(sock)
        self.ports = [s.getsockname()[1] for s in self.udp]

    def send(self, channel, packets):
        for packet in packets:
            if self.udp[channel].send(packet) != len(packet):
                raise OSError("Short media send")

    def feedback(self):
        for sock in select.select(self.udp, [], [], 0)[0]:
            for _ in range(256):
                try:
                    packet = sock.recv(4096)
                except BlockingIOError:
                    break
                ch = self.udp.index(sock)
                first = not self.seen_peer[ch]
                self.seen_peer[ch] = True
                # The Android relay primes its firewall mapping once per port
                # with an empty datagram (relay/src/media.rs, Stream.prime).
                # This carries no report. Count it separately, never as a
                # valid ACK. Later empty packets still go to the validator.
                if first and not packet:
                    self.registration[ch] = True
                    continue
                yield ch, packet

    def close(self):
        for sock in self.udp:
            sock.close()


class Synthetic(hp.HighPerformance):
    # Public-key serialization accepted by Android X509EncodedKeySpec clients.
    public_format = serialization.PublicFormat.SubjectPublicKeyInfo

    def dispatch(self, message):
        # No keyboard, clipboard, file or other remote actions in this test.
        if message[0] == 28:
            hp.check(not self.stats["offers"], "unexpected-reoffer")
            super().dispatch(message)

    def disconnect(self):
        self.stop.set()
        with suppress(OSError):
            self.client.shutdown(socket.SHUT_RDWR)

    def feed(self, *args):
        try:
            super().feed(*args)
        finally:
            # The shared fixture normally waits for a subsequent negotiation.
            # Here the end of one synthetic stream also ends the control socket.
            if not self.stop.is_set():
                self.disconnect()

    def sent_at(self, key, previous):
        now = super().sent_at(key, previous)
        if key == "peakFrameSendGapUs" and previous and now - previous > 50_000_000:
            self.stats["sendOver50ms"] = self.stats.get("sendOver50ms", 0) + 1
            gaps = self.stats.setdefault("sendGaps", [])
            if len(gaps) < 32:
                gaps.append([self.stats["frames"], self.elapsed_ms(), (now - previous) // 1000])
        return now

    def measure(self):
        watchdog = threading.Timer(self.seconds + 35, self.disconnect)
        watchdog.daemon = True
        watchdog.start()
        try:
            self.run()
        finally:
            watchdog.cancel()
            watchdog.join()
        fields = ("phase error authenticated encrypted virtual virtualRequest hpEncodings width height "
                  "offers requestedStripes stripes frames videoPackets videoBytes audioPackets "
                  "audioFeedback videoFeedback rejectedFeedback rejectedAudioFeedback rejectedVideoFeedback "
                  "acks rateReports peakFrameSendGapUs "
                  "peakAudioSendGapUs mediaClosed workerStopped sessionElapsedMs sendOver50ms sendGaps")
        return {k: self.stats[k] for k in fields.split() if k in self.stats}


def serve(pc, target, size, seconds, numbered, preselected=False):
    frames = hp.stream_units(size, 1, numbered)
    key = hp.rsa.generate_private_key(public_exponent=65537, key_size=2048)
    with ExitStack() as stack:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
            if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            listener.bind((pc, PORT))
            listener.listen(1)
            print(json.dumps(dict(ready=True, port=PORT, waitSeconds=WAIT)), flush=True)
            client = stack.enter_context(accept_one(listener, target))
        client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        link = Media(stack, pc, target)
        session = Synthetic(client, key, lambda: None, link, size, {1: frames}, seconds, 1)
        session.preselected = preselected
        result = session.measure()
    result.update(numbered=numbered, seconds=seconds, preselected=preselected,
                  audioPortPrimed=link.registration[0], videoPortPrimed=link.registration[1])
    result["complete"] = (result["phase"] == "media-complete" and not result.get("error")
                          and result["workerStopped"] and result["frames"] >= 59 * seconds
                          and min(result["audioFeedback"], result["videoFeedback"]) > 0
                          and result["rejectedFeedback"] == 0)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--allow-lan", required=True, action="store_true")
    parser.add_argument("--pc", required=True, help="This PC's wired private IPv4")
    parser.add_argument("--tablet", required=True, help="Already paired wireless ADB IPv4:port")
    parser.add_argument("--size", choices=("1920x1080", "3840x2160"), default="1920x1080")
    parser.add_argument("--numbered", action="store_true")
    parser.add_argument("--seconds", type=int, choices=range(5, 121), default=45, metavar="5..120")
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--preselected", action="store_true",
                        help="Advertise a preselected session for clients that send their display request directly")
    args = parser.parse_args()
    if args.numbered and args.size != "1920x1080":
        parser.error("--numbered requires 1920x1080")
    if args.report.exists():
        parser.error("Choose a new report file")
    try:
        pc, target = endpoints(args.pc, args.tablet)
        size = tuple(map(int, args.size.split("x")))
        args.report.parent.mkdir(parents=True, exist_ok=True)
        with args.report.open("x", encoding="utf-8") as stream:
            try:
                result = serve(pc, target, size, args.seconds, args.numbered, args.preselected)
            except (TimeoutError, OSError, KeyboardInterrupt, hp.ProtocolError) as exc:
                result = dict(complete=False, error=type(exc).__name__)
            print(json.dumps(result), file=stream)
        print(json.dumps(result), flush=True)
        return 0 if result["complete"] else 1
    except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as exc:
        print(json.dumps(dict(ready=False, error=type(exc).__name__)), flush=True)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
