#!/usr/bin/env bash
# End to end test of dine-net (docs/design/credential-proxy.md): a real
# gVisor container whose only way out is dine-net, in an unprivileged user
# namespace, against public echo services. Needs unshare (user namespaces
# allowed), ip, openssl, curl, python3 and runsc (DINE_RUNSC, else on PATH).
# Usage: scripts/e2e-dine-net.sh
set -euo pipefail
cd "$(dirname "$0")/.."
runsc=${DINE_RUNSC:-$(command -v runsc || true)}
[ -x "$runsc" ] || { echo "no runsc: set DINE_RUNSC" >&2; exit 2; }
(cd crates/dine-net && cargo build -q --locked --release)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 -I scripts/e2e-dine-net/harness.py "$PWD/crates/dine-net/target/release/dine-net" "$runsc" "$work"
