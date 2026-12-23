#!/usr/bin/env bash
set -euo pipefail

samples=${1:?usage: publish-ci-latency.sh SAMPLES_DIRECTORY}
samples="$(cd "$samples" && pwd)"
source_root="$(git rev-parse --show-toplevel)"
remote_url="$(git remote get-url "${CI_LATENCY_REMOTE:-origin}")"
branch=ci-latency-data
ref="refs/heads/${branch}"
store="$(mktemp -d "${TMPDIR:-/tmp}/gents-ci-latency.XXXXXX")"
trap 'rm -rf "$store"' EXIT

if [[ -n "${GITHUB_TOKEN:-}" ]]; then
  basic="$(printf 'x-access-token:%s' "$GITHUB_TOKEN" | base64 | tr -d '\n')"
  export GIT_CONFIG_COUNT=1 \
    GIT_CONFIG_KEY_0=http.https://github.com/.extraheader \
    GIT_CONFIG_VALUE_0="AUTHORIZATION: basic ${basic}"
fi

cd "$store"
git init -q
git remote add origin "$remote_url"
git config user.name ci-latency-bot
git config user.email ci-latency-bot@users.noreply.github.com

for attempt in {1..5}; do
  if git ls-remote --exit-code origin "$ref" >/dev/null; then
    git fetch -q --depth 1 origin "$ref"
    git switch -q --detach FETCH_HEAD
  elif [[ $? == 2 && $attempt == 1 ]]; then
    git switch -q --orphan "$branch"
  else
    exit 1
  fi

  python3 "$source_root/scripts/ci/ci-latency-batch.py" "$samples" latency.jsonl
  GITHUB_STEP_SUMMARY='' python3 "$source_root/scripts/ci/ci-latency-report.py" \
    --input latency.jsonl --out trend.md >/dev/null
  git add latency.jsonl trend.md
  if ! git diff --cached --quiet; then
    git commit -qm "[ci-omit] update latency data and trend"
  fi
  if git push -q origin "HEAD:$ref"; then
    if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
      cat trend.md >> "$GITHUB_STEP_SUMMARY"
    fi
    exit 0
  fi
done
echo "ci-latency: failed to publish samples and trend after five attempts" >&2
exit 1
