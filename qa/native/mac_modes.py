"""Read active CoreGraphics display modes through the existing pinned Mac SSH service.

The Mac must already have Apple's Python 3. No script, result, screenshot or
credential file is written there. Launch a fresh probe for each phase.
"""

import argparse
import hashlib
import hmac
import inspect
import json
import logging
import math
import socket
import sys
from contextlib import closing
from pathlib import Path

import host_pin

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from fullscreen_modes import mac_reader

# Do not invoke a developer-tool shim on a Mac without developer tools.
READ_MODES = (
    "/usr/bin/xcode-select -p >/dev/null 2>&1 && "
    "/usr/bin/xcrun --find python3 >/dev/null 2>&1 && "
    "/usr/bin/python3 -I -B -S -"
)
KEYS = ("Width", "Height", "PixelWidth", "PixelHeight", "RefreshRate")
MAX_REPLY = 256 * 1024


def payload():
    # Source only. Neither the SSH target nor the test account is interpolated.
    code = (
        inspect.getsource(mac_reader)
        + """
import json, time
read = mac_reader(allow_inactive=True)
snapshots = []
names = {}
start = time.monotonic()
for turn in range(51):
    time.sleep(max(0.0, start + turn / 10 - time.monotonic()))
    view = read()
    displays = view['displays']
    row = {
        str(names.setdefault(k, len(names))): v for k, v in displays.items()
    }
    snapshots.append([round((time.monotonic() - start)*1000, 2), view["online"], row])
print(json.dumps(snapshots, allow_nan=False, separators=(',', ':')))
"""
    )
    return code.encode("utf8")


def check_modes(snapshots):
    if not isinstance(snapshots, list) or len(snapshots) != 51:
        raise ValueError("incomplete Mac samples")
    identifiers = {str(n) for n in range(32 * 51)}
    samples = []
    gaps = []
    previous = None
    previous_at = None
    unknown = False
    inactive = 0
    for stamp, online, displays in snapshots:
        if type(stamp) not in (float, int) or not math.isfinite(stamp) or stamp < 0:
            raise ValueError("invalid clock")
        if (
            not isinstance(displays, dict)
            or type(online) is not int
            or not len(displays) <= online <= 32
        ):
            raise ValueError("invalid display count")
        for identifier, mode in displays.items():
            if identifier not in identifiers or set(mode) != set(KEYS):
                raise ValueError("unknown display fields")
            if any(type(mode[k]) is not int or mode[k] < 1 for k in KEYS[:4]):
                raise ValueError("missing mode geometry")
            hz = mode["RefreshRate"]
            if type(hz) not in (float, int) or not math.isfinite(hz) or hz < 0:
                raise ValueError("invalid refresh rate")
            unknown |= hz == 0
        if previous_at is not None:
            if stamp <= previous_at:
                raise ValueError("non-monotonic Mac time")
            gaps.append(stamp - previous_at)
        if not displays:
            inactive += 1
        if (online, displays) != previous:
            samples.append({"at_ms": stamp, "online": online, "displays": displays})
        previous_at, previous = stamp, (online, displays)
    span = snapshots[-1][0] - snapshots[0][0]
    if span < 4800 or max(gaps) > 300:
        raise ValueError("Mac sampling gaps")
    return {
        "samples": len(snapshots),
        "span_ms": round(span, 2),
        "max_gap_ms": round(max(gaps), 2),
        "inactive_samples": inactive,
        "unknown_refresh": unknown or bool(inactive),
        "modes": samples,
    }


def sample(transport, pin, account):
    key = transport.get_remote_server_key().asbytes()
    if not hmac.compare_digest(hashlib.sha256(key).digest(), pin):
        raise ValueError("unexpected SSH server identity")
    user, password = account.read_text(encoding="utf-8-sig").splitlines()[:2]
    transport.auth_password(user, password, fallback=False)
    if not transport.is_authenticated():
        raise ValueError("authentication did not complete")
    with closing(transport.open_session(timeout=8)) as channel:
        channel.settimeout(14)
        channel.exec_command(READ_MODES)
        channel.sendall(payload())
        channel.shutdown_write()
        with closing(channel.makefile("rb")) as stream:
            body = stream.read(MAX_REPLY + 1)
        if len(body) > MAX_REPLY or channel.recv_exit_status() != 0:
            raise ValueError("Mac mode probe unavailable")
    return check_modes(json.loads(body))


def read(host, candidate, account):
    import paramiko

    pin = host_pin.pinned_key(host, 22, ssh=True)
    ip = host_pin.discovery_ip(candidate or socket.gethostbyname(host))
    with (
        socket.create_connection((ip, 22), timeout=6) as sock,
        closing(paramiko.Transport(sock)) as transport,
    ):
        prefs = transport.get_security_options()
        prefs.key_types = tuple(
            k
            for k in (
                "ecdsa-sha2-nistp256",
                "ecdsa-sha2-nistp384",
                "ecdsa-sha2-nistp521",
                "rsa-sha2-512",
                "rsa-sha2-256",
                "ssh-ed25519",
            )
            if k in prefs.key_types
        )
        transport.auth_timeout = 10
        transport.start_client(timeout=6)
        return sample(transport, pin, account)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--host", required=True)
    ap.add_argument("--account", type=Path, required=True)
    ap.add_argument("--discovery-ip", type=host_pin.discovery_ip)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--require-active", action="store_true")
    args = ap.parse_args()
    host_pin.check_hint(ap, args.host, args.discovery_ip)
    if args.output.exists():
        ap.error("use a new output file")
    from paramiko import SSHException

    logging.getLogger("paramiko").setLevel(logging.CRITICAL)
    try:
        result = read(args.host, args.discovery_ip, args.account)
    except (
        OSError,
        ValueError,
        TypeError,
        KeyError,
        EOFError,
        SSHException,
        argparse.ArgumentTypeError,
    ) as error:
        print("No verified Mac display report:", type(error).__name__, file=sys.stderr)
        return 1
    with args.output.open("x", encoding="utf8", newline="\n") as output:
        json.dump(result, output, indent=2, allow_nan=False)
        output.write("\n")
    print(json.dumps(result))
    return int(args.require_active and bool(result["inactive_samples"]))


if __name__ == "__main__":
    raise SystemExit(main())
