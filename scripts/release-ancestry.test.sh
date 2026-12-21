#!/usr/bin/env bash
# release-ancestry.sh signs nothing that is not on main: a tag on a side
# branch is refused, a tag on main's history passes and prints its commit.
set -euo pipefail
cd "$(dirname "$0")/.."
here=$PWD
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

git init -q -b main "$t/repo"
cd "$t/repo"
git config user.name alice
git config user.email alice@example.com
git commit -q --allow-empty -m one
git commit -q --allow-empty -m two
git tag v1.0.0
good=$(git rev-parse HEAD)
git switch -q -c side
git commit -q --allow-empty -m backdoor
git commit -q --allow-empty -m longer
git tag v9.9.9
git switch -q main
git commit -q --allow-empty -m three

out=$("$here/scripts/release-ancestry.sh" v1.0.0 main) || fail "a tag on main was refused"
[ "$out" = "$good" ] || fail "printed $out, not the tag's commit $good"
echo "ok: a tag on main passes and names its commit"

if "$here/scripts/release-ancestry.sh" v9.9.9 main >"$t/out" 2>&1; then fail "a tag on a side branch passed"; fi
grep -q "not on main" "$t/out" || { cat "$t/out"; fail "the refusal does not say why"; }
echo "ok: a tag on a side branch is refused"

if "$here/scripts/release-ancestry.sh" 'v1;rm -rf /' main >/dev/null 2>&1; then fail "a malformed tag name passed"; fi
if "$here/scripts/release-ancestry.sh" v4.0.0 main >/dev/null 2>&1; then fail "a missing tag passed"; fi
echo "ok: malformed and missing tags are refused"
