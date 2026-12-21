#!/usr/bin/env bash
# The tests that go through the real iroh-relay dine pins
# (crates/dine/tests/e2e_relay.rs, relay_live.rs): each test starts its own
# relays in dev mode on loopback (tests/common/relay.rs). They run in every
# CI run too; this runs them alone.
set -euo pipefail
cd "$(dirname "$0")/.."
# DINE_IT: dine's `it` test binary already built, unpacked in this checkout
# with target/debug/dine (scripts/ci/test-pack.sh); else cargo builds both.
if [ -n "${DINE_IT:-}" ]; then
	cd crates/dine && "$DINE_IT" e2e_relay:: relay_live:: "$@"
else
	cargo test -p dine --test it -- e2e_relay:: relay_live:: "$@"
fi
