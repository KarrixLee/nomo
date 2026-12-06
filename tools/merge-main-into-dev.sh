#!/bin/sh
# merge-main-into-dev.sh [<main-ref>] — the last merge of a release (RELEASE.md "Each release"), run on a
# clean dev checkout: main into dev, WITHOUT the engine binaries (NOM-251). The release workflow force-adds
# plugin/bin/ on release/<version>, so main tracks the three binaries and SHA256SUMS; a plain `git merge main`
# would track them on dev too (.gitignore never untracks a file that arrives by merge). dev's CI guard then
# fails, `tools/dev-bin.sh` overwrites tracked files, and a developer's build can be committed by accident.
#
# What it does: `git merge --no-ff --no-commit <main-ref>` (default origin/main), then `git rm --cached` of
# plugin/bin/'s tracked files, which also settles the modify/delete conflict every release after the first
# brings (dev deleted them, main changed them), then commits and runs tools/check-no-binaries.sh. The files
# stay on disk, ignored. Any other conflict stops it with the merge in progress: resolve, then
# `git rm -q --cached -r --ignore-unmatch plugin/bin && git commit --no-edit`. It never pushes.
set -eu
ref=${1:-origin/main}
[ "$(git rev-parse --abbrev-ref HEAD)" = dev ] || { echo "merge-main-into-dev: run it on dev" >&2; exit 2; }
[ -z "$(git status --porcelain --untracked-files=no)" ] || { echo "merge-main-into-dev: commit or stash first" >&2; exit 2; }
before=$(git rev-parse HEAD)

# A conflict also exits non-zero, with the merge in progress (MERGE_HEAD): that is handled below. With no merge
# in progress, only a ref dev already contains is "nothing to do"; anything else (a bad ref, an untracked file
# the merge would overwrite) is git's error, shown, and a failure.
status=0
out=$(git merge --no-ff --no-commit "$ref" 2>&1) || status=$?
if ! git rev-parse -q --verify MERGE_HEAD >/dev/null; then
  if git merge-base --is-ancestor "$ref" HEAD 2>/dev/null; then
    echo "merge-main-into-dev: dev already has $ref"
    exit 0
  fi
  printf '%s\n' "$out" >&2
  echo "merge-main-into-dev: git merge $ref failed (exit $status); nothing was merged" >&2
  exit 1
fi
git rm -q --cached -r --ignore-unmatch -- plugin/bin
left=$(git diff --name-only --diff-filter=U)
if [ -n "$left" ]; then
  echo "merge-main-into-dev: resolve these, then: git rm -q --cached -r --ignore-unmatch plugin/bin && git commit --no-edit" >&2
  printf '  %s\n' $left >&2
  exit 1
fi
git commit -q --no-edit
tools/check-no-binaries.sh "$before" HEAD
echo "merge-main-into-dev: merged $ref into dev without plugin/bin/ (not pushed)"
