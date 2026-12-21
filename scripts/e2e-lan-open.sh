#!/usr/bin/env bash
# LAN-open mode end to end. Machine A runs `dine daemon --lan-open` in a
# sandbox (which has the TCP this host lacks) and is driven with Node's
# WebSocket; machine B runs on this host with real microsandbox VMs.
#   1. A alone: List, Watch, Fleet, refusals and the Origin rule.
#   2. A joins B's fleet; A's LAN gateway key reaches B by fleet sync.
#   3. Through A's WebSocket, `?machine=<B>`: Fleet, List, Watch, a new
#      agent on B, attach echoes, and B refuses what LAN-open may not do.
#   4. `dine revoke <gateway>` on A stops forwarding with a clear error.
# DINE_E2E_B_COMMIT=<commit> runs B from that commit instead, to show an
# older dined serves the gateway unchanged.
set -euo pipefail
cd "$(dirname "$0")/.."
repo="$PWD"
export PATH="$HOME/.cargo/bin:$PATH"
name="dine-lan-open-$$"
image="mcr.microsoft.com/playwright:v1.65.0-noble@sha256:f6fe3cf9a493670b9a20f33597a807262abb25c40c31839ba4ac1dbc51fe7366"

b_bin="$repo/target/release/dine"
if [ -n "${DINE_E2E_B_COMMIT:-}" ]; then
	src="$repo/target/old-b-src"
	rm -rf "$src" && mkdir -p "$src"
	git archive "$DINE_E2E_B_COMMIT" | tar -x -C "$src"
	cargo build -q --locked --release -p dine --manifest-path "$src/Cargo.toml" --target-dir "$repo/target"
	cp "$repo/target/release/dine" "$repo/target/dine-old-b"
	b_bin="$repo/target/dine-old-b"
	echo "machine B runs dine from $(git rev-parse --short "$DINE_E2E_B_COMMIT")"
fi
cargo build -q --locked --release -p dine
cargo build -q --locked --release --target x86_64-unknown-linux-musl -p dine-guest
export DINE_GUEST="$repo/target/x86_64-unknown-linux-musl/release/dine-guest"

bhome=$(mktemp -d)
b() { DINE_HOME="$bhome" "$b_bin" "$@"; }
a() { msb exec "$name" -- env DINE_HOME=/tmp/dine /opt/dine "$@"; }
cleanup() {
	msb exec "$name" -- cat /tmp/dined.log 2>/dev/null | tail -20 | sed 's/^/dined A: /' || true
	msb rm -f -q "$name" 2>/dev/null || true
	for ws in $(b ls --ids 2>/dev/null); do b rm "$ws" >/dev/null 2>&1 || true; done
	[ -n "${b_pid:-}" ] && kill "$b_pid" 2>/dev/null || true
	tail -20 "$bhome/dined.log" 2>/dev/null | sed 's/^/dined B: /' || true
	rm -rf "$bhome"
}
trap cleanup EXIT

DINE_HOME="$bhome" DINE_NAME=machine-b "$b_bin" daemon >"$bhome/dined.log" 2>&1 &
b_pid=$!

msb create -q --name "$name" -m 1200M -c 1 "$image"
msb cp -q "$repo/target/release/dine" "$name:/opt/dine"
msb cp -q "$repo/scripts/e2e-lan-open.mjs" "$name:/opt/e2e-lan-open.mjs"
# dined requires the sign-in proxy's secret of every connection; the test
# client sends it as the proxy would.
secret=$(openssl rand -hex 32)
msb exec -d "$name" -- bash -c "mkdir -p /tmp/dine && DINE_HOME=/tmp/dine DINE_NAME=lan-open-box DINE_GUEST=/opt/no-guest DINE_LAN_ORIGINS=http://127.0.0.1:8080 DINE_LAN_PROXY_SECRET=$secret /opt/dine daemon --lan-open >/tmp/dined.log 2>&1" >/dev/null
# dined listens once its identity and fleet exist, which takes the relay.
for _ in $(seq 120); do
	if msb exec "$name" -- bash -c 'exec 3<>/dev/tcp/127.0.0.1/7435' 2>/dev/null; then break; fi
	sleep 0.5
done
drive() { msb exec "$name" -- env DINE_LAN_PROXY_SECRET="$secret" node /opt/e2e-lan-open.mjs ws://127.0.0.1:7435/ws http://127.0.0.1:8080 "$@"; }
drive local

for _ in $(seq 100); do [ -S "$bhome/dined.sock" ] && break; sleep 0.2; done
token=$(b invite | awk '/dine join/ {print $3}')
a join "$token"
start=$(date +%s%N)
until b fleet | grep -q "lan-open-box LAN gateway"; do
	[ $(( ($(date +%s%N) - start) / 1000000000 )) -lt 60 ] || { echo "FAIL: B never learned the gateway"; exit 1; }
	sleep 0.2
done
echo "ok: machine B lists the LAN gateway $(( ($(date +%s%N) - start) / 1000000 )) ms after the join"

drive fleet machine-b | tee "$bhome/fleet.out"
agent=$(awk '/^AGENT / {print $2}' "$bhome/fleet.out")
b ls --ids | grep -qx "${agent%%.*}" || { echo "FAIL: dine ls on machine B lacks ${agent%%.*}"; exit 1; }
echo "ok: dine ls on machine B lists ${agent%%.*}"

gateway=$(a fleet | awk '/LAN gateway/ {print $1}')
a revoke "$gateway"
drive revoked machine-b
for _ in $(seq 300); do b fleet | grep -q "LAN gateway" || break; sleep 0.2; done
! b fleet | grep -q "LAN gateway" || { echo "FAIL: machine B still lists the gateway"; exit 1; }
echo "ok: machine B dropped the revoked gateway"
