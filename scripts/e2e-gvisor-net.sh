#!/usr/bin/env bash
# A real gVisor sandbox made by dined's gVisor backend with dine-net as its
# network (DINE_GVISOR_CREDS=1, docs/design/credential-proxy.md), granted
# the GitHub token in E2E_GH_TOKEN (else GH_TOKEN): `gh api user` works
# inside, and the token is in no process's variables or memory and nowhere
# on the sandbox's disk (crates/dine/tests/gvisor_net_e2e.rs). The base is
# E2E_LOWER, a root filesystem with gh, curl, python3 and
# update-ca-certificates; by default a copy of this machine's /usr and /etc
# in memory. As root it runs as it is; otherwise in a user namespace
# (dine-net then runs as the caller, not nobody).
# Needs runsc (DINE_RUNSC, else on PATH), ip, mount and unshare.
set -euo pipefail
cd "$(dirname "$0")/.."
runsc=${DINE_RUNSC:-$(command -v runsc || true)}
[ -x "$runsc" ] || { echo "no runsc: set DINE_RUNSC" >&2; exit 2; }
token=${E2E_GH_TOKEN:-${GH_TOKEN:-}}
[ -n "$token" ] || { echo "no GitHub token: set E2E_GH_TOKEN" >&2; exit 2; }
(cd crates/dine-net && cargo build -q --locked --release)
bin=$(cargo test -q --no-run -p dine --test it --message-format=json 2>/dev/null |
	python3 -c 'import json,sys; [print(m["executable"]) for m in map(json.loads, sys.stdin) if m.get("profile",{}).get("test") and m.get("executable")]')
work=$(mktemp -d)
trap 'rm -rf "$work" 2>/dev/null || true' EXIT
export E2E_LOWER=${E2E_LOWER:-}
export DINE_GVISOR_CREDS=1 DINE_RUNSC="$runsc" DINE_GVISOR_DIR="$work/store" DINE_SANDBOX_UNITS=inline \
	DINE_NET="$PWD/crates/dine-net/target/release/dine-net" E2E_GH_TOKEN="$token"
run=("$bin" --ignored --exact gvisor_net_e2e::a_gvisor_sandbox_uses_its_github_token_without_holding_it --nocapture)
# The sandbox's disk is an overlayfs: its upper layer must not be one.
if [ "$(id -u)" = 0 ]; then
	[ -n "$E2E_LOWER" ] || { echo "as root, name the base's root filesystem: E2E_LOWER" >&2; exit 2; }
	"${run[@]}"
else
	# A user namespace: cgroups cannot be made, and nobody is not mapped.
	DINE_RUNSC_ARGS=--ignore-cgroups DINE_NET_USER=0:0 \
		unshare -rm sh -c "$(cat <<'SH'
set -e
mount -t tmpfs tmpfs /run && mkdir -p /run/netns "$DINE_GVISOR_DIR"
mount -t tmpfs tmpfs "$DINE_GVISOR_DIR"
if [ -z "$E2E_LOWER" ]; then
	E2E_LOWER=$DINE_GVISOR_DIR/lower && export E2E_LOWER
	mkdir -p "$E2E_LOWER"/home/dine "$E2E_LOWER"/root "$E2E_LOWER"/tmp "$E2E_LOWER"/var/tmp
	cp -a /usr /etc "$E2E_LOWER"/ 2>/dev/null || true
	for l in bin lib lib64 sbin; do [ -L /$l ] && ln -s "$(readlink /$l)" "$E2E_LOWER/$l"; done
fi
# In a user namespace `ip netns add` cannot step back into this namespace
# after making the new one; util-linux's unshare makes it from a child.
shim=$DINE_GVISOR_DIR/bin && mkdir -p "$shim"
real_ip=$(command -v ip)
cat > "$shim/ip" <<IP
#!/bin/sh
if [ "\$1 \$2" = "netns add" ]; then touch "/run/netns/\$3" && exec unshare --net="/run/netns/\$3" true; fi
exec "$real_ip" "\$@"
IP
chmod +x "$shim/ip" && PATH=$shim:$PATH && export PATH
exec "$@"
SH
)" sh "${run[@]}"
fi
