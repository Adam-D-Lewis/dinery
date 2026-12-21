#!/usr/bin/env bash
# Passes only when the release signing key (DINE_RELEASE_SIGNING_KEY) is
# out of reach of every workflow but those running main's own code
# (docs/deploy.md, "The signing key"):
#   - the key is a secret of the `release` environment, not of the
#     repository: run this in a job with no `environment:` and
#     KEY_OUTSIDE_ENVIRONMENT=${{ secrets.DINE_RELEASE_SIGNING_KEY }}, which
#     must come out empty;
#   - the `release` environment lets only the branch main deploy (custom
#     deployment branch policies, exactly one: the branch `main`);
#   - release tags (v*) can never be moved or deleted (a tag ruleset).
# Prints why when it fails; never prints the key. Needs gh (GH_TOKEN with
# actions: read) and GITHUB_REPOSITORY.
set -euo pipefail
repo=${GITHUB_REPOSITORY:?release-guard: GITHUB_REPOSITORY is not set}
bad=0
say() { echo "release-guard: $*" >&2; }

if [ -n "${KEY_OUTSIDE_ENVIRONMENT:-}" ]; then
	say "DINE_RELEASE_SIGNING_KEY is a repository secret, so a workflow on any branch can read it. Make a new key with scripts/release-key.sh (it stores it in the release environment), then delete the repository secret."
	bad=1
fi

if ! env=$(gh api "repos/$repo/environments/release" 2>&1); then
	case $env in
	*"HTTP 404"*) say "there is no 'release' environment: run scripts/release-key.sh as a repository admin" ;;
	*) say "cannot read the release environment: $env" ;;
	esac
	exit 1
fi
custom=$(printf '%s' "$env" | jq -r '.deployment_branch_policy.custom_branch_policies // false')
protected=$(printf '%s' "$env" | jq -r '.deployment_branch_policy.protected_branches // false')
policies=$(gh api "repos/$repo/environments/release/deployment-branch-policies?per_page=100" --jq '[.branch_policies[] | "\(.type // "branch"):\(.name)"] | sort | join(",")' 2>&1) || policies="unreadable: $policies"
if [ "$custom" != true ] || [ "$protected" != false ] || [ "$policies" != "branch:main" ]; then
	say "the release environment must let only main deploy (Deployment branches and tags: Selected, one rule: branch main); it has custom=$custom protected=$protected rules=[$policies]"
	bad=1
fi
# A release tag can never be moved or deleted (an active tag ruleset on
# refs/tags/v* with the deletion and update rules): a tag pushed on a side
# branch, deleted and pushed again on main, would otherwise reach the signer
# after its own workflow code ran under the same name.
tag_rules=
for id in $(gh api "repos/$repo/rulesets?per_page=100" --jq '.[] | select(.target == "tag" and .enforcement == "active") | .id' 2>/dev/null); do
	[[ $id =~ ^[0-9]+$ ]] || continue
	if gh api "repos/$repo/rulesets/$id" --jq '(.conditions.ref_name.include // []) as $inc | ([.rules[].type] | index("deletion") and index("update")) and ($inc | index("refs/tags/v*") or index("~ALL"))' 2>/dev/null | grep -qx true; then
		tag_rules=1
	fi
done
if [ -z "$tag_rules" ]; then
	say "no active tag ruleset keeps refs/tags/v* from being moved or deleted (Settings, Rules, Rulesets: target tags, include refs/tags/v*, restrict updates and deletions)"
	bad=1
fi
if ! printf '%s' "$env" | jq -e '.protection_rules[]? | select(.type == "required_reviewers")' >/dev/null; then
	echo "release-guard: the release environment has no required reviewers: a push to main is signed and installed with no one approving it" >&2
fi
exit "$bad"
