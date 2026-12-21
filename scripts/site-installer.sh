#!/usr/bin/env bash
# Puts the newest release's install.sh into the website at DEST/install.sh,
# so `curl -fsSL https://dinery.aktech.app/install.sh | sh` installs the
# newest release. The release's tag must be on main, and the file is checked
# against its SHA256SUMS; a missing or mismatched line fails. With no
# release it fails too: the landing page's install command would otherwise
# be a 404. Needs gh signed in (GH_TOKEN).
#
#   scripts/site-installer.sh DEST      (DINE_INSTALLER_REPO, default aktech/dinery)
set -euo pipefail
dest=${1:?usage: scripts/site-installer.sh DEST}
repo=${DINE_INSTALLER_REPO:-aktech/dinery}

t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
if ! tag=$(gh api "repos/$repo/releases/latest" --jq .tag_name 2>"$t/err"); then
	err=$(cat "$t/err")
	case $err in
	*"HTTP 404"*)
		echo "::error::$repo has no release yet (or this token cannot see it): the landing page's install command would be a 404. Publish a release (a v* tag, docs/deploy.md) first."
		exit 1
		;;
	*) echo "site-installer: cannot read the newest release of $repo: $err" >&2; exit 1 ;;
	esac
fi

# Only a release of main: anyone who can push a tag can make a release, but
# only a tag on main's history is served (docs/deploy.md, "The signing key").
status=$(gh api "repos/$repo/compare/main...$tag" --jq .status)
case $status in
identical | behind) ;;
*) echo "site-installer: $repo $tag is not on main (compare: $status): not serving its installer" >&2; exit 1 ;;
esac

gh release download "$tag" -R "$repo" -p install.sh -p SHA256SUMS -D "$t"
line=$(grep -E '^[0-9a-f]{64}  install\.sh$' "$t/SHA256SUMS" || true)
[ -n "$line" ] || { echo "site-installer: $repo $tag: SHA256SUMS has no install.sh line" >&2; exit 1; }
(cd "$t" && printf '%s\n' "$line" | sha256sum -c -) || { echo "site-installer: $repo $tag: install.sh does not match SHA256SUMS" >&2; exit 1; }
cp "$t/install.sh" "$dest/install.sh"
echo "published install.sh of $repo $tag"
