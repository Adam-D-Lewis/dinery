#!/usr/bin/env bash
# Builds dine and the static dine-guest binary it copies into sandboxes.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
# The build's identity for self-update (update::this_build). CI sets it;
# a build from a full checkout takes it from git (the serial is main's
# commit count, as in CI), so self-update can tell a release older than it.
# A shallow checkout cannot count, so its build has no serial and
# self-update leaves it alone.
if [ -z "${DINE_BUILD_COMMIT:-}" ] && [ "$(git rev-parse --is-shallow-repository 2>/dev/null)" = false ]; then
	DINE_BUILD_COMMIT=$(git rev-parse HEAD)
	DINE_BUILD_SERIAL=$(git rev-list --count HEAD)
	export DINE_BUILD_COMMIT DINE_BUILD_SERIAL
fi
cargo build --locked --release -p dine
cargo build --locked --release --target x86_64-unknown-linux-musl -p dine-guest
cp target/x86_64-unknown-linux-musl/release/dine-guest target/release/dine-guest
echo "built target/release/dine and target/release/dine-guest"
