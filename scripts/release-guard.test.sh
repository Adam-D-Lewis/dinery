#!/usr/bin/env bash
# release-guard.sh against a stand-in gh: it passes only when the signing
# key is not a repository secret and the `release` environment lets only
# main deploy.
set -euo pipefail
cd "$(dirname "$0")/.."
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# Stand-in gh: FAKE_ENV is the environment's JSON (or 404), FAKE_POLICIES
# its deployment branch policies' JSON.
mkdir -p "$t/bin"
cat >"$t/bin/gh" <<'SH'
#!/bin/sh
[ "$1" = api ] || { echo "gh stand-in: unexpected $*" >&2; exit 2; }
case "$2" in
repos/o/r/environments/release)
	[ "$FAKE_ENV" = 404 ] && { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
	body=$FAKE_ENV ;;
repos/o/r/environments/release/deployment-branch-policies*) body=$FAKE_POLICIES ;;
repos/o/r/rulesets\?*) body=${FAKE_RULESETS-'[{"id":7,"target":"tag","enforcement":"active"}]'} ;;
repos/o/r/rulesets/7) body=${FAKE_RULESET-'{"conditions":{"ref_name":{"include":["refs/tags/v*"]}},"rules":[{"type":"deletion"},{"type":"update"},{"type":"creation"}]}'} ;;
*) echo "gh stand-in: unexpected $*" >&2; exit 2 ;;
esac
shift 2
if [ "$1" = --jq ]; then printf '%s' "$body" | jq -r "$2"; else printf '%s\n' "$body"; fi
SH
chmod +x "$t/bin/gh"
export PATH="$t/bin:$PATH" GITHUB_REPOSITORY=o/r

locked='{"protection_rules":[{"type":"required_reviewers"},{"type":"branch_policy"}],"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
main_only='{"total_count":1,"branch_policies":[{"name":"main","type":"branch"}]}'

run() { scripts/release-guard.sh >"$t/out" 2>&1; }

FAKE_ENV=$locked FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run || { cat "$t/out"; fail "a locked-down environment was refused"; }
echo "ok: passes with the key only in an environment main alone deploys to"

FAKE_ENV=$locked FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT=secret-key-text run && fail "passed with the key readable outside the environment"
grep -q "repository secret" "$t/out" || { cat "$t/out"; fail "does not say the key is a repository secret"; }
grep -q secret-key-text "$t/out" && fail "printed the key"
echo "ok: refuses while the key is a repository secret"

FAKE_ENV=404 FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with no release environment"
grep -q "no .release. environment" "$t/out" || { cat "$t/out"; fail "does not say the environment is missing"; }
echo "ok: refuses with no release environment"

open='{"protection_rules":[],"deployment_branch_policy":null}'
FAKE_ENV=$open FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with an environment any branch deploys to"
protected='{"protection_rules":[],"deployment_branch_policy":{"protected_branches":true,"custom_branch_policies":false}}'
FAKE_ENV=$protected FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with 'protected branches' (any protected branch, tags never checked)"
echo "ok: refuses an environment open to every branch or to protected branches"

for p in \
	'{"total_count":2,"branch_policies":[{"name":"main","type":"branch"},{"name":"v*","type":"tag"}]}' \
	'{"total_count":1,"branch_policies":[{"name":"*","type":"branch"}]}' \
	'{"total_count":1,"branch_policies":[{"name":"main","type":"tag"}]}' \
	'{"total_count":0,"branch_policies":[]}'; do
	FAKE_ENV=$locked FAKE_POLICIES=$p KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with policies $p"
	grep -q "only main" "$t/out" || { cat "$t/out"; fail "does not say only main may deploy"; }
done
echo "ok: refuses tags, wildcards or anything but the main branch"

no_reviewers='{"protection_rules":[{"type":"branch_policy"}],"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
FAKE_ENV=$no_reviewers FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run || { cat "$t/out"; fail "required reviewers are the owner's choice"; }
grep -q "no required reviewers" "$t/out" || fail "does not mention that no one approves a signing"
echo "ok: required reviewers are optional and mentioned when absent"

for r in '{"conditions":{"ref_name":{"include":["refs/tags/v*"]}},"rules":[{"type":"deletion"}]}' \
	'{"conditions":{"ref_name":{"include":["refs/tags/x*"]}},"rules":[{"type":"deletion"},{"type":"update"}]}'; do
	FAKE_RULESET=$r FAKE_ENV=$locked FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with tag ruleset $r"
	grep -q "tag ruleset" "$t/out" || { cat "$t/out"; fail "does not name the tag ruleset"; }
done
FAKE_RULESETS='[]' FAKE_ENV=$locked FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with no tag ruleset"
FAKE_RULESETS='[{"id":7,"target":"tag","enforcement":"evaluate"}]' FAKE_ENV=$locked FAKE_POLICIES=$main_only KEY_OUTSIDE_ENVIRONMENT= run && fail "passed with a ruleset only evaluated"
echo "ok: refuses unless an active tag ruleset keeps v* tags from moving or being deleted"
