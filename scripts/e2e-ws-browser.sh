#!/usr/bin/env bash
# The web app over dined's LAN-open WebSocket, end to end in a sandbox: a
# real `dine daemon --lan-open`, a second machine joined to its fleet and
# reached through it, the built app served with `websocket` in its
# config.json, and Chromium plus iPhone WebKit driving it. A dined with no
# workspaces needs no microsandbox, and the sandbox has the TCP this host lacks.
set -euo pipefail
cd "$(dirname "$0")/.."
repo="$PWD"
export PATH="$HOME/.cargo/bin:$PATH"
. scripts/sandbox.sh
tester=$(sandbox_name dine-browser-tester)
cargo build -q --locked --release -p dine
(cd web && npm run build >/dev/null)
site=$(mktemp -d)
cp -r web/dist/. "$site/"
echo '{"websocket": "ws://127.0.0.1:7435/ws"}' >"$site/config.json"
mkdir -p "$repo/target/ws-site" && rm -rf "$repo/target/ws-site" && cp -r "$site" "$repo/target/ws-site" && rm -rf "$site"

browser_sandbox "$tester" "$repo"
cleanup() {
	msb exec "$tester" -- bash -c 'pkill -x dine-ws; pkill -f "http.server 8080"; tail -5 /tmp/ws-dined.log /tmp/ws-dined-b.log' 2>/dev/null | sed 's/^/dined: /' || true
	msb stop -q "$tester" 2>/dev/null || true
}
trap cleanup EXIT
msb cp -q "$repo/target/release/dine" "$tester:/opt/dine-ws"
# dined requires the sign-in proxy's secret of every connection; the
# browser sends it as the proxy would (web/tests/ws.mjs).
secret=$(openssl rand -hex 32)
msb exec -d "$tester" -- bash -c "rm -rf /tmp/ws-dine && mkdir -p /tmp/ws-dine && DINE_HOME=/tmp/ws-dine DINE_NAME=machine-a DINE_GUEST=/opt/no-guest DINE_LAN_ORIGINS=http://127.0.0.1:8080 DINE_LAN_PROXY_SECRET=$secret /opt/dine-ws daemon --lan-open >/tmp/ws-dined.log 2>&1" >/dev/null
msb exec -d "$tester" -- python3 -m http.server 8080 --bind 127.0.0.1 --directory /src/target/ws-site >/dev/null
msb exec "$tester" -- bash -c 'for _ in $(seq 120); do (exec 3<>/dev/tcp/127.0.0.1/7435) 2>/dev/null && break; sleep 0.5; done'
# A second machine joins machine-a's fleet; the app reaches it through machine-a.
msb exec -d "$tester" -- bash -c 'rm -rf /tmp/ws-dine-b && mkdir -p /tmp/ws-dine-b && DINE_HOME=/tmp/ws-dine-b DINE_NAME=machine-b DINE_GUEST=/opt/no-guest /opt/dine-ws daemon >/tmp/ws-dined-b.log 2>&1' >/dev/null
msb exec "$tester" -- bash -c 'for _ in $(seq 100); do [ -S /tmp/ws-dine-b/dined.sock ] && break; sleep 0.2; done
token=$(DINE_HOME=/tmp/ws-dine /opt/dine-ws invite | awk "/dine join/ {print \$3}")
DINE_HOME=/tmp/ws-dine-b /opt/dine-ws join "$token"'
msb exec "$tester" -- bash -c "cp /src/web/tests/ws.mjs /opt/t/ && cd /opt/t && DINE_LAN_PROXY_SECRET=$secret node ws.mjs http://127.0.0.1:8080/ machine-a machine-b /src/docs/screenshots"
