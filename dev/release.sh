#!/usr/bin/env bash
# Developer tool: makes a release. Users do not need it (docs/INSTALL.md).
#
# Tag a commit of main and make its GitHub release from docs/RELEASE_NOTES.md. Poise and Posture
# have the same script.
#
#   dev/release.sh COMMIT             check, and print the release as it will read. Changes nothing
#   dev/release.sh --publish COMMIT   the same checks, then the tag and the release. Public at once
#
# The version is the one in the commit's Cargo.toml, and the tag is v<version>. The text is that
# version's section in main's newest notes, so that a limit found after the commit reaches the release
# without another commit to test. It says so when the file in the tag reads differently.
# It is refused unless
# - the commit is on main at GitHub,
# - the workflows Checks and Main passed on exactly this commit,
# - main's notes have a section `## <version>`,
# - the tag does not exist, or is on this commit from a try that stopped halfway.
#
# Before a release, by hand (nothing here can see it):
# 1. One pull request sets the version in Cargo.toml, in the lock files and in the notes. "What you
#    must do" names everything that goes away or changes its meaning.
# 2. dev/gate.sh passes on the commit, on a computer with a graphics card.
# 3. The pair passes on the two commits that the notes name. In Posture:
#    POISE_FLAKE=github:meros/poise/<commit> dev/pair-test.sh OUTDIR
# 4. The commit has run for at least a full day on real screens. Tag that one, not a newer main.
#    Poise first, then Posture.
# After it: set the next version with `-dev` on main, such as 0.11.0-dev, so that a build from main
# does not call itself the release.
set -euo pipefail

problems=0
problem() { echo "release: $*" >&2; problems=$((problems + 1)); }
refuse() { echo "release: $*" >&2; exit 2; }

# The section of version $1 for a release of repository $2, without its heading. GitHub breaks a line
# there where the text does, so each paragraph becomes one line. Links to files get the tag.
notes() {
    awk -v heading="## $1" '
        function flush() { if (held != "") print held; held = "" }
        /^```/ { fence = !fence; if (inside) { flush(); print }; next }
        !fence && /^## / { flush(); inside = ($0 == heading); next }
        !inside { next }
        fence { print; next }
        /^[[:space:]]*$/ { flush(); print ""; next }
        /^#/ { flush(); print; next }
        /^[[:space:]]*([-*]|[0-9]+\.)[[:space:]]/ || /^[|]/ { flush(); held = $0; next }
        { sub(/^[[:space:]]+/, ""); held = (held == "" ? $0 : held " " $0) }
        END { flush() }
    ' | sed -E \
        -e 's,\]\(#,](RELEASE_NOTES.md#,g' \
        -e "s,\]\(([A-Za-z_/-]+\.md),](https://github.com/$2/blob/v$1/docs/\1,g" \
        -e "s,\]\(\.\./,](https://github.com/$2/blob/v$1/,g"
}

# The same from the notes in commit $1, for version $2 of repository $3. Empty without the file.
notes_at() { { git show "$1:docs/RELEASE_NOTES.md" 2>/dev/null || true; } | notes "$2" "$3"; }

# How workflow $1 ended on the commit, from the list in $runs.
passed() {
    local id status conclusion url
    # Runs of main only: a pull request can come from anybody.
    read -r id status conclusion url < <(jq -r --arg name "$1" '
        [.[] | select(.workflowName == $name and .headBranch == "main"
                      and (.event == "push" or .event == "workflow_dispatch"))]
        | sort_by(.createdAt) | last // empty
        | "\(.databaseId) \(.status) \(.conclusion | if . == "" then "-" else . end) \(.url)"' <<<"$runs") || true
    if [[ -z "${id:-}" ]]; then
        problem "$1 has not run on this commit"
    elif [[ "$status" != completed ]]; then
        problem "$1 is not finished: $url"
    elif [[ "$conclusion" != success ]]; then
        problem "$1 ended with '$conclusion': $url (again: gh run rerun $id --repo $repo)"
    else
        echo "release: $1 passed: $url" >&2
    fi
}

main() {
    local publish=0
    if [[ "${1:-}" == --publish ]]; then publish=1; shift; fi
    [[ $# == 1 && "$1" != -* ]] || refuse "usage: dev/release.sh [--publish] COMMIT"
    cd "$(dirname "${BASH_SOURCE[0]}")/.."

    local sha repo version tag name runs text tagged on
    git fetch --quiet origin main
    sha="$(git rev-parse --verify --quiet "$1^{commit}")" || refuse "no commit $1"
    repo="$(git remote get-url origin | sed -E 's,^.*github\.com[:/],,; s,\.git$,,')"
    version="$(git show "$sha:Cargo.toml" | sed -nE '/^\[workspace\.package\]/,/^\[/s/^version = "(.*)"$/\1/p')"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || refuse "${sha:0:12} says version '$version', and that is no release"
    tag="v$version"
    name="${repo#*/}"; name="${name^} $version"

    git merge-base --is-ancestor "$sha" origin/main || problem "${sha:0:12} is not on main"
    runs="$(gh run list --repo "$repo" --commit "$sha" --limit 50 \
        --json databaseId,workflowName,event,headBranch,status,conclusion,createdAt,url)"
    passed Checks
    passed Main
    text="$(notes_at origin/main "$version" "$repo")"
    tagged="$(notes_at "$sha" "$version" "$repo")"
    if [[ -z "${text//[[:space:]]/}" ]]; then
        problem "docs/RELEASE_NOTES.md on main has no section '## $version'"
    else
        echo "release: the text is docs/RELEASE_NOTES.md on main, $(git rev-parse --short=12 origin/main)" >&2
        if [[ "$text" == "$tagged" ]]; then
            echo "release: the file in the tag, ${sha:0:12}, says the same" >&2
        else
            echo "release: the file in the tag, ${sha:0:12}, DIFFERS (- in the tag, + in the release):" >&2
            diff <(printf '%s\n' "$tagged") <(printf '%s\n' "$text") | sed -nE 's/^</-/p; s/^>/+/p' >&2 || true
        fi
    fi
    on="$(git ls-remote origin "refs/tags/$tag" | cut -f1)"
    [[ -z "$on" || "$on" == "$sha" ]] || problem "$tag exists, on ${on:0:12}. A tag never moves: take the next version"
    if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then problem "the release $tag exists"; fi
    ((problems == 0)) || exit 1

    if ((!publish)); then
        printf '%s\n' "$text"
        echo "release: $name is ready: $tag on $sha. Publish it with: dev/release.sh --publish $sha" >&2
        return
    fi
    # The tag by git and not by gh, whose token may not name a commit with other workflows than main's.
    [[ -n "$on" ]] || git push --quiet origin "$sha:refs/tags/$tag"
    gh release create "$tag" --repo "$repo" --verify-tag --title "$name" --notes-file - <<<"$text"
}

main "$@"
