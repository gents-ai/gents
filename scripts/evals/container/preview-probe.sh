#!/usr/bin/env bash
set -euo pipefail
assets=${1:?missing preview directory}
for asset in ux-preview.html ux-sandbox/runtime.js; do
  if [[ ! -s "$assets/$asset" ]]; then
    echo "Missing UX preview asset $assets/$asset" >&2
    exit 1
  fi
done
profile=$(mktemp -d)
trap 'rm -rf "$profile"' EXIT
chromium --headless=new --user-data-dir="$profile" --dump-dom \
  'data:text/html,<script>document.title=42</script>' | grep -F '<title>42</title>' >/dev/null
