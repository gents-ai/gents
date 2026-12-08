#!/bin/sh
set -eu

if ! command -v node >/dev/null 2>&1; then
  echo "bump-version: node is required" >&2
  exit 2
fi

exec node "$(dirname "$0")/version-lockstep/bump.mjs" "$@"
