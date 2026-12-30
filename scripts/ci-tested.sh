#!/usr/bin/env bash
# Whether a commit of main has been tested before it came there. For .github/workflows: what has
# passed need not run again. Needs GITHUB_REPOSITORY, GH_TOKEN and the commits before this one.
#
#   scripts/ci-tested.sh tree               has Checks passed on a pull request with exactly these files?
#   scripts/ci-tested.sh before WORKFLOW    has WORKFLOW passed on a commit of main before this one, from
#                                           which only documents differ?
#
# 0: yes, and which. Anything else: no, or GitHub does not say, and then all of it runs.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
api="repos/${GITHUB_REPOSITORY:?}/actions"

case "${1:-}" in
    tree)
        # A run on a pull request that ran every test leaves an artifact with the name of its tree,
        # git's hash of all files. Not one from a fork: anybody can write what runs there.
        tree="$(git rev-parse 'HEAD^{tree}')"
        runs="$(gh api "$api/artifacts?name=tree-$tree&per_page=20" --jq '.artifacts[].workflow_run
            | select(.head_repository_id == .repository_id) | .id')"
        for run in $runs; do
            passed="$(gh api "$api/runs/$run" --jq 'select((.path | startswith(".github/workflows/checks.yml"))
                and .event == "pull_request" and .status == "completed" and .conclusion == "success") | .html_url')"
            [[ -z "$passed" ]] || { echo "the same files passed on a pull request: $passed"; exit 0; }
        done
        echo "no pull request's run has passed on these files"
        ;;
    before)
        passed="$(gh api "$api/workflows/${2:?}/runs?branch=main&event=push&status=success&per_page=50" \
            --jq '.workflow_runs[].head_sha')"
        for sha in $(git rev-list --first-parent --skip=1 HEAD); do
            scripts/only-documents.sh "$sha" HEAD || break
            [[ $'\n'"$passed"$'\n' != *$'\n'"$sha"$'\n'* ]] \
                || { echo "$2 passed on $sha, and only documents differ"; exit 0; }
        done
        echo "$2 has not passed on a commit from which only documents differ"
        ;;
    *) echo "usage: scripts/ci-tested.sh tree | before WORKFLOW" >&2; exit 2 ;;
esac
exit 1
