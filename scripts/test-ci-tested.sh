#!/usr/bin/env bash
# Tests only-documents.sh and ci-tested.sh, with a repository and a GitHub that are made up. Needs jq.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
t="$(mktemp -d)"
trap 'rm -rf "$t"' EXIT
export GITHUB_REPOSITORY=o/r GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null T="$t" PATH="$t/bin:$PATH"
mkdir "$t/bin"
# `gh api PATH --jq FILTER` answers from the file with the name of the path's last part.
cat >"$t/bin/gh" <<'GH'
#!/usr/bin/env bash
file="${2%%\?*}"
[[ -f "$T/${file##*/}" ]] || exit 1
[[ "$2" != *name=* || "$(cat "$T/name")" == "$(sed 's/.*name=\([^&]*\).*/\1/' <<<"$2")" ]] || { echo; exit; }
jq -r "$4" "$T/${file##*/}"
GH
chmod +x "$t/bin/gh"

git init -q -b main "$t/repo"
cd "$t/repo"
git config user.name t
git config user.email t@example.org
mkdir -p scripts
cp "$here/only-documents.sh" "$here/ci-tested.sh" scripts/
commit() { # FILE: a new text in it, as a commit
    mkdir -p "$(dirname "$1")"
    echo "$RANDOM $RANDOM" >>"$1"
    git add -A
    git commit -q -m "$1"
}
failed=0
expect() { # yes|no WHAT COMMAND...
    local want="$1" what="$2" got=no
    shift 2
    ! "$@" >"$t/out" 2>&1 || got=yes
    [[ "$got" == "$want" ]] || { echo "FAIL: $what: $got, not $want: $(cat "$t/out")"; failed=1; }
}

commit crates/a/src/lib.rs
for file in docs/A.md docs/internals/B.md docs/pictures/a.png README.md; do
    commit "$file"
    expect yes "$file is a document" scripts/only-documents.sh HEAD^ HEAD
done
for file in docs/SETTINGS.md docs/PANELS.md docs/LAYOUTS.md LICENSE crates/a/README.md vendor/x.md flake.nix; do
    commit "$file"
    expect no "$file is a document" scripts/only-documents.sh HEAD^ HEAD
done
git mv crates/a/src/lib.rs docs/lib.rs
git commit -q -m moved
expect no "code that moved to docs/ is a document" scripts/only-documents.sh HEAD^ HEAD
expect no "a commit that is not there" scripts/only-documents.sh HEAD nothing

run() { # NUMBER CONCLUSION [EVENT] [WORKFLOW]
    jq -n --arg c "$2" --arg e "${3:-pull_request}" --arg w "${4:-checks.yml}" \
        '{path: ".github/workflows/\($w)", event: $e, status: "completed", conclusion: $c, html_url: "url"}' >"$t/$1"
}
artifact() { # NUMBER REPOSITORY
    jq -n --argjson n "$1" --argjson h "$2" \
        '{artifacts: [{workflow_run: {id: $n, repository_id: 1, head_repository_id: $h}}]}' >"$t/artifacts"
}
echo "tree-$(git rev-parse 'HEAD^{tree}')" >"$t/name"
expect no "GitHub does not answer" scripts/ci-tested.sh tree
artifact 7 1
run 7 success
expect yes "the same files passed" scripts/ci-tested.sh tree
artifact 7 2
expect no "they passed in a fork" scripts/ci-tested.sh tree
artifact 7 1
run 7 failure
expect no "they failed" scripts/ci-tested.sh tree
run 7 success push
expect no "not on a pull request" scripts/ci-tested.sh tree
run 7 success pull_request other.yml
expect no "another workflow" scripts/ci-tested.sh tree
run 7 success
commit crates/b.rs
expect no "other files" scripts/ci-tested.sh tree

passed() { jq -n --arg sha "$(git rev-parse "$1")" '{workflow_runs: [{head_sha: $sha}]}' >"$t/runs"; }
expect no "GitHub does not answer" scripts/ci-tested.sh before main.yml
passed HEAD
expect no "only this commit itself passed" scripts/ci-tested.sh before main.yml
commit docs/A.md
expect yes "a document after one that passed" scripts/ci-tested.sh before main.yml
commit docs/A.md
expect yes "two documents after it" scripts/ci-tested.sh before main.yml
passed HEAD~3
expect no "code since the one that passed" scripts/ci-tested.sh before main.yml
passed HEAD~2
commit crates/b.rs
expect no "code after it" scripts/ci-tested.sh before main.yml
[[ $failed == 0 ]] && echo "test-ci-tested: good"
exit "$failed"
