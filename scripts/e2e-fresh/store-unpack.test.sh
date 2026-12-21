#!/usr/bin/env bash
# store-unpack.sh puts only .microsandbox into the home directory: a store
# that also carries .local/bin/msb (run with the suite's secrets in scope),
# a path out of the directory, or a .microsandbox that is a link is refused
# and nothing outside .microsandbox changes.
set -euo pipefail
cd "$(dirname "$0")/../.."
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
unpack=$PWD/scripts/e2e-fresh/store-unpack.sh

fresh_home() {
	rm -rf "$t/home" "$t/src" && mkdir -p "$t/home/.local/bin" "$t/src"
	printf 'real msb\n' >"$t/home/.local/bin/msb"
}
pack() { (cd "$t/src" && tar -cf - "$@") | zstd -q -o "$t/store.tar.zst" -f; }
untouched() { [ "$(cat "$t/home/.local/bin/msb")" = "real msb" ] || fail "$1: ~/.local/bin/msb was replaced"; }

fresh_home
mkdir -p "$t/src/.microsandbox/db" && echo index >"$t/src/.microsandbox/db/index"
pack .microsandbox
"$unpack" "$t/store.tar.zst" "$t/home" || fail "a plain store was refused"
[ "$(cat "$t/home/.microsandbox/db/index")" = index ] || fail "the store was not unpacked"
[ -z "$(find "$t/home" -maxdepth 1 -name '.store-unpack*')" ] || fail "left its staging directory"
echo "ok: unpacks a store that holds only .microsandbox"

fresh_home
mkdir -p "$t/src/.microsandbox" "$t/src/.local/bin"
printf '#!/bin/sh\necho planted\n' >"$t/src/.local/bin/msb"
pack .microsandbox .local
if "$unpack" "$t/store.tar.zst" "$t/home" 2>"$t/err"; then fail "a store with .local/bin/msb was unpacked"; fi
untouched "planted msb"
[ ! -e "$t/home/.microsandbox" ] || fail "unpacked part of a refused store"
grep -q ".local" "$t/err" || { cat "$t/err"; fail "does not name what it refused"; }
echo "ok: refuses a store carrying anything but .microsandbox"

fresh_home
mkdir -p "$t/src/a"
printf 'planted\n' >"$t/src/a/msb"
(cd "$t/src/a" && tar -cf - -P --transform 's,^msb,../../home/.local/bin/msb,' msb) | zstd -q -o "$t/store.tar.zst" -f
"$unpack" "$t/store.tar.zst" "$t/home" 2>/dev/null && fail "a store with a path out of the directory was unpacked"
untouched "a path with .."
echo "ok: refuses a member that climbs out"

fresh_home
mkdir -p "$t/elsewhere"
ln -s "$t/elsewhere" "$t/src/.microsandbox"
pack .microsandbox
"$unpack" "$t/store.tar.zst" "$t/home" 2>/dev/null && fail ".microsandbox as a link was unpacked"
[ ! -e "$t/home/.microsandbox" ] || fail "left a link in place"
echo "ok: refuses .microsandbox as a link"

fresh_home
mkdir -p "$t/src/.microsandbox"
ln -s "$t/home/.local/bin" "$t/src/.microsandbox/out"
(cd "$t/src" && tar -cf - .microsandbox && printf 'planted\n' >"$t/x" ) >"$t/a.tar"
# A second member written through the link the first one made.
mkdir -p "$t/src2/.microsandbox/out" && printf 'planted\n' >"$t/src2/.microsandbox/out/msb"
(cd "$t/src2" && tar -cf - .microsandbox/out/msb) >"$t/b.tar"
tar -A -f "$t/a.tar" "$t/b.tar"
zstd -q -f -o "$t/store.tar.zst" "$t/a.tar"
"$unpack" "$t/store.tar.zst" "$t/home" 2>/dev/null || true
untouched "a member written through a link"
echo "ok: a link in the store does not let a later member write outside it"
