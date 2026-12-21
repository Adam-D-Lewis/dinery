#!/usr/bin/env bash
# Prints the commit of release tag TAG if it is in the history of MAIN
# (default origin/main), and fails otherwise. release-sign.yml signs only
# such tags, so a tag pushed on a side branch never gets a signed build or
# a serial ahead of main (docs/deploy.md, "The signing key").
#   release-ancestry.sh <tag> [<main ref>]
set -euo pipefail
[ $# -ge 1 ] && [ $# -le 2 ] || { echo "usage: release-ancestry.sh <tag> [<main ref>]" >&2; exit 2; }
tag=$1 main=${2:-origin/main}
[[ $tag =~ ^v[0-9][0-9A-Za-z.+-]{0,39}$ ]] || { echo "release-ancestry: $tag is not a release tag name" >&2; exit 2; }
commit=$(git rev-parse --verify -q "refs/tags/$tag^{commit}") || { echo "release-ancestry: no tag $tag" >&2; exit 1; }
git rev-parse --verify -q "$main^{commit}" >/dev/null || { echo "release-ancestry: no $main" >&2; exit 1; }
if ! git merge-base --is-ancestor "$commit" "$main"; then
	echo "release-ancestry: $tag ($commit) is not on main: refusing to sign it" >&2
	exit 1
fi
echo "$commit"
