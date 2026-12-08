#!/usr/bin/env bash
# Prints the directory of one starter bundle pack whose source is git: <path>
# in a checkout of <repo> at <rev>, kept in <cache>/<rev> and reused across
# runs with its ignored build outputs. Tracked files are restored to <rev>
# and untracked ones removed on every call, so a pack is always built from
# the pinned commit.
#
# GENTS_PACKS_REPO names a local clone to fetch <rev> from instead of <repo>;
# it must hold that commit. With GENTS_PACKS_UNPINNED=1 its working tree is
# used as it is, to develop a pack against this checkout.
#
# Usage: scripts/resolve-starter-pack-source.sh <cache> <repo> <rev> <path>
set -euo pipefail

[[ $# -eq 4 ]] || {
  echo "usage: $0 <cache> <repo> <rev> <path>" >&2
  exit 2
}
cache="$1" repo="$2" rev="$3" path="$4"
refuse() {
  echo "$0: $1" >&2
  exit 1
}
resolved() {
  [[ -f "$1/manifest.json" ]] || refuse "$1 has no manifest.json"
  (cd "$1" && pwd)
  exit 0
}

if [[ -n "${GENTS_PACKS_REPO:-}" ]]; then
  [[ -d "$GENTS_PACKS_REPO" ]] || refuse "GENTS_PACKS_REPO=$GENTS_PACKS_REPO is not a directory"
  [[ "${GENTS_PACKS_UNPINNED:-}" != 1 ]] || resolved "$GENTS_PACKS_REPO/$path"
  git -C "$GENTS_PACKS_REPO" cat-file -e "$rev^{commit}" 2>/dev/null \
    || refuse "GENTS_PACKS_REPO=$GENTS_PACKS_REPO has no commit $rev; fetch it, or unset GENTS_PACKS_REPO to fetch $repo"
  repo="$(cd "$GENTS_PACKS_REPO" && pwd)"
fi

checkout="$cache/$rev"
# The cache lives inside this repository's ignored target tree, so git must be
# told the checkout's own directory or it answers for the enclosing repository.
in_checkout() { git --git-dir="$checkout/.git" --work-tree="$checkout" "$@"; }
if [[ ! -d "$checkout/.git" ]] || ! in_checkout cat-file -e "$rev^{commit}" 2>/dev/null; then
  mkdir -p "$checkout"
  git init -q "$checkout"
  in_checkout fetch -q --depth 1 "$repo" "$rev" || refuse "could not fetch $rev from $repo"
fi
in_checkout checkout -q --force --detach "$rev"
in_checkout clean -qfd
resolved "$checkout/$path"
