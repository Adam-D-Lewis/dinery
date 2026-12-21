"""Tests for scripts/exposure-scan.py against listeners on this machine:
it fails naming what answers beyond the allowlist, and passes when the
allowlist names it. Run: python3 -I scripts/exposure_scan_test.py"""

import os
import socket
import subprocess
import sys
import tempfile
import threading
import unittest

SCAN = os.path.join(os.path.dirname(os.path.abspath(__file__)), "exposure-scan.py")


def udp_echo():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("127.0.0.1", 0))

    def run():
        while True:
            data, peer = s.recvfrom(4096)
            s.sendto(data[:8], peer)

    threading.Thread(target=run, daemon=True).start()
    return s.getsockname()[1]


class Scan(unittest.TestCase):
    def setUp(self):
        self.tcp = socket.socket()
        self.tcp.bind(("127.0.0.1", 0))
        self.tcp.listen()
        self.tcp_port = self.tcp.getsockname()[1]
        self.udp_port = udp_echo()
        # A closed UDP port: bound then closed.
        c = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        c.bind(("127.0.0.1", 0))
        self.closed_udp = c.getsockname()[1]
        c.close()

    def tearDown(self):
        self.tcp.close()

    def scan(self, tcp, udp):
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
            f.write(f'[[host]]\nname = "127.0.0.1"\naddresses = ["127.0.0.1"]\ntcp = {tcp}\nudp = {udp}\n')
        lo = self.tcp_port - 5
        return subprocess.run(
            [sys.executable, "-I", SCAN, f.name, "--tcp-ports", f"{lo}-{self.tcp_port + 5}",
             "--udp-ports", f"{self.udp_port},{self.closed_udp}", "--no-https"],
            capture_output=True, text=True,
        )

    def test_anything_not_allowed_fails_the_scan_by_name(self):
        r = self.scan([], [])
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(f"TCP {self.tcp_port} answers", r.stderr)
        self.assertIn(f"UDP {self.udp_port} answers", r.stderr)
        self.assertNotIn(f"UDP {self.closed_udp} answers", r.stderr)

    def test_an_allowed_port_that_does_not_answer_fails_the_scan(self):
        # An unreachable host must never read as "nothing exposed".
        r = self.scan([self.tcp_port, self.tcp_port + 3], [self.udp_port, self.closed_udp])
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(f"TCP {self.tcp_port + 3} is allowed but does not answer", r.stderr)
        self.assertIn(f"UDP {self.closed_udp} is allowed but does not answer", r.stderr)

    def test_what_the_allowlist_names_passes(self):
        r = self.scan([self.tcp_port], [self.udp_port])
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
