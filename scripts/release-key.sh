#!/usr/bin/env bash
# Makes the release signing key for self-update (docs/deploy.md, "The
# signing key"), once, or to rotate it. Needs gh signed in with admin rights
# on the repository.
#   scripts/release-key.sh
#
# 1. The `release` environment is created, or set, so that only the branch
#    main may deploy to it: workflow code on any other branch, a pull
#    request or a tag never reads its secrets.
# 2. The private key goes straight into that environment's
#    DINE_RELEASE_SIGNING_KEY secret through a pipe: it is never written to
#    disk or printed. A repository-level DINE_RELEASE_SIGNING_KEY (any
#    workflow on any branch can read one) is deleted.
# 3. A tag ruleset "release tags": only admins create v* tags, and none is
#    ever moved or deleted.
# 4. The public key is added to crates/dine/release-key.pem, committed and
#    pushed, so the next build trusts it.
# Rotating: run it again. The new public key is pushed first and published
# signed by the current key; the script waits for that, asks you to confirm
# every machine runs it, and only then stores the new key. Keep the old
# public key in release-key.pem until no machine needs it, then remove it.
set -euo pipefail

cd "$(dirname "$0")/.."
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)

printf '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}' |
	gh api -X PUT "repos/$repo/environments/release" --input - >/dev/null
for p in $(gh api "repos/$repo/environments/release/deployment-branch-policies?per_page=100" --jq '.branch_policies[] | select(.name != "main" or (.type // "branch") != "branch") | .id'); do
	gh api -X DELETE "repos/$repo/environments/release/deployment-branch-policies/$p" >/dev/null
done
gh api "repos/$repo/environments/release/deployment-branch-policies?per_page=100" --jq '.branch_policies[].name' | grep -qx main ||
	gh api -X POST "repos/$repo/environments/release/deployment-branch-policies" -f name=main -f type=branch >/dev/null

# Release tags: only admins create them, and nobody moves or deletes one.
if ! gh api "repos/$repo/rulesets?per_page=100" --jq '.[] | select(.target == "tag") | .name' | grep -qx 'release tags'; then
	printf '%s' '{"name":"release tags","target":"tag","enforcement":"active",
		"conditions":{"ref_name":{"include":["refs/tags/v*"],"exclude":[]}},
		"bypass_actors":[{"actor_id":5,"actor_type":"RepositoryRole","bypass_mode":"always"}],
		"rules":[{"type":"creation"},{"type":"deletion"},{"type":"update"},{"type":"non_fast_forward"}]}' |
		gh api -X POST "repos/$repo/rulesets" --input - >/dev/null
fi

# Whether the environment holds a key already: then this is a rotation.
# A lookup that fails stops the script: taken for "no key yet", it would
# store the new key at once, before any build trusts it.
names=$(gh secret list --env release --repo "$repo" --json name --jq '.[].name') ||
	{ echo "release-key: cannot list the release environment's secrets" >&2; exit 1; }
rotating=
if printf '%s\n' "$names" | grep -qx DINE_RELEASE_SIGNING_KEY; then
	rotating=1
fi

# The private key is kept in this shell's memory only, never on disk or in
# an argument. ec_param_enc:named_curve: macOS's LibreSSL otherwise writes the
# curve's parameters out in full, which dine's key parser (the p256 crate)
# rejects, and every build would trust no key.
key=$(openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -pkeyopt ec_param_enc:named_curve 2>/dev/null)
pub=$(printf '%s\n' "$key" | openssl pkey -pubout)
case $pub in *'END PUBLIC KEY'*) ;; *) echo "release-key: no public key was made" >&2; exit 1 ;; esac
printf '%s\n' "$pub" | openssl pkey -pubin -text -noout 2>/dev/null | grep -q 'ASN1 OID: prime256v1' ||
	{ echo "release-key: the key does not name its curve (P-256); dine could not read it" >&2; exit 1; }

store_key() { printf '%s\n' "$key" | gh secret set DINE_RELEASE_SIGNING_KEY --env release --repo "$repo"; }
push_public_key() {
	printf '%s\n' "$pub" >>crates/dine/release-key.pem
	git add crates/dine/release-key.pem
	git commit -q -m "feat: builds trust the release signing key for self-update"
	git pull -q --rebase
	git push -q
}
# The commit of the newest build the edge release holds, empty if none.
edge_commit() {
	local c
	c=$(gh release download edge -R "$repo" -p dine-update.json -O - 2>/dev/null |
		jq -r '.manifest | fromjson | .commit' 2>/dev/null) || c=
	case $c in *[!0-9a-f]* | '') c= ;; esac
	echo "$c"
}
# Whether edge holds a build that contains commit $1.
edge_has() {
	local c
	c=$(edge_commit)
	[ -n "$c" ] || return 1
	git fetch -q origin main || return 1
	git merge-base --is-ancestor "$1" "$c" 2>/dev/null
}

if [ -n "$rotating" ]; then
	# A machine installs only a build signed by a key it trusts, and the edge
	# release holds only the newest build. So the build that first trusts the
	# new key is signed by the current one and reaches every machine before
	# the new key signs anything; switching first would leave the fleet on
	# its last build for good.
	# Only main is published: from any other branch the wait below could
	# never end, or end on a build that does not hold the key.
	[ "$(git rev-parse --abbrev-ref HEAD)" = main ] ||
		{ echo "release-key: run this on main" >&2; exit 1; }
	push_public_key
	key_commit=$(git rev-parse HEAD)
	serial=$(git rev-list --count HEAD)
	echo "Pushed the new public key ($key_commit, serial $serial). Waiting for CI to publish a build holding it as edge, signed by the current key..."
	until edge_has "$key_commit"; do sleep 30; done
	echo "Edge now holds $(edge_commit), which trusts the new key. Before signing switches to it, every machine must run serial $serial or later"
	echo "(dine update --status on the control plane lists each machine's build). A machine that does not yet would never update again."
	echo "A machine on the stable channel gets it only from a release: tag one from main first (docs/deploy.md) and wait for it."
	printf 'Type yes once every machine does: '
	read -r answer
	if [ "$answer" != yes ]; then
		echo "Not switched: the current key still signs, and the new key (trusted, but held by no one now) signs nothing. Run this again to rotate." >&2
		exit 1
	fi
	store_key
	GITHUB_REPOSITORY=$repo scripts/release-guard.sh
	echo "DINE_RELEASE_SIGNING_KEY in $repo's release environment is now the new key. Remove the old public key from crates/dine/release-key.pem once no machine needs it."
	exit 0
fi

# The first key in the environment. A key that was a repository secret
# cannot be read back to move, so machines that trust only it need the new
# public key once (docs/deploy.md, "On each machine, one last time").
store_key
if gh secret list --repo "$repo" --json name --jq '.[].name' | grep -qx DINE_RELEASE_SIGNING_KEY; then
	gh secret delete DINE_RELEASE_SIGNING_KEY --repo "$repo"
fi
GITHUB_REPOSITORY=$repo scripts/release-guard.sh
push_public_key
echo "DINE_RELEASE_SIGNING_KEY is set in $repo's release environment and its public key is pushed:"
printf '%s\n' "$pub"
