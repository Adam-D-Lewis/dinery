#!/usr/bin/env bash
# store-lookup.sh against a stand-in gh: of the artifacts named like the
# base image store, it takes only one an e2e-fresh run on main of this
# repository kept, never a newer one from a fork's pull request or another
# workflow or branch.
set -euo pipefail
cd "$(dirname "$0")/../.."
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$t/bin" "$t/runs"
cat >"$t/bin/gh" <<'SH'
#!/bin/sh
[ "$1" = api ] || { echo "gh stand-in: unexpected $*" >&2; exit 2; }
case "$2" in
"repos/o/r/actions/artifacts?name=store-x&per_page=100") body=$(cat "$FAKE/artifacts") ;;
repos/o/r/actions/runs/*) body=$(cat "$FAKE/runs/${2##*/}") || exit 1 ;;
repos/o/r/compare/main...*) case ${2##*...} in 0000000000000000000000000000000000000bad) body='{"status":"diverged"}' ;; *) body='{"status":"behind"}' ;; esac ;;
*) echo "gh stand-in: unexpected $*" >&2; exit 2 ;;
esac
shift 2
if [ "$1" = --jq ]; then printf '%s' "$body" | jq -r "$2"; else printf '%s\n' "$body"; fi
SH
chmod +x "$t/bin/gh"
export PATH="$t/bin:$PATH" GITHUB_REPOSITORY=o/r FAKE=$t

art() { # run id, head repository id, branch, expired
	printf '{"name":"store-x","expired":%s,"workflow_run":{"id":%s,"repository_id":1,"head_repository_id":%s,"head_branch":"%s"}}' "$4" "$1" "$2" "$3"
}
run() { # id, path, event, branch, head repository[, head sha]
	printf '{"id":%s,"path":"%s","event":"%s","head_branch":"%s","head_repository":{"full_name":"%s"},"repository":{"full_name":"o/r"},"head_sha":"%s"}' \
		"$1" "$2" "$3" "$4" "$5" "${6:-1111111111111111111111111111111111111111}" >"$t/runs/$1"
}
E=.github/workflows/e2e-fresh.yml
# Newest first, as GitHub lists them: a fork PR's ci run, a pull request
# from this repository, a run of another workflow on main, a side branch's
# dispatch, an expired one, then the real one.
run 60 .github/workflows/ci.yml pull_request main mallory/r
run 50 .github/workflows/ci.yml pull_request side o/r
run 40 .github/workflows/ci.yml push main o/r
run 30 $E workflow_dispatch side o/r
run 20 $E schedule main o/r
run 10 $E schedule main o/r
printf '{"artifacts":[%s,%s,%s,%s,%s,%s]}' "$(art 60 2 main false)" "$(art 50 1 side false)" "$(art 40 1 main false)" \
	"$(art 30 1 side false)" "$(art 20 1 main true)" "$(art 10 1 main false)" >"$t/artifacts"

got=$(scripts/e2e-fresh/store-lookup.sh store-x) || fail "lookup failed"
[ "$got" = 10 ] || fail "took run '$got', not 10 (e2e-fresh on main)"
echo "ok: a newer fork, pull request, other workflow or side-branch artifact is passed over"

# A fork run that lies about its head repository id in the listing is
# still caught by the run itself.
run 70 $E schedule main mallory/r
printf '{"artifacts":[%s,%s]}' "$(art 70 1 main false)" "$(art 10 1 main false)" >"$t/artifacts"
got=$(scripts/e2e-fresh/store-lookup.sh store-x)
[ "$got" = 10 ] || fail "took run '$got' whose head repository is a fork"
echo "ok: the run's own head repository is checked"

printf '{"artifacts":[%s]}' "$(art 60 2 main false)" >"$t/artifacts"
got=$(scripts/e2e-fresh/store-lookup.sh store-x) || fail "lookup failed with nothing to take"
[ -z "$got" ] || fail "took $got with only a fork's artifact listed"
echo "ok: nothing when only untrusted runs keep one (the store is built instead)"

# A run dispatched on a tag named main, at a commit that is not main's.
run 80 $E workflow_dispatch main o/r 0000000000000000000000000000000000000bad
printf '{"artifacts":[%s,%s]}' "$(art 80 1 main false)" "$(art 10 1 main false)" >"$t/artifacts"
got=$(scripts/e2e-fresh/store-lookup.sh store-x)
[ "$got" = 10 ] || fail "took run '$got' of a commit off main"
echo "ok: a run of a commit off main is passed over, whatever its ref was called"
