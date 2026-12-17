"""End to end test of dine-net: a real gVisor container whose network
namespace's only way out is dine-net (microsandbox's engine), as dined sets
it up (docs/design/credential-proxy.md). Runs unprivileged, in a user
namespace. Usage: harness.py DINE_NET RUNSC WORKDIR (see e2e-dine-net.sh).

Checks, each printed with what was seen:
- the real value goes in the credential's header on its host;
- another header on that host keeps the placeholder;
- the placeholder sent to another host, or over plain HTTP, is not swapped;
- private addresses and cloud metadata are refused;
- the sandbox holds only the placeholder and the CA's certificate.
"""
import json, os, socket, subprocess, sys

PLACEHOLDER = "$MSB_DINE_SECRET_e2e0011223344"
REAL = "ghp_e2ealicerealvalue0123456789"
SECRET = {
    "name": "DINE_SECRET_e2e0011223344",
    "placeholder": PLACEHOLDER,
    "value": REAL,
    "hosts": ["httpbin.org"],
    "headers": ["Authorization"],
    "passthrough": ["*"],
}


def ca(work):
    """A throwaway CA, as dined makes one: openssl, EC P-256."""
    key, crt = os.path.join(work, "ca.key"), os.path.join(work, "ca.crt")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
                    "-nodes", "-keyout", key, "-out", crt, "-days", "1", "-subj", "/CN=dine-net e2e CA",
                    "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
                    "-addext", "keyUsage=critical,keyCertSign,cRLSign"],
                   check=True, capture_output=True)
    return open(crt).read(), open(key).read()


def outer(dine_net, runsc, work):
    procs = []
    try:
        run_outer(dine_net, runsc, work, procs)
    finally:
        for p in procs:
            p.kill()


def run_outer(dine_net, runsc, work, procs):
    cert, key = ca(work)
    os.remove(os.path.join(work, "ca.key"))
    a, b = socket.socketpair()
    inner = subprocess.Popen(["unshare", "-rnm", sys.executable, "-I", __file__, "inner", runsc, work, str(b.fileno())],
                             pass_fds=[b.fileno()])
    procs.append(inner)
    b.close()
    _, fds, _, _ = socket.recv_fds(a, 16, 1)
    pkt = fds[0]
    net = subprocess.Popen([dine_net, "--fd", str(pkt)], pass_fds=[pkt], stdin=subprocess.PIPE,
                           stdout=subprocess.PIPE, text=True, env={})
    procs.append(net)
    os.close(pkt)
    net.stdin.write(json.dumps({"secrets": [SECRET], "ca_cert": cert, "ca_key": key}))
    net.stdin.close()
    guest = net.stdout.readline()
    if not guest:
        sys.exit("dine-net printed no guest addresses")
    # What dine-net was given on its command line; its memory, variables
    # and descriptors are closed even to its own user (not dumpable).
    seen = open(f"/proc/{net.pid}/cmdline", "rb").read()
    closed = True
    for f in ("environ", "mem"):
        try:
            open(f"/proc/{net.pid}/{f}", "rb").read(1)
            closed = False
        except PermissionError:
            pass
    a.sendall(guest.encode())
    code = inner.wait()
    net.kill()
    failed = code != 0
    if REAL.encode() in seen or b"PRIVATE KEY" in seen:
        print("FAIL: dine-net's command line holds a secret")
        failed = True
    if not closed:
        print("FAIL: dine-net's variables or memory can be read by its own user")
        failed = True
    else:
        print("ok: dine-net's variables and memory are closed to its own user")
    sys.exit(1 if failed else 0)


def ip(*args):
    subprocess.run(["ip", *args], check=True)


def inner(runsc, work, fd):
    s = socket.socket(fileno=int(fd))
    s.settimeout(60)
    ip("link", "add", "eth0", "type", "veth", "peer", "name", "dnet")
    ip("link", "set", "dnet", "up")
    ip("link", "set", "lo", "up")
    p = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
    p.bind(("dnet", 0))
    socket.send_fds(s, [b"x"], [p.fileno()])
    p.close()
    g = json.loads(s.recv(1000))
    ip("link", "set", "eth0", "address", g["mac"])
    ip("addr", "add", f'{g["address"]}/{g["prefix"]}', "dev", "eth0")
    ip("link", "set", "eth0", "up")
    ip("route", "add", "default", "via", g["gateway"])
    resolv = os.path.join(work, "resolv.conf")
    open(resolv, "w").write(f'nameserver {g["gateway"]}\n')
    with open(os.path.join(work, "ca.crt")) as f:
        cert = f.read()
    bundle = os.path.join(work, "bundle")
    os.makedirs(os.path.join(bundle, "tmp"), exist_ok=True)
    checks = os.path.join(work, "checks.sh")
    open(checks, "w").write(CHECKS)
    spec = {
        "ociVersion": "1.0.0",
        "process": {"user": {"uid": 0, "gid": 0}, "args": ["/bin/sh", "/tmp/checks.sh"],
                    "env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "HOME=/tmp",
                            "CA=/tmp/ca.crt", "PH=" + PLACEHOLDER, "REAL_LEN=%d" % len(REAL)],
                    "cwd": "/"},
        "root": {"path": "/", "readonly": True},
        "hostname": "e2e",
        "mounts": [
            {"destination": "/proc", "type": "proc", "source": "proc"},
            {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs"},
            {"destination": "/etc/resolv.conf", "type": "bind", "source": resolv, "options": ["rbind", "ro"]},
            {"destination": "/tmp/ca.crt", "type": "bind", "source": os.path.join(work, "ca.crt"), "options": ["rbind", "ro"]},
            {"destination": "/tmp/checks.sh", "type": "bind", "source": checks, "options": ["rbind", "ro"]},
        ],
        "linux": {"namespaces": [{"type": "pid"}, {"type": "ipc"}, {"type": "uts"}, {"type": "mount"},
                                 {"type": "network", "path": "/proc/self/ns/net"}]},
    }
    json.dump(spec, open(os.path.join(bundle, "config.json"), "w"))
    out = subprocess.run([runsc, *os.environ.get("E2E_RUNSC_FLAGS", "").split(), "--gso=false", "--network=sandbox", "--ignore-cgroups",
                          "--root", os.path.join(work, "runsc"), "run", "--bundle", bundle, "e2e-dine-net"],
                         capture_output=True, text=True)
    print(out.stdout, end="")
    print(out.stderr, end="", file=sys.stderr)
    # The real value must not have reached the sandbox: the checks print
    # what came back, and a swapped value only ever comes back echoed by
    # httpbin to the one check that expects it.
    sys.exit(0 if "FAIL" not in out.stdout and "ALL PASSED" in out.stdout else 1)


# Runs inside the gVisor container. Placeholders and values are compared by
# the checks themselves; the real value is known only by its length here.
CHECKS = r'''
fail=0
ok() { echo "ok: $1"; }
bad() { echo "FAIL: $1"; fail=1; }
h=$(curl -sS --max-time 20 --cacert $CA -H "Authorization: Bearer $PH" -H "X-Other: $PH" https://httpbin.org/headers)
auth=$(printf '%s' "$h" | sed -n 's/.*"Authorization": "Bearer \([^"]*\)".*/\1/p')
other=$(printf '%s' "$h" | sed -n 's/.*"X-Other": "\([^"]*\)".*/\1/p')
[ -n "$auth" ] && [ "$auth" != "$PH" ] && [ ${#auth} -eq $REAL_LEN ] && ok "its host got the real value in Authorization" || bad "Authorization on httpbin.org: $auth"
[ "$other" = "$PH" ] && ok "another header kept the placeholder" || bad "X-Other: $other"
e=$(curl -sS --max-time 20 --cacert $CA -H "Authorization: Bearer $PH" https://postman-echo.com/headers)
case "$e" in *"Bearer $PH"*) ok "another host got the placeholder unchanged";; *) bad "postman-echo.com saw: $e";; esac
p=$(curl -sS --max-time 20 -H "Authorization: Bearer $PH" http://httpbin.org/headers)
case "$p" in *"Bearer $PH"*) ok "plain http to its host is not swapped";; *) bad "http://httpbin.org saw: $p";; esac
for a in 169.254.169.254 10.0.0.1 192.168.1.1 172.16.0.1 100.64.0.1; do
  r=$(curl -s --max-time 6 -o /dev/null -w '%{http_code}' http://$a/)
  case "$r" in 403|000) ok "$a refused ($r)";; *) bad "$a answered $r";; esac
done
[ $fail -eq 0 ] && echo "ALL PASSED"
'''

if __name__ == "__main__":
    if sys.argv[1] == "inner":
        inner(*sys.argv[2:])
    else:
        outer(*sys.argv[1:])
