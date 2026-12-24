#!/usr/bin/env bash
# CI probe: did a merged PR already pass this leg on exactly this tree? Writes
# verified=true|false to $GITHUB_OUTPUT. Usage: ci-tree-verified.sh "<check name>".
# main takes only up-to-date PRs, so a merge normally lands the very tree the PR tested.
# verified=true needs all of: a push, a merged PR whose merge commit is this commit, a PR
# head tree equal to this tree, and that check's newest run on the PR head succeeding.
# Anything else, a failed API call included, says false and the leg runs in full.
set -uo pipefail

check=${1:?check name}
repo=${GITHUB_REPOSITORY:-}
sha=${GITHUB_SHA:-}

already_verified() {
  local tree head head_tree conclusion
  [ "${GITHUB_EVENT_NAME:-}" = push ] && [ -n "$repo" ] && [ -n "$sha" ] || return 1
  tree=$(git rev-parse "$sha^{tree}") && [ -n "$tree" ] || return 1
  head=$(SHA=$sha gh api "repos/$repo/commits/$sha/pulls" \
    --jq '[.[] | select(.merged_at != null and .merge_commit_sha == env.SHA)][0].head.sha // empty') &&
    [ -n "$head" ] || return 1
  head_tree=$(gh api "repos/$repo/git/commits/$head" --jq .tree.sha) || return 1
  [ "$head_tree" = "$tree" ] || return 1
  # The default filter returns only the newest run of each check.
  conclusion=$(CHECK=$check gh api "repos/$repo/commits/$head/check-runs?per_page=100" \
    --jq '[.check_runs[] | select(.name == env.CHECK and .app.slug == "github-actions")]
      | if length > 0 and all(.conclusion == "success") then "success" else "no" end') || return 1
  [ "$conclusion" = success ] || return 1
  echo "::notice::$check already passed on this tree at $head; skipping the repeat."
}

verified=false
already_verified && verified=true
echo "verified=$verified" >>"${GITHUB_OUTPUT:-/dev/stdout}"
