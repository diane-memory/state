#!/usr/bin/env bash
# Restarts CI runs that failed only because GitHub had no Mac for them. A job that gets no machine
# within 15 minutes ends as cancelled without a single step, and the run as failed
# (https://github.com/orgs/community/discussions/211885). What succeeded is kept.
#
#   GH_TOKEN=… tools/restart-lost-macs.sh [--dry-run]
#
# A run stays as it is when any job of it really failed, when somebody cancelled it, when its commit
# is no longer the tip of main, dev or an open pull request, and after ATTEMPTS attempts (GitHub
# allows 50 re-runs). .github/workflows/restart-lost-macs.yml runs this.
set -euo pipefail

repo=${GITHUB_REPOSITORY:-one-state/state}
attempts=${ATTEMPTS:-24}
dry=${1:-}
since=$(python3 -c 'import datetime as d; print((d.datetime.now(d.timezone.utc) - d.timedelta(days=1)).strftime("%Y-%m-%dT%H:%M:%SZ"))')

tips=$(gh api "repos/$repo/pulls?state=open&per_page=100" --jq '.[].head.sha'
  for b in main dev; do gh api "repos/$repo/branches/$b" --jq .commit.sha; done)

gh api "repos/$repo/actions/runs?status=failure&created=>=$since&per_page=100" \
  --jq '.workflow_runs[] | [.id, .run_attempt, .head_sha, .name] | @tsv' |
while IFS=$'\t' read -r id attempt sha name; do
  grep -qx "$sha" <<<"$tips" || continue
  # "failed lost": how many jobs failed, and how many Mac jobs never got a machine
  read -r failed lost < <(gh api "repos/$repo/actions/runs/$id/jobs?per_page=100" --jq '
    [([.jobs[] | select(.conclusion == "failure" or .conclusion == "timed_out")] | length),
     ([.jobs[] | select(.conclusion == "cancelled" and (.steps | length) == 0 and any(.labels[]; startswith("macos")))] | length)] | @tsv')
  what="$name $id (${sha:0:7}, attempt $attempt): $failed failed, $lost without a Mac"
  if [ "$failed" -gt 0 ] || [ "$lost" -eq 0 ]; then
    echo "left alone: $what"
  elif [ "$attempt" -ge "$attempts" ]; then
    echo "::warning::given up: $what"
  elif [ "$dry" = --dry-run ]; then
    echo "would restart: $what"
  else
    # (one that cannot be restarted must not keep the others waiting)
    gh api -X POST "repos/$repo/actions/runs/$id/rerun-failed-jobs" >/dev/null && echo "restarted: $what" || echo "::warning::could not restart: $what"
  fi
done
