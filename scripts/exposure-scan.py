#!/usr/bin/env python3
"""Scans the fleet's public addresses from outside and fails on anything
the allowlist (.github/exposure.toml) does not name: every TCP port, a set
of UDP ports, HTTPS paths and old TLS versions. Standard library only.
See docs/design/exposure.md.

    python3 -I scripts/exposure-scan.py .github/exposure.toml [--tcp-ports 1-65535]
"""

import argparse
import asyncio
import socket
import ssl
import sys
import tomllib
import urllib.error
import urllib.request
import warnings

# Old TLS versions are offered on purpose, to see the server refuse them.
warnings.filterwarnings("ignore", category=DeprecationWarning)

# UDP ports probed: the well-known services, iroh's and dine's own, and
# the allowlist's. A UDP port counts as open only when something answers.
UDP_PROBE = sorted(
    {53, 67, 69, 123, 137, 161, 443, 500, 1194, 1900, 3340, 3478, 4500, 5060,
     5353, 7435, 7436, 7437, 7842, 7843, 7844, 8443, 9090, 11211, 51820}
)
# What a UDP probe sends: a DNS query (answered by DNS servers) and a
# QUIC-looking long-header packet with an unknown version (a QUIC server
# answers with Version Negotiation).
UDP_PAYLOADS = [
    bytes.fromhex("12340100000100000000000007657861 6d706c6503636f6d0000010001".replace(" ", "")),
    bytes([0xC0, 0x1A, 0x2A, 0x3A, 0x4A, 0x08]) + b"\x01" * 8 + b"\x08" + b"\x02" * 8 + b"\x00" * 1180,
]


async def tcp_open(addr, port, sem, timeout=3.0):
    async with sem:
        try:
            _, w = await asyncio.wait_for(asyncio.open_connection(addr, port), timeout)
        except (OSError, asyncio.TimeoutError):
            return False
        w.close()
        try:
            await w.wait_closed()
        except OSError:
            pass
        return True


async def tcp_scan(addr, ports):
    sem = asyncio.Semaphore(500)
    found = await asyncio.gather(*(tcp_open(addr, p, sem) for p in ports))
    return [p for p, ok in zip(ports, found) if ok]


def udp_answers(addr, port, tries=2, wait=2.0):
    family = socket.AF_INET6 if ":" in addr else socket.AF_INET
    for payload in UDP_PAYLOADS:
        for _ in range(tries):
            s = socket.socket(family, socket.SOCK_DGRAM)
            s.settimeout(wait)
            try:
                s.connect((addr, port))
                s.send(payload)
                s.recv(4096)
                return True
            except (socket.timeout, ConnectionRefusedError, OSError):
                pass
            finally:
                s.close()
    return False


def https_status(host, addr, path):
    """The status of GET https://host/path sent to addr, with the
    certificate checked for host."""
    ctx = ssl.create_default_context()

    class To(urllib.request.HTTPSHandler):
        def https_open(self, req):
            import http.client

            class Conn(http.client.HTTPSConnection):
                def connect(self):
                    sock = socket.create_connection((addr, 443), 10)
                    self.sock = ctx.wrap_socket(sock, server_hostname=host)

            return self.do_open(Conn, req)

    opener = urllib.request.build_opener(To(context=ctx))
    try:
        with opener.open(urllib.request.Request(f"https://{host}{path}"), timeout=10) as r:
            return r.status
    except urllib.error.HTTPError as e:
        return e.code


def old_tls_spoken(host, addr):
    """The TLS versions older than 1.2 the server completes a handshake in."""
    spoken = []
    for name, v in [("TLS 1.0", ssl.TLSVersion.TLSv1), ("TLS 1.1", ssl.TLSVersion.TLSv1_1)]:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
        try:
            ctx.set_ciphers("DEFAULT:@SECLEVEL=0")
            ctx.minimum_version = v
            ctx.maximum_version = v
        except (ValueError, ssl.SSLError):
            continue
        try:
            with socket.create_connection((addr, 443), 10) as s:
                with ctx.wrap_socket(s, server_hostname=host):
                    spoken.append(name)
        except (ssl.SSLError, OSError):
            pass
    return spoken


def what_answers(addr, port):
    """A few words on what listens on addr:port, for the owner: what it
    says first, its certificate, or its answer to an HTTP request."""
    said = []
    try:
        with socket.create_connection((addr, port), 5) as s:
            s.settimeout(2)
            try:
                first = s.recv(200)
                if first:
                    said.append(f"says {first[:80]!r}")
            except (socket.timeout, OSError):
                pass
    except OSError as e:
        return f"({e})"
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    try:
        with socket.create_connection((addr, port), 5) as raw:
            with ctx.wrap_socket(raw) as t:
                cert = t.getpeercert(binary_form=True)
                said.append(f"TLS {t.version()}, certificate of {len(cert or b'')} bytes")
                t.settimeout(3)
                t.sendall(b"GET / HTTP/1.0\r\n\r\n")
                said.append(f"HTTPS {t.recv(120)[:60]!r}")
    except (ssl.SSLError, OSError):
        try:
            with socket.create_connection((addr, port), 5) as h:
                h.settimeout(3)
                h.sendall(b"GET / HTTP/1.0\r\n\r\n")
                said.append(f"HTTP {h.recv(120)[:60]!r}")
        except OSError:
            pass
    return "; ".join(said) or "accepts and says nothing"


def addresses_of(host):
    """The listed addresses and whatever the name resolves to now."""
    found = set(host.get("addresses", []))
    if "." in host["name"] and not host["name"].replace(".", "").isdigit():
        try:
            for info in socket.getaddrinfo(host["name"], None, proto=socket.IPPROTO_TCP):
                found.add(info[4][0])
        except socket.gaierror:
            pass
    return sorted(found)


def ports(spec):
    lo, _, hi = spec.partition("-")
    return list(range(int(lo), int(hi or lo) + 1))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("config")
    ap.add_argument("--tcp-ports", default="1-65535")
    ap.add_argument("--udp-ports", default=None, help="comma separated; default: a built-in set")
    ap.add_argument("--no-https", action="store_true")
    args = ap.parse_args()
    with open(args.config, "rb") as f:
        hosts = tomllib.load(f)["host"]
    problems = []
    for host in hosts:
        name = host["name"]
        allowed_tcp = set(host.get("tcp", []))
        allowed_udp = set(host.get("udp", []))
        udp = sorted(
            (set(int(p) for p in args.udp_ports.split(",")) if args.udp_ports else set(UDP_PROBE))
            | allowed_udp
        )
        addrs = addresses_of(host)
        if not addrs:
            problems.append(f"{name}: no address")
        for addr in addrs:
            open_tcp = asyncio.run(tcp_scan(addr, ports(args.tcp_ports)))
            print(f"{name} {addr}: TCP open {open_tcp}")
            for p in open_tcp:
                if p not in allowed_tcp:
                    problems.append(
                        f"{name} {addr}: TCP {p} answers and is not allowed ({what_answers(addr, p)})"
                    )
            # A host that answers nothing is unreachable from here, not safe.
            scanned = set(ports(args.tcp_ports))
            for p in sorted(allowed_tcp & scanned - set(open_tcp)):
                problems.append(f"{name} {addr}: TCP {p} is allowed but does not answer")
            open_udp = [p for p in udp if udp_answers(addr, p)]
            print(f"{name} {addr}: UDP answering {open_udp}")
            for p in open_udp:
                if p not in allowed_udp:
                    problems.append(f"{name} {addr}: UDP {p} answers and is not allowed")
            for p in sorted(allowed_udp - set(open_udp)):
                problems.append(f"{name} {addr}: UDP {p} is allowed but does not answer")
            if args.no_https or 443 not in open_tcp:
                continue
            for path, want in host.get("https", {}).items():
                got = https_status(name, addr, path)
                print(f"{name} {addr}: https {path} -> {got}")
                if got != want:
                    problems.append(f"{name} {addr}: https {path} answered {got}, not {want}")
            for path in host.get("closed", []):
                got = https_status(name, addr, path)
                print(f"{name} {addr}: https {path} -> {got}")
                if got != 404:
                    problems.append(f"{name} {addr}: https {path} answered {got}, not 404")
            old = old_tls_spoken(name, addr)
            print(f"{name} {addr}: TLS older than 1.2 spoken: {old or 'none'}")
            for v in old:
                problems.append(f"{name} {addr}: {v} is spoken")
    if problems:
        print("\nExposed beyond the allowlist (.github/exposure.toml):", file=sys.stderr)
        for p in problems:
            print(f"  {p}", file=sys.stderr)
        sys.exit(1)
    print("\nNothing answers beyond the allowlist.")


if __name__ == "__main__":
    main()
