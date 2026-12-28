"""One read-only Android observation on a pinned QA target.

Only encrypted session traffic crosses adb reverse. The TCP destination and
allowed UDP peer are fixed by the operator. Never accept a destination address
from the emulator. The local fixture exercises the same forwarding code.
"""

import select
import socket
import struct
import threading
from contextlib import ExitStack

if __package__:
    from .probe import check
else:
    from probe import check

LOCAL = "127.0.0.1"


def read_exact(client, n):
    received = bytearray()
    while len(received) < n:
        data = client.recv(n - len(received))
        if not data:
            raise EOFError
        received.extend(data)
    return received


def exclusive(sock):
    if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
    return sock


def listen():
    s = exclusive(socket.socket())
    try:
        s.bind((LOCAL, 0))
        s.listen(1)
        s.settimeout(0.25)
        return s
    except Exception:
        s.close()
        raise


class Forward:
    def __init__(self, peer, hp, fixture=None):
        self.peer = peer
        self.hp = hp
        self.fixture = fixture
        self.stack = ExitStack()
        self.stop = threading.Event()
        self.workers = []
        self.udp = []
        self.ports = [None, None]
        self.counters = {
            "tcpAccepted": 0,
            "audio": 0,
            "video": 0,
            "audioFeedback": 0,
            "videoFeedback": 0,
            "unmatched": 0,
            "malformed": 0,
            "rejectedFeedback": 0,
            "failures": 0,
        }
        self.fixture_stats = {}

    def start(self, receive):
        def task():
            try:
                receive()
            except (OSError, EOFError):
                pass  # disconnected endpoint, checked by the instrumented session
            except Exception:  # noqa: BLE001 - Never log a peer address or payload from a worker.
                if not self.stop.is_set():
                    self.counters["failures"] += 1

        t = threading.Thread(target=task, daemon=True)
        self.workers.append(t)
        t.start()

    def __enter__(self):
        try:
            self.tcp = self.stack.enter_context(listen())
            self.reverses = {15926: self.tcp.getsockname()[1]}
            if self.hp:
                self.bridge = self.stack.enter_context(listen())
                self.reverses[15927] = self.bridge.getsockname()[1]
                local = LOCAL
                if self.fixture is None:
                    # Choose the same outgoing IP as the future TCP connection.
                    # UDP connect does not send or probe network traffic.
                    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
                        route.connect(self.peer)
                        local = route.getsockname()[0]
                for port in (5900, 5901):
                    s = self.stack.enter_context(
                        exclusive(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
                    )
                    s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
                    # The in-process fixture knows our assigned ports. Keep
                    # the fixed ARD host ports free for unrelated sessions.
                    s.bind((local, 0 if self.fixture is not None else port))
                    self.udp.append(s)
                self.start(self.datagrams)
            self.start(self.session)
            return self
        except Exception:
            self.__exit__(None, None, None)
            raise

    def __exit__(self, *_):
        self.stop.set()
        self.stack.close()
        for worker in self.workers:
            worker.join(4)
        check(
            not any(worker.is_alive() for worker in self.workers),
            "forwarder did not stop",
        )

    def accept(self, sock):
        while not self.stop.is_set():
            try:
                connection, source = sock.accept()
            except TimeoutError:
                continue
            if source[0] != LOCAL:
                connection.close()
                continue
            connection.settimeout(6)
            connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            return connection
        raise EOFError

    def session(self):
        with self.accept(self.tcp) as client:
            self.counters["tcpAccepted"] += 1
            if self.fixture is not None:
                destinations = tuple(s.getsockname()[1] for s in self.udp)
                self.fixture(client, self.fixture_stats, destinations)
                return
            with socket.create_connection(self.peer, timeout=8) as mac:
                mac.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                while not self.stop.is_set():
                    for source in select.select([client, mac], [], [], 0.1)[0]:
                        payload = source.recv(65536)
                        if not payload:
                            return
                        (mac if source is client else client).sendall(payload)

    def datagrams(self):
        with self.accept(self.bridge) as tunnel:
            check(read_exact(tunnel, 9) == b"Hu UDP 1\n", "invalid tunnel")
            pending = bytearray()
            while not self.stop.is_set():
                for source in select.select([tunnel, *self.udp], [], [], 0.1)[0]:
                    if source is tunnel:
                        fragment = tunnel.recv(65536)
                        if not fragment:
                            return
                        pending.extend(fragment)
                        while len(pending) >= 3:
                            chan, n = struct.unpack_from(">BH", pending)
                            check(chan <= 1 and 0 < n <= 4096, "invalid feedback frame")
                            if len(pending) < n + 3:
                                break
                            self.feedback(chan, pending[3 : 3 + n])
                            del pending[: 3 + n]
                    else:
                        channel = self.udp.index(source)
                        data, sender = source.recvfrom(65535)
                        frame = self.packet(channel, data, sender)
                        if frame:
                            tunnel.sendall(frame)

    def packet(self, channel, data, source):
        if source[0] != self.peer[0] or not 1024 <= source[1] <= 65535:
            self.counters["unmatched"] += 1
            return None
        if not 22 <= len(data) <= 4096:
            self.counters["malformed"] += 1
            return None
        if self.ports[channel] is None:
            self.ports[channel] = source[1]
        if self.ports[channel] != source[1]:
            self.counters["unmatched"] += 1
            return None
        self.counters[("audio", "video")[channel]] += 1
        return struct.pack(">BHH", channel, source[1], len(data)) + data

    def feedback(self, channel, payload):
        port = self.ports[channel]
        if not port or not 1 <= len(payload) <= 4096:
            self.counters["rejectedFeedback"] += 1
            return
        self.udp[channel].sendto(payload, (self.peer[0], port))
        self.counters[("audioFeedback", "videoFeedback")[channel]] += 1
