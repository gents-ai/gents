#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
script="$repo_root/scripts/lean-packages.sh"
bootstrap="$repo_root/scripts/worktree-bootstrap.sh"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/gents-lean-packages-test.XXXXXX")"
scratch="$(cd "$scratch" && pwd -P)"
trap 'rm -rf "$scratch"' EXIT

export GENTS_LEAN_CACHE_ROOT="$scratch/lean-cache"

write_proofs() {
    local root="$1"
    local packages="$2"
    mkdir -p "$root/crates/gents/proofs"
    printf 'leanprover/lean4:v4.18.0\n' > "$root/crates/gents/proofs/lean-toolchain"
    printf '{"version":"1.1.0","packages":%s}\n' "$packages" \
        > "$root/crates/gents/proofs/lake-manifest.json"
}

source_root="$scratch/source"
write_proofs "$source_root" '[{"name":"mathlib"},{"name":"proofwidgets"}]'
mkdir -p \
    "$source_root/crates/gents/proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib" \
    "$source_root/crates/gents/proofs/.lake/packages/proofwidgets"
printf '.lake/\n' > "$source_root/.gitignore"
git -C "$source_root" init -q
git -C "$source_root" config user.email lean-packages-test@example.invalid
git -C "$source_root" config user.name lean-packages-test
git -C "$source_root" add .
git -C "$source_root" commit -qm fixture

destination="$scratch/destination"
(cd "$source_root" && "$bootstrap" relocated "$destination")

[[ -L "$destination/crates/gents/proofs/.lake/packages" ]]
source_link="$(readlink "$destination/crates/gents/proofs/.lake/packages")"
case "$source_link" in
    "$scratch/lean-cache/packages/"*/packages) ;;
    *)
        echo "worktree bootstrap did not link the shared Lean package cache: $source_link" >&2
        exit 1
        ;;
esac
[[ -f "$(dirname "$source_link")/.complete" ]]

cold_checkout="$scratch/cold-checkout"
write_proofs "$cold_checkout" '[{"name":"mathlib"},{"name":"proofwidgets"}]'
mkdir -p "$scratch/fake-bin"
printf '%s\n' '#!/bin/sh' 'set -eu' \
    'printf "%s\\n" "$*" >> "${FAKE_LAKE_LOG:?}"' \
    'case "$*" in' \
    '    "--verbose build Cache.Main")' \
    '        mkdir -p .lake/packages/mathlib/.lake/build/lib/lean/Mathlib .lake/packages/proofwidgets' \
    '        ;;' \
    '    "env lean --run .lake/packages/mathlib/Cache/Main.lean get") ;;' \
    '    "env lean --run .lake/packages/mathlib/Cache/Main.lean clean") ;;' \
    '    "build Proofs.Conformance.Contracts:olean") ;;' \
    '    *)' \
    '        echo "unexpected lake invocation: $*" >&2' \
    '        exit 1' \
    '        ;;' \
    'esac' > "$scratch/fake-bin/lake"
chmod +x "$scratch/fake-bin/lake"

cold_cache="$scratch/cold-cache"
FAKE_LAKE_LOG="$scratch/cold-lake.log" PATH="$scratch/fake-bin:$PATH" \
    GENTS_LEAN_CACHE_ROOT="$cold_cache" "$script" "$cold_checkout"
grep -Fq -- '--verbose build Cache.Main' "$scratch/cold-lake.log"
grep -Fq -- 'env lean --run .lake/packages/mathlib/Cache/Main.lean get' "$scratch/cold-lake.log"
grep -Fq -- 'env lean --run .lake/packages/mathlib/Cache/Main.lean clean' "$scratch/cold-lake.log"
grep -Fq -- 'build Proofs.Conformance.Contracts:olean' "$scratch/cold-lake.log"
if grep -Fq 'exe cache' "$scratch/cold-lake.log"; then
    echo "Lean package provisioning used the broken cache executable" >&2
    exit 1
fi
cold_link="$(readlink "$cold_checkout/crates/gents/proofs/.lake/packages")"
case "$cold_link" in
    "$cold_cache/packages/"*/packages) ;;
    *)
        echo "cold Lean package cache was not used: $cold_link" >&2
        exit 1
        ;;
esac

reuse_checkout="$scratch/reuse-checkout"
write_proofs "$reuse_checkout" '[{"name":"mathlib"},{"name":"proofwidgets"}]'
FAKE_LAKE_LOG="$scratch/reuse-lake.log" PATH="$scratch/fake-bin:$PATH" \
    GENTS_LEAN_CACHE_ROOT="$cold_cache" "$script" "$reuse_checkout"
[[ ! -s "$scratch/reuse-lake.log" ]]
[[ "$(readlink "$reuse_checkout/crates/gents/proofs/.lake/packages")" == "$cold_link" ]]

different_checkout="$scratch/different-checkout"
write_proofs "$different_checkout" '[{"name":"mathlib"}]'
FAKE_LAKE_LOG="$scratch/different-lake.log" PATH="$scratch/fake-bin:$PATH" \
    GENTS_LEAN_CACHE_ROOT="$cold_cache" "$script" "$different_checkout"
[[ -s "$scratch/different-lake.log" ]]
different_link="$(readlink "$different_checkout/crates/gents/proofs/.lake/packages")"
[[ "$different_link" != "$cold_link" ]]
