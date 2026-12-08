#!/usr/bin/env bash
# Prints what the core packs of this checkout are built from: the SHA-256 of
# the starter bundle manifest (GENTS_STARTER_BUNDLE_MANIFEST, or
# release/starter-bundle.json), which pins every git source, and the tree of
# core-packs/, marked when it has uncommitted changes or when a pack came from
# an unpinned working tree (scripts/resolve-starter-pack-source.sh).
# `make core-packs` records it beside the archives and scripts/evals/suites.py
# compares that record with the checkout an eval runs from;
# crates/gents-core-packs/build.rs holds a release build to the manifest hash,
# so that field needs no git.
#
# Usage: scripts/starter-bundle-stamp.sh [<starter bundle manifest>]
set -euo pipefail
manifest="${1:-${GENTS_STARTER_BUNDLE_MANIFEST:-release/starter-bundle.json}}"
dirty="" unpinned=""
if [[ -n "$(git status --porcelain -- core-packs 2>/dev/null)" ]]; then dirty=-dirty; fi
if [[ -n "${GENTS_PACKS_REPO:-}" && "${GENTS_PACKS_UNPINNED:-}" == 1 ]]; then unpinned=-unpinned; fi
if command -v sha256sum >/dev/null; then hash="$(sha256sum "$manifest")"; else hash="$(shasum -a 256 "$manifest")"; fi
printf '%s+%s%s%s\n' "${hash%% *}" \
  "$(git rev-parse HEAD:core-packs 2>/dev/null || echo unknown)" "$dirty" "$unpinned"
