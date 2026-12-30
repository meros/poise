#!/usr/bin/env bash
# Whether two commits differ in documents only, so that no test, no build and no package can tell them
# apart. GitHub's workflows and scripts/merge-queue.sh ask. Any other file counts as code.
#
#   scripts/only-documents.sh FROM TO    0: yes. 1: no. Else git failed
set -euo pipefail
[[ $# == 2 ]] || { echo "usage: scripts/only-documents.sh FROM TO" >&2; exit 2; }
# Without renames: code that moved into docs/ is a change of code.
changed="$(git -c core.quotePath=false diff --name-only --no-renames "$1" "$2")" || exit 2
while IFS= read -r path; do
    case "$path" in
        "") ;;
        # Tests read these. dev/check-files.py fails when one is missing here.
        docs/SETTINGS.md | docs/PANELS.md | docs/LAYOUTS.md) exit 1 ;;
        docs/*) ;;
        */*) exit 1 ;;
        *.md) ;;
        *) exit 1 ;;
    esac
done <<<"$changed"
