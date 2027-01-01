#!/usr/bin/env bash
set -euo pipefail
assets=/opt/gents/ux-preview
for asset in ux-preview.html ux-sandbox/runtime.js; do
  if [[ ! -s "$assets/$asset" ]]; then
    echo "Missing UX preview asset $assets/$asset" >&2
    exit 1
  fi
done
profile=$(mktemp -d)
chromium --headless=new --user-data-dir="$profile" --dump-dom \
  'data:text/html,<script>document.title=42</script>' | grep -F '<title>42</title>'
rm -rf "$profile"
