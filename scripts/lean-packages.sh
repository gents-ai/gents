#!/bin/sh
set -eu

root="${1:-$(pwd)}"
root="$(cd "$root" && pwd -P)"
proofs_dir="$root/crates/gents/proofs"
manifest="$proofs_dir/lake-manifest.json"
toolchain="$proofs_dir/lean-toolchain"
packages_dir="$proofs_dir/.lake/packages"

if [ ! -f "$manifest" ] || [ ! -f "$toolchain" ]; then
    echo "error: $proofs_dir has no lake-manifest.json and lean-toolchain" >&2
    exit 1
fi

cache_root="${GENTS_LEAN_CACHE_ROOT:-${LEAN_CACHE_ROOT:-${XDG_CACHE_HOME:-$HOME/.cache}/gents-lean}}"
mkdir -p "$cache_root"
cache_root="$(cd "$cache_root" && pwd -P)"

cache_key="$(python3 - "$toolchain" "$manifest" <<'PY'
import hashlib
import pathlib
import sys

digest = hashlib.sha256(b"gents-lean-packages-v1\0")
for argument in sys.argv[1:]:
    path = pathlib.Path(argument)
    data = path.read_bytes()
    name = path.name.encode()
    digest.update(len(name).to_bytes(8, "little"))
    digest.update(name)
    digest.update(len(data).to_bytes(8, "little"))
    digest.update(data)
print(digest.hexdigest())
PY
)"

cache_parent="$cache_root/packages"
cache_base="$cache_parent/$cache_key"
cache_packages="$cache_base/packages"
cache_ready="$cache_base/.complete"
mkdir -p "$cache_parent"

packages_complete() {
    lean_packages_candidate="$1"
    [ -d "$lean_packages_candidate" ] || return 1
    python3 - "$manifest" "$lean_packages_candidate" <<'PY'
import json
import pathlib
import sys

manifest = json.loads(pathlib.Path(sys.argv[1]).read_text())
root = pathlib.Path(sys.argv[2])
packages = manifest.get("packages", [])
if any(not (root / package["name"]).is_dir() for package in packages):
    raise SystemExit(1)
names = {package["name"] for package in packages}
if "mathlib" in names and not (root / "mathlib/.lake/build/lib/lean/Mathlib").is_dir():
    raise SystemExit(1)
PY
}

cache_valid() {
    [ -f "$cache_ready" ] && packages_complete "$cache_packages"
}

find_source_packages() {
    if packages_complete "$packages_dir"; then
        printf '%s\n' "$packages_dir"
        return 0
    fi
    git -C "$root" rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 0
    git -C "$root" worktree list --porcelain |
        sed -n 's/^worktree //p' |
        while IFS= read -r lean_worktree; do
            lean_candidate="$lean_worktree/crates/gents/proofs"
            [ "$lean_candidate" = "$proofs_dir" ] && continue
            cmp -s "$manifest" "$lean_candidate/lake-manifest.json" || continue
            cmp -s "$toolchain" "$lean_candidate/lean-toolchain" || continue
            if packages_complete "$lean_candidate/.lake/packages"; then
                printf '%s\n' "$lean_candidate/.lake/packages"
                break
            fi
        done
}

copy_tree() {
    lean_copy_source="$1"
    lean_copy_destination="$2"
    if ! cp -Rc "$lean_copy_source" "$lean_copy_destination" 2>/dev/null; then
        rm -rf "$lean_copy_destination"
        cp -R "$lean_copy_source" "$lean_copy_destination"
    fi
}

install_cache() {
    lean_install_source="$1"
    lean_stage="$(mktemp -d "$cache_parent/.${cache_key}.XXXXXX")"
    if ! copy_tree "$lean_install_source" "$lean_stage/packages" || ! packages_complete "$lean_stage/packages"; then
        rm -rf "$lean_stage"
        echo "error: Lean package cache source is incomplete: $lean_install_source" >&2
        exit 1
    fi
    : > "$lean_stage/.complete"
    if [ -e "$cache_base" ]; then
        rm -rf "$cache_base"
    fi
    mv "$lean_stage" "$cache_base"
}

lock_dir="$cache_parent/.$cache_key.lock"
cleanup() {
    rm -f "$lock_dir/pid"
    rmdir "$lock_dir" 2>/dev/null || true
}

while ! mkdir "$lock_dir" 2>/dev/null; do
    if [ -f "$lock_dir/pid" ] && ! kill -0 "$(cat "$lock_dir/pid")" 2>/dev/null; then
        cleanup
        continue
    fi
    sleep 1
done
trap cleanup EXIT HUP INT TERM
printf '%s\n' "$$" > "$lock_dir/pid"

had_packages=0
if [ -e "$packages_dir" ] || [ -L "$packages_dir" ]; then
    had_packages=1
fi

if ! cache_valid; then
    source_packages="$(find_source_packages)"
    if [ -n "$source_packages" ]; then
        echo "caching Lean packages from $source_packages"
        install_cache "$source_packages"
    else
        echo "building Lean packages once for the pinned toolchain and manifest"
        mkdir -p "$proofs_dir/.lake"
        (
            cd "$proofs_dir"
            lake --verbose build Cache.Main
            lake env lean --run .lake/packages/mathlib/Cache/Main.lean get
            lake env lean --run .lake/packages/mathlib/Cache/Main.lean clean
            lake build Proofs.Conformance.Contracts:olean
        )
        packages_complete "$packages_dir" || {
            echo "error: Lean package provisioning did not create $packages_dir" >&2
            exit 1
        }
        install_cache "$packages_dir"
    fi
fi

cache_valid || {
    echo "error: Lean package cache is incomplete at $cache_base" >&2
    exit 1
}

if [ "$had_packages" -eq 1 ] && [ ! -L "$packages_dir" ] && packages_complete "$packages_dir"; then
    echo "Lean packages already present at $packages_dir"
    exit 0
fi

if [ -L "$packages_dir" ] && [ "$(readlink "$packages_dir")" = "$cache_packages" ]; then
    echo "Lean packages ready: $packages_dir -> $cache_packages"
    exit 0
fi

if [ -L "$packages_dir" ]; then
    rm -f "$packages_dir"
elif [ -e "$packages_dir" ]; then
    rm -rf "$packages_dir"
fi
mkdir -p "$proofs_dir/.lake"
ln -s "$cache_packages" "$packages_dir"
echo "Lean packages ready: $packages_dir -> $cache_packages"
