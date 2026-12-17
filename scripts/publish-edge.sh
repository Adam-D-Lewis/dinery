#!/usr/bin/env bash
# Publishes one build of main to the `edge` release, which self-update
# reads (docs/deploy.md). Run by CI's publish job:
#   publish-edge.sh <stage dir> <commit> <serial>
# <stage dir> holds release/dine, release/dine-guest, release/dine-net and dist/ (the web
# app). Uploads dine-<commit>-x86_64-linux.tar.gz and
# dine-web-<commit>.tar.gz first and the signed dine-update.json that names
# them last, so a machine never reads a description of files not there
# yet. Keeps the newest three builds' files.
set -euo pipefail

[ $# = 3 ] || { echo "usage: publish-edge.sh <stage dir> <commit> <serial>" >&2; exit 2; }
stage=$1 commit=$2 serial=$3
here=$(cd "$(dirname "$0")" && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/../Cargo.toml" | head -1)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

bins=$out/dine-$commit-x86_64-linux.tar.gz
web=$out/dine-web-$commit.tar.gz
# dine-net: gVisor machines' network (docs/design/credential-proxy.md).
files=(dine dine-guest)
[ -f "$stage/release/dine-net" ] && files+=(dine-net)
(cd "$stage/release" && chmod 755 "${files[@]}")
tar -C "$stage/release" -czf "$bins" --owner=0 --group=0 --mtime=@0 "${files[@]}"
tar -C "$stage/dist" -czf "$web" --owner=0 --group=0 --mtime=@0 .
"$here/release-manifest.sh" edge "$commit" "$serial" "$version" "$bins" "$web" >"$out/dine-update.json"

if ! gh release view edge >/dev/null 2>&1; then
	gh release create edge --prerelease --target "$commit" --title "edge" \
		--notes "The newest build of main that passed CI, signed for self-update (docs/deploy.md). Moves with every push."
fi
gh release upload edge "$bins" "$web" --clobber
gh release upload edge "$out/dine-update.json" --clobber
gh api -X PATCH "repos/$GITHUB_REPOSITORY/git/refs/tags/edge" -f sha="$commit" -F force=true >/dev/null
echo "published $commit (serial $serial) to edge"

# The newest three builds' files stay, for machines mid-download.
gh release view edge --json assets --jq '.assets | sort_by(.createdAt) | reverse | .[].name' |
	sed -n 's/^dine-\(web-\)\{0,1\}\([0-9a-f]\{40\}\).*/\2/p' | awk '!seen[$0]++' | tail -n +4 |
	while read -r old; do
		for f in "dine-$old-x86_64-linux.tar.gz" "dine-web-$old.tar.gz"; do
			gh release delete-asset edge "$f" --yes 2>/dev/null || true
		done
	done
