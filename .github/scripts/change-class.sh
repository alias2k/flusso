#!/usr/bin/env bash
# Decide whether this job runs for this change (issues #402, #518). The action
# (.github/actions/change-class) runs the BASE's copy of this file.
#
# Env: EVENT, JOB, BASE_REF, DEFAULT_BRANCH, HEAD_SHA, REF, BEFORE, GITHUB_OUTPUT,
# GITHUB_STEP_SUMMARY, RUNNER_TEMP.
#
# The change is always the whole change, never only its last commit:
# - a pull request: the checkout is its merge commit (`fetch-depth: 2`); parent 1 is the base,
#   parent 2 must be the PR's head; the change is `HEAD^1..HEAD`.
# - a push to the default branch: the change is the push's own range, `BEFORE..HEAD`, which may
#   hold several commits. BEFORE must be a commit and an ancestor of HEAD (deepening the shallow
#   checkout to find it); a zero BEFORE (a new branch) or a force push is a full run.
# The rule is the base's .github/scripts/change_class.py (`git show <base>:…`), never the change's
# own copy, so a change can't loosen the rule that judges it. Anything that can't be decided is a
# full run, written here: another event, no merge commit, a merge whose second parent is not the
# PR's head, no usable BEFORE, no classifier on the base, no diff, no Python, or a classifier that
# fails or whose output does not end with its verdict.
set -uo pipefail

full() {
  printf 'run=true\n' >>"$GITHUB_OUTPUT"
  printf '**Everything runs**: %s.\n' "$1" >>"$GITHUB_STEP_SUMMARY"
  echo "full: $1" >&2
  exit 0
}

case "${EVENT:-}" in
  pull_request)
    # On a pull request the checkout is the merge commit: parent 1 the base, parent 2 the PR head.
    head2=$(git rev-parse --verify --quiet 'HEAD^2') || full "the checkout is not a pull request's merge commit"
    [ -n "${HEAD_SHA:-}" ] && [ "$head2" = "$HEAD_SHA" ] \
      || full "the merge commit's second parent is not the pull request's head (\`${HEAD_SHA:-unknown}\`)"
    base=$(git rev-parse --verify --quiet 'HEAD^1') || full "the merge commit has no first parent"
    base_ref=${BASE_REF:-}
    ;;
  push)
    [ -n "${DEFAULT_BRANCH:-}" ] && [ "${REF:-}" = "refs/heads/$DEFAULT_BRANCH" ] \
      || full "a push to \`${REF:-unknown}\`, not the default branch, checks everything"
    case "${BEFORE:-}" in
      "" | *[!0]*) ;;
      *) full "the push has no previous tip (a new branch)" ;;
    esac
    [ -n "${BEFORE:-}" ] || full "the push names no previous tip"
    found() { git cat-file -e "$BEFORE^{commit}" 2>/dev/null && git merge-base --is-ancestor "$BEFORE" HEAD 2>/dev/null; }
    if ! found; then
      git fetch --quiet --no-tags --deepen=200 origin 2>/dev/null || true
      found || full "the push's previous tip \`$BEFORE\` is not an ancestor of \`$(git rev-parse HEAD)\` (a force push, or deeper than the fetch)"
    fi
    base=$BEFORE
    base_ref=$DEFAULT_BRANCH
    ;;
  *)
    full "a \`${EVENT:-unknown}\` run checks everything"
    ;;
esac
top=$(git rev-parse --show-toplevel) || full "no repository top level"

tmp=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/change-class.XXXXXX") || full "no temporary directory"
git show "$base:.github/scripts/change_class.py" >"$tmp/change_class.py" 2>/dev/null \
  || full "the base has no classifier (\`.github/scripts/change_class.py\`)"
git diff --name-status -z -M "$base" HEAD >"$tmp/changes" || full "the diff could not be taken"
# Windows runners may name it `python` only.
python=$(command -v python3 || command -v python) || full "no Python on this runner"

if ! "$python" -I "$tmp/change_class.py" --event "$EVENT" --job "${JOB:-}" \
  --base-ref "$base_ref" --default-branch "${DEFAULT_BRANCH:-}" --base-rev "$base" \
  --changes "$tmp/changes" --root "$top" --output "$tmp/output" --summary "$tmp/summary"; then
  echo "::warning::the base's change_class.py failed; running everything"
  full "the base's classifier failed"
fi
# The verdict must be the last line: anything after it, or a write cut short, reads as no verdict.
# Exactly `true` or `false`: `if:` compares without regard to case, so `False` would skip too.
tail -n 1 "$tmp/output" 2>/dev/null | tr -d '\r' | grep -qxE 'run=(true|false)' \
  || full "the base's classifier gave no verdict"
cat "$tmp/output" >>"$GITHUB_OUTPUT"
cat "$tmp/summary" >>"$GITHUB_STEP_SUMMARY" 2>/dev/null || true
