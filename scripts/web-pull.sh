#!/usr/bin/env bash
# Keeps a separately hosted web app (nginx, Caddy, any static host) on the
# newest signed build, by pulling instead of being pushed to (docs/deploy.md).
# Run it from a timer every few minutes. It installs nothing unless the
# build's dine-update.json is signed by a key in release-key.pem, its
# serial is newer than the installed one, and the web tarball matches the
# signed checksum. deploy-receive.sh (next to this script) does the
# install: the app's files replace the web root's, config.json stays.
# Environment:
#   DINE_DEPLOY_WEB=<dir>        the web root (required)
#   DINE_PULL_REPO=owner/name    default aktech/dinery
#   DINE_PULL_CHANNEL=edge|stable  default edge
#   DINE_PULL_TOKEN_FILE=<file>  a GitHub token that reads the repository's
#                                releases (needed while it is private)
#   DINE_PULL_KEYS=<file>        trusted public keys, default release-key.pem
#                                next to this script
#   DINE_PULL_STATE=<file>       the installed build, default ~/.dine-web-build
#   DINE_PULL_FROM=<dir>         read the release files from here (tests)
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=${DINE_DEPLOY_WEB:?DINE_DEPLOY_WEB is the web root}
repo=${DINE_PULL_REPO:-aktech/dinery}
channel=${DINE_PULL_CHANNEL:-edge}
keys=${DINE_PULL_KEYS:-$here/release-key.pem}
state=${DINE_PULL_STATE:-$HOME/.dine-web-build}
[[ $channel =~ ^(edge|stable)$ ]] || { echo "web-pull: DINE_PULL_CHANNEL is edge or stable" >&2; exit 2; }
for tool in curl jq openssl sha256sum base64; do
	command -v "$tool" >/dev/null || { echo "web-pull: $tool is needed" >&2; exit 2; }
done
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The token goes to curl in a header file only this account reads, never on
# its command line, which every local user can read in /proc.
auth=()
if [ -n "${DINE_PULL_TOKEN_FILE:-}" ]; then
	(umask 077 && printf 'Authorization: Bearer %s\n' "$(tr -d '\r\n' <"$DINE_PULL_TOKEN_FILE")" >"$work/auth")
	auth=(-H "@$work/auth")
fi
api() { # path accept out
	curl -fsSL --proto '=https' --tlsv1.2 "${auth[@]}" -H "Accept: $2" -H "X-GitHub-Api-Version: 2022-11-28" -o "$3" "$1"
}
fetch() { # asset-name out
	if [ -n "${DINE_PULL_FROM:-}" ]; then
		cp "$DINE_PULL_FROM/$1" "$2"
		return
	fi
	if [ ! -f "$work/release.json" ]; then
		local which=tags/edge
		[ "$channel" = stable ] && which=latest
		api "https://api.github.com/repos/$repo/releases/$which" application/vnd.github+json "$work/release.json"
	fi
	local url
	url=$(jq -r --arg n "$1" '.assets[] | select(.name == $n) | .url' "$work/release.json")
	[ -n "$url" ] || { echo "web-pull: the $channel release has no $1" >&2; exit 1; }
	api "$url" application/octet-stream "$2"
}

fetch dine-update.json "$work/signed.json"
jq -j .manifest "$work/signed.json" >"$work/manifest"
jq -r .signature "$work/signed.json" | base64 -d >"$work/sig"
# Any one trusted key verifies.
ok=
csplit -s -z -f "$work/key." "$keys" '/-----BEGIN PUBLIC KEY-----/' '{*}' 2>/dev/null || true
for k in "$work"/key.*; do
	grep -q 'BEGIN PUBLIC KEY' "$k" || continue
	if openssl dgst -sha256 -verify "$k" -signature "$work/sig" "$work/manifest" >/dev/null 2>&1; then ok=1; fi
done
[ -n "$ok" ] || { echo "web-pull: dine-update.json is not signed by a key in $keys; nothing installed" >&2; exit 1; }

m() { jq -r "$1" "$work/manifest"; }
[ "$(m .format)" = 1 ] && [ "$(m .channel)" = "$channel" ] || { echo "web-pull: the manifest is not a format 1 $channel build" >&2; exit 1; }
commit=$(m .commit) serial=$(m .serial) name=$(m .web.name) sum=$(m .web.sha256)
[[ $commit =~ ^[0-9a-f]{40}$ && $serial =~ ^[0-9]+$ && $name =~ ^[0-9A-Za-z._-]+$ && $sum =~ ^[0-9a-f]{64}$ ]] ||
	{ echo "web-pull: the manifest names a bad build" >&2; exit 1; }
installed=0
[ -f "$state" ] && read -r installed _ <"$state"
if [ "$serial" -le "${installed:-0}" ]; then
	echo "web-pull: up to date (serial $installed; $channel has $serial)"
	exit 0
fi

fetch "$name" "$work/web.tar.gz"
[ "$(sha256sum "$work/web.tar.gz" | cut -d' ' -f1)" = "$sum" ] || { echo "web-pull: $name does not match the signed checksum; nothing installed" >&2; exit 1; }
SSH_ORIGINAL_COMMAND="web $commit $sum" DINE_DEPLOY_WEB=$root "$here/deploy-receive.sh" <"$work/web.tar.gz"
echo "$serial $commit" >"$state"
echo "web-pull: installed $commit (serial $serial)"
