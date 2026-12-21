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
# Rotating: run it again. Keep the old public key in release-key.pem until
# every machine runs a build that trusts the new one, then remove it.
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

pub=$(mktemp)
trap 'rm -f "$pub"' EXIT
# ec_param_enc:named_curve: macOS's LibreSSL otherwise writes the curve's parameters out in full,
# which dine's key parser (the p256 crate) rejects, and every build would trust no key.
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -pkeyopt ec_param_enc:named_curve 2>/dev/null |
	tee >(openssl pkey -pubout >"$pub") |
	gh secret set DINE_RELEASE_SIGNING_KEY --env release --repo "$repo"
# Wait for the public half from the process substitution.
for _ in $(seq 50); do grep -q 'END PUBLIC KEY' "$pub" && break; sleep 0.1; done
grep -q 'END PUBLIC KEY' "$pub" || { echo "release-key: no public key was made" >&2; exit 1; }
openssl pkey -pubin -in "$pub" -text -noout 2>/dev/null | grep -q 'ASN1 OID: prime256v1' ||
	{ echo "release-key: the key does not name its curve (P-256); dine could not read it" >&2; exit 1; }
if gh secret list --repo "$repo" --json name --jq '.[].name' | grep -qx DINE_RELEASE_SIGNING_KEY; then
	gh secret delete DINE_RELEASE_SIGNING_KEY --repo "$repo"
fi
GITHUB_REPOSITORY=$repo scripts/release-guard.sh
cat "$pub" >>crates/dine/release-key.pem
git add crates/dine/release-key.pem
git commit -q -m "feat: builds trust the release signing key for self-update"
git pull -q --rebase
git push -q
echo "DINE_RELEASE_SIGNING_KEY is set in $repo's release environment and its public key is pushed:"
cat "$pub"
