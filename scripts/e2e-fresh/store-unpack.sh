#!/usr/bin/env bash
# Unpacks the base image store (msb's ~/.microsandbox, packed by
# e2e-fresh.yml's base job) into HOME, and nothing else. It is unpacked
# into an empty directory first and moved into place only when that holds
# exactly a .microsandbox directory, so a store carrying, say,
# .local/bin/msb (which the suite runs with its secrets in scope), a member
# that climbs out with .., or a .microsandbox that is a link changes
# nothing outside .microsandbox.
#   store-unpack.sh <store.tar.zst> [HOME]
set -euo pipefail
store=${1:?usage: store-unpack.sh <store.tar.zst> [HOME]}
dest=${2:-$HOME}
[ ! -e "$dest/.microsandbox" ] && [ ! -L "$dest/.microsandbox" ] ||
	{ echo "store-unpack: $dest/.microsandbox is already there" >&2; exit 1; }
# Beside the destination, so the move is a rename and keeps the holes.
stage=$(mktemp -d "$dest/.store-unpack.XXXXXX")
trap 'rm -rf "$stage"' EXIT
# GNU tar refuses members with .. and strips a leading /; every link the
# store makes resolves inside the empty stage.
zstd -dc "$store" | tar -xf - -C "$stage" --no-same-owner
extra=$(cd "$stage" && find . -mindepth 1 -maxdepth 1 ! -name .microsandbox -printf '%P\n')
[ -z "$extra" ] || { echo "store-unpack: the store holds more than .microsandbox: $(echo $extra)" >&2; exit 1; }
[ -d "$stage/.microsandbox" ] && [ ! -L "$stage/.microsandbox" ] ||
	{ echo "store-unpack: the store's .microsandbox is not a directory" >&2; exit 1; }
mv "$stage/.microsandbox" "$dest/.microsandbox"
