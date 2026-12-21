#!/usr/bin/env bash
# Runs an older build on a control plane's data after this build used it,
# then this build again (crates/dine/tests/device_use.rs,
# device_use_leaves_an_existing_control_planes_database_as_it_was): the
# database's rows, their tags and the state version stay as they were,
# and what this build keeps beside the database survives the older one.
#
# REV (default: the commit before HEAD) is built from a temporary git
# worktree into target/previous (a target directory of its own: two
# checkouts sharing one confuse cargo's freshness checks); its `dine` is
# kept as target/previous-dine.
#
#   scripts/downgrade-check.sh [REV]
set -euo pipefail
cd "$(dirname "$0")/.."
rev=${1:-HEAD~1}
root=$PWD
target=${CARGO_TARGET_DIR:-$root/target}
tree=$(mktemp -d)
trap 'git -C "$root" worktree remove --force "$tree" >/dev/null 2>&1 || true' EXIT
git worktree add --detach "$tree" "$rev" >/dev/null
echo "building dine at $(git rev-parse --short "$rev")"
(cd "$tree" && CARGO_TARGET_DIR=$target/previous cargo build --locked -p dine --bin dine)
cp "$target/previous/debug/dine" "$target/previous-dine"
echo "running this build, then $(git rev-parse --short "$rev"), then this build"
DINE_TEST_PREVIOUS_BIN=$target/previous-dine cargo test --locked -p dine --test it \
  device_use::device_use_leaves_an_existing_control_planes_database_as_it_was -- --exact --nocapture
