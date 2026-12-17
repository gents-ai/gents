#!/bin/sh
set -eu

src="${1:?usage: clone-tree.sh <src> <dst> <label>}"
dst="${2:?usage: clone-tree.sh <src> <dst> <label>}"
label="${3:?usage: clone-tree.sh <src> <dst> <label>}"

mkdir -p "$(dirname "$dst")"
if ! cp -Rc "$src" "$dst" 2>/dev/null; then
    rm -rf "$dst"
    echo "clonefile unavailable (cross-volume?); plain copy of $label ..." >&2
    cp -R "$src" "$dst"
fi
