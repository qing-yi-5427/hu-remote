"""Mirror the Windows client's endpoint naming when staging isolated LAN tests."""

import argparse
import hashlib
import ipaddress
import os
import string
from pathlib import Path

LOWER = str.maketrans(string.ascii_uppercase, string.ascii_lowercase)
PRIVATE = tuple(
    ipaddress.ip_network(cidr) for cidr in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
)


def record(host, port, *, ssh=False):
    # Same normalization as ard_core::identity::HostIdentity::at. A discovery
    # candidate is only a dialing hint. It never changes the trusted name.
    name = host.strip().strip("[]").rstrip(".").translate(LOWER)
    if not name or not 0 < port <= 65535:
        raise ValueError("Invalid endpoint")
    if "%" not in name:
        try:
            ip = ipaddress.ip_address(name)
        except ValueError:
            pass
        else:
            mapped = ip.ipv4_mapped if ip.version == 6 else None
            name = f"::ffff:{mapped}" if mapped is not None else str(ip)
    key = hashlib.sha256(f"{name}\n{port}".encode()).hexdigest()
    return Path("PerchDesk", "trusted-ssh-hosts" if ssh else "trusted-hosts", key)


def pinned_key(host, port, *, ssh=False):
    rel = record(host, port, ssh=ssh)
    try:
        with (Path(os.environ["LOCALAPPDATA"]) / rel).open("rb") as src:
            fingerprint = src.read(33)
    except OSError:
        fingerprint = b""
    if len(fingerprint) != 32:
        kind = "SSH" if ssh else "ARD"
        raise ValueError(f"Missing or invalid {kind} host pin. Verify the Mac in the client first.")
    return fingerprint


def stage(profile, host, port, *, ssh=False):
    rel = record(host, port, ssh=ssh)
    fingerprint = pinned_key(host, port, ssh=ssh)
    path = Path(profile) / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as output:
        output.write(fingerprint)


def discovery_ip(value):
    error = argparse.ArgumentTypeError("Use a previously verified private LAN IPv4 address")
    try:
        ip = ipaddress.IPv4Address(value)
    except ValueError:
        raise error from None
    if not any(ip in network for network in PRIVATE):
        raise error
    return str(ip)


def check_hint(parser, host, candidate):
    if candidate is not None and not (host or "").lower().rstrip(".").endswith(".local"):
        parser.error("--discovery-ip requires a previously pinned .local host")
