#!/bin/sh
set -eu

source_root=""
allow_missing_lake=0

while [ $# -gt 0 ]; do
    case "$1" in
        --source-root)
            source_root="${2:?missing value for --source-root}"
            shift 2
            ;;
        --allow-missing-lake)
            allow_missing_lake=1
            shift
            ;;
        -h|--help)
            echo "usage: provision-lean-packages.sh [--source-root <dir>] [--allow-missing-lake] [<target-root>]"
            exit 0
            ;;
        --)
            shift
            break
            ;;
        -*)
            echo "error: unknown option $1" >&2
            exit 2
            ;;
        *)
            break
            ;;
    esac
done

script_dir="$(CDPATH='' cd -- "$(dirname "$0")" && pwd)"
target_root="${1:-$(git rev-parse --show-toplevel)}"
target_root="$(CDPATH='' cd -- "$target_root" && pwd -P)"
proofs_rel="crates/gents/proofs"
target_proofs="$target_root/$proofs_rel"
lake_bin="${LAKE:-lake}"

if [ ! -f "$target_proofs/lake-manifest.json" ]; then
    echo "skip: no $proofs_rel/lake-manifest.json in $target_root"
    exit 0
fi

manifest_info="$(python3 - "$target_proofs/lake-manifest.json" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as fh:
    doc = json.load(fh)
print(doc.get("packagesDir") or ".lake/packages")
for pkg in doc.get("packages") or []:
    if isinstance(pkg, dict) and pkg.get("type") != "path":
        name = pkg.get("name")
        if isinstance(name, str) and name:
            rev = pkg.get("rev") or ""
            print(f"{name} {rev}")
PY
)"

packages_rel="$(printf '%s\n' "$manifest_info" | sed -n '1p')"
pkg_specs="$(printf '%s\n' "$manifest_info" | sed '1d')"

if [ -z "$pkg_specs" ]; then
    exit 0
fi

manifests_match() {
    left="$1"
    right="$2"
    [ -f "$left/lake-manifest.json" ] && [ -f "$right/lake-manifest.json" ] || return 1
    cmp -s "$left/lake-manifest.json" "$right/lake-manifest.json" || return 1
    if [ -f "$left/lean-toolchain" ] || [ -f "$right/lean-toolchain" ]; then
        [ -f "$left/lean-toolchain" ] && [ -f "$right/lean-toolchain" ] || return 1
        cmp -s "$left/lean-toolchain" "$right/lean-toolchain" || return 1
    fi
    return 0
}

packages_ready() {
    pkg_root="$1"
    [ -d "$pkg_root" ] || return 1
    printf '%s\n' "$pkg_specs" | while IFS=' ' read -r pkg rev; do
        [ -n "$pkg" ] || continue
        [ -d "$pkg_root/$pkg" ] || exit 1
        if [ -n "$rev" ]; then
            [ -f "$pkg_root/$pkg/.git/HEAD" ] || exit 1
            actual_rev="$(cat "$pkg_root/$pkg/.git/HEAD")"
            [ "$actual_rev" = "$rev" ] || exit 1
        fi
        case "$pkg" in
            mathlib)
                [ -d "$pkg_root/mathlib/.lake/build/lib/lean/Mathlib" ] || exit 1
                ;;
            proofwidgets)
                [ -f "$pkg_root/proofwidgets/.lake/build/js/lake.trace" ] || exit 1
                ;;
        esac
    done
}

replace_tree_from_clone() {
    _rep_src="$1"
    _rep_dst="$2"
    _rep_label="$3"
    echo "cloning $_rep_label ..."
    _rep_staged="${_rep_dst}.tmp.$$"
    rm -rf "$_rep_staged"
    "$script_dir/clone-tree.sh" "$_rep_src" "$_rep_staged" "$_rep_label"
    rm -rf "$_rep_dst"
    mv "$_rep_staged" "$_rep_dst"
}

seed_shared_cache() {
    _seed_src="$1"
    _seed_cache="$2"
    if packages_ready "$_seed_cache"; then
        return 0
    fi
    rm -rf "${_seed_cache}.tmp."*
    _seed_staged="${_seed_cache}.tmp.$$"
    "$script_dir/clone-tree.sh" "$_seed_src" "$_seed_staged" "shared Lean package cache"
    rm -rf "$_seed_cache"
    mv "$_seed_staged" "$_seed_cache"
}

find_sibling_worktree() {
    git -C "$target_root" worktree list --porcelain 2>/dev/null | while IFS= read -r line; do
        case "$line" in
            "worktree "*)
                wt="${line#worktree }"
                [ -d "$wt" ] || continue
                wt_abs="$(CDPATH='' cd -- "$wt" && pwd -P)"
                [ "$wt_abs" != "$target_root" ] || continue
                wt_proofs="$wt_abs/$proofs_rel"
                if manifests_match "$wt_proofs" "$target_proofs" && packages_ready "$wt_proofs/$packages_rel"; then
                    printf '%s\n' "$wt_proofs"
                    break
                fi
                ;;
        esac
    done
}

hash="$(python3 "$script_dir/ci/gate.py" mathlib-cache-hash "$target_proofs")"
cache_root="$(git -C "$target_root" rev-parse --path-format=absolute --git-common-dir)/gents-lean-packages"
cache_packages="$cache_root/$hash/packages"
dest_packages="$target_proofs/$packages_rel"
lock_dir="$cache_root/.lock"

mkdir -p "$cache_root"
while ! mkdir "$lock_dir" 2>/dev/null; do
    sleep 1
done
trap 'rmdir "$lock_dir" 2>/dev/null || true' EXIT
trap 'rmdir "$lock_dir" 2>/dev/null || true; exit 130' INT TERM

if packages_ready "$dest_packages"; then
    seed_shared_cache "$dest_packages" "$cache_packages"
    echo "Lean packages already ready in $target_proofs"
    exit 0
fi

if [ -n "$source_root" ]; then
    source_root="$(CDPATH='' cd -- "$source_root" && pwd -P)"
    source_proofs="$source_root/$proofs_rel"
    if [ "$source_proofs" != "$target_proofs" ] \
        && manifests_match "$source_proofs" "$target_proofs" \
        && packages_ready "$source_proofs/$packages_rel"; then
        if [ "$packages_rel" = ".lake/packages" ] && [ ! -d "$target_proofs/.lake" ] && [ -d "$source_proofs/.lake" ]; then
            replace_tree_from_clone "$source_proofs/.lake" "$target_proofs/.lake" "Lean proofs .lake/"
            rm -f "$target_proofs/.lake/lakefile.olean.lock"
        else
            replace_tree_from_clone "$source_proofs/$packages_rel" "$dest_packages" "Lean proofs packages/"
        fi
        seed_shared_cache "$dest_packages" "$cache_packages"
        exit 0
    fi
fi

if packages_ready "$cache_packages"; then
    replace_tree_from_clone "$cache_packages" "$dest_packages" "Lean proofs packages/ (shared cache)"
    exit 0
fi

matched_wt="$(find_sibling_worktree)"
if [ -n "$matched_wt" ]; then
    replace_tree_from_clone "$matched_wt/$packages_rel" "$dest_packages" "Lean proofs packages/ (sibling worktree)"
    seed_shared_cache "$dest_packages" "$cache_packages"
    exit 0
fi

if ! command -v "$lake_bin" >/dev/null 2>&1; then
    if [ "$allow_missing_lake" -eq 1 ]; then
        echo "warning: $lake_bin not found on PATH; skipping Lean package provisioning (install elan/lake, then run 'make lean-packages')" >&2
        exit 0
    fi
    echo "error: $lake_bin not found on PATH; install Lean via elan, then run 'make lean-packages'" >&2
    exit 1
fi

if printf '%s\n' "$pkg_specs" | awk '$1 == "mathlib" { found = 1 } END { exit !found }'; then
    echo "provisioning Lean packages in $target_proofs via Cache.Main ..."
    (
        cd "$target_proofs"
        "$lake_bin" build Cache.Main
        "$lake_bin" env lean --run "$packages_rel/mathlib/Cache/Main.lean" get
    )
else
    echo "provisioning Lean packages in $target_proofs via $lake_bin build ..."
    (
        cd "$target_proofs"
        "$lake_bin" build
    )
fi

if ! packages_ready "$dest_packages"; then
    echo "error: Lean packages are still incomplete in $target_proofs after running $lake_bin" >&2
    exit 1
fi

seed_shared_cache "$dest_packages" "$cache_packages"
