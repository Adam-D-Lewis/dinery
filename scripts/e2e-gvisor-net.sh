#!/usr/bin/env bash
# Real gVisor sandboxes made by dined's gVisor backend with dine-net as
# their network (DINE_GVISOR_CREDS=1, docs/design/credential-proxy.md),
# crates/dine/tests/gvisor_net_e2e.rs:
#
# - Offline, always: in network namespaces of their own, a stand-in host
#   (with a server on its own addresses) and a stand-in public server. The
#   sandbox reaches the public server and no address of the host.
# - Online, as root only (dine-net needs the real uplink): granted the
#   GitHub token in E2E_GH_TOKEN (else GH_TOKEN), `gh api user` works
#   inside, and the token is in no process's variables or memory and
#   nowhere on the sandbox's disk.
#
# The base is E2E_LOWER, a root filesystem with gh, curl, python3 and
# update-ca-certificates; by default a copy of this machine's /usr and /etc
# in memory. Without root it runs in a user namespace (dine-net then runs
# as the caller, not nobody). Needs runsc (DINE_RUNSC, else on PATH), ip,
# iptables, mount, unshare and nsenter.
set -euo pipefail
cd "$(dirname "$0")/.."
runsc=${DINE_RUNSC:-$(command -v runsc || true)}
[ -x "$runsc" ] || { echo "no runsc: set DINE_RUNSC" >&2; exit 2; }
(cd crates/dine-net && cargo build -q --locked --release)
bin=$(cargo test -q --no-run -p dine --test it --message-format=json 2>/dev/null |
	python3 -c 'import json,sys; [print(m["executable"]) for m in map(json.loads, sys.stdin) if m.get("profile",{}).get("test") and m.get("executable")]')
work=$(mktemp -d)
trap 'rm -rf "$work" 2>/dev/null || true' EXIT
export DINE_GVISOR_CREDS=1 DINE_RUNSC="$runsc" DINE_GVISOR_DIR="$work/store" DINE_SANDBOX_UNITS=inline \
	DINE_NET="$PWD/crates/dine-net/target/release/dine-net" E2E_LOWER=${E2E_LOWER:-} E2E_BIN="$bin"
root=$([ "$(id -u)" = 0 ] && echo yes || echo no)
if [ $root = no ]; then
	# A user namespace: cgroups cannot be made, and nobody is not mapped.
	export DINE_RUNSC_ARGS=--ignore-cgroups DINE_NET_USER=0:0
fi

# Run inside new mount and network namespaces: /run and the store in
# memory (the sandbox's disk is an overlayfs, whose upper layer must not be
# one), and the base copied when none is named.
inside=$(cat <<'SH'
set -eu
mount -t tmpfs tmpfs /run && mkdir -p /run/netns "$DINE_GVISOR_DIR"
mount -t tmpfs tmpfs "$DINE_GVISOR_DIR"
if [ -z "$E2E_LOWER" ]; then
	E2E_LOWER=$DINE_GVISOR_DIR/lower && export E2E_LOWER
	mkdir -p "$E2E_LOWER"/home/dine "$E2E_LOWER"/root "$E2E_LOWER"/tmp "$E2E_LOWER"/var/tmp
	cp -a /usr /etc "$E2E_LOWER"/ 2>/dev/null || true
	for l in bin lib lib64 sbin; do [ -L /$l ] && ln -s "$(readlink /$l)" "$E2E_LOWER/$l"; done
fi
# The stand-in host: this namespace, 8.8.4.4 on a link of its own and a
# server on every address. The stand-in public server, 9.9.9.9, in a
# namespace of its own behind it.
ip link set lo up
ip link add uplink0 type dummy && ip addr add 8.8.4.4/32 dev uplink0 && ip link set uplink0 up
ip netns add srv
ip link add srv0 type veth peer name eth0 netns srv
ip addr add 9.9.9.10/30 dev srv0 && ip link set srv0 up
ip -n srv addr add 9.9.9.9/30 dev eth0 && ip -n srv link set eth0 up && ip -n srv link set lo up
ip -n srv route add default via 9.9.9.10
nsenter --net=/run/netns/srv python3 -I -m http.server 80 --bind 9.9.9.9 >/dev/null 2>&1 &
public=$!
python3 -I -m http.server 8080 --bind 0.0.0.0 >/dev/null 2>&1 &
own=$!
trap 'kill "$public" "$own" 2>/dev/null || true' EXIT
# Both answer from here (once up), so a refusal from the sandbox is the
# firewall's.
for url in http://9.9.9.9/ http://8.8.4.4:8080/; do
	n=0
	until [ "$(curl -s -o /dev/null -w '%{http_code}' "$url")" = 200 ]; do
		n=$((n + 1)) && [ $n -lt 50 ] || { echo "$url does not answer from the host" >&2; exit 1; }
		sleep 0.2
	done
done
# 198.18.0.1: the host's end of the first sandbox link, the one it gets.
E2E_PUBLIC=9.9.9.9 E2E_HOST_ADDRS=8.8.4.4,9.9.9.10,198.18.0.1 E2E_HOST_PORT=8080 \
	"$E2E_BIN" --ignored --exact gvisor_net_e2e::a_gvisor_sandbox_reaches_the_public_but_never_the_host --nocapture
SH
)
if [ $root = yes ]; then
	unshare -mn sh -c "$inside"
	token=${E2E_GH_TOKEN:-${GH_TOKEN:-}}
	[ -n "$token" ] || { echo "no GitHub token for the online test: set E2E_GH_TOKEN" >&2; exit 2; }
	[ -n "$E2E_LOWER" ] || { echo "as root, name the base's root filesystem: E2E_LOWER" >&2; exit 2; }
	E2E_GH_TOKEN="$token" "$bin" --ignored --exact \
		gvisor_net_e2e::a_gvisor_sandbox_uses_its_github_token_without_holding_it --nocapture
else
	unshare -rmn sh -c "$inside"
	echo "the online test (a real GitHub token through dine-net) needs root: skipped" >&2
fi
