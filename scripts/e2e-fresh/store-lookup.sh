#!/usr/bin/env bash
# Prints the id of the newest run that kept artifact NAME (the base image
# store, e2e-fresh.yml's base job) and that is e2e-fresh.yml itself, run on
# main of this repository by its schedule or by hand; prints nothing when
# there is none, and the store is then built. Any GitHub user's fork pull
# request can upload an artifact by the same name from its own workflow
# code, so the name alone proves nothing, and whatever is taken here is
# unpacked into $HOME and saved in main's cache.
#   GITHUB_REPOSITORY=o/r store-lookup.sh NAME      (needs gh, actions: read)
set -euo pipefail
name=${1:?usage: store-lookup.sh NAME}
repo=${GITHUB_REPOSITORY:?store-lookup: GITHUB_REPOSITORY is not set}
want=$(printf '.github/workflows/e2e-fresh.yml\tmain\t%s\t%s' "$repo" "$repo")

while read -r run; do
	[[ $run =~ ^[0-9]+$ ]] || continue
	got=$(gh api "repos/$repo/actions/runs/$run" --jq '[.path, .head_branch, .head_repository.full_name, .repository.full_name, .event] | @tsv') || continue
	event=${got##*$'\t'}
	if [ "${got%$'\t'*}" = "$want" ] && { [ "$event" = schedule ] || [ "$event" = workflow_dispatch ]; }; then
		echo "$run"
		exit 0
	fi
done < <(gh api "repos/$repo/actions/artifacts?name=$name&per_page=100" \
	--jq '.artifacts[] | select(.expired | not) | select(.workflow_run.head_branch == "main" and .workflow_run.head_repository_id == .workflow_run.repository_id) | .workflow_run.id')
