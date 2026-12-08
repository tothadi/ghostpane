#!/usr/bin/env bash
# Does the code between BASE and HEAD differ in more than docs? Prints the files that change the app and exits 0 if
# there are any, 1 if the difference is docs only (*.md, LICENSE, .gitignore, and examples/, which nothing builds,
# tests or packages). CI skips its builds for docs-only changes, and the release workflow publishes packages built
# from a commit that differs from the released one in docs only. When the two can't be compared, the answer is "the
# app changed", so nothing is skipped by mistake.
#
# Usage: .github/scripts/touches-app.sh BASE
set -uo pipefail

if ! files=$(git diff --name-only "$1" HEAD 2>&1); then
  echo "cannot compare with $1: $files"
  exit 0
fi
app=1
while IFS= read -r f; do
  case "$f" in
    ''|*.md|LICENSE*|.gitignore|examples/*) ;;
    *) echo "touches the app: $f"; app=0 ;;
  esac
done <<< "$files"
exit "$app"
