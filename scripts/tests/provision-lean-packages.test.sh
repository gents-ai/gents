#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
bootstrap="$repo_root/scripts/worktree-bootstrap.sh"
provision="$repo_root/scripts/provision-lean-packages.sh"

scratch="$(mktemp -d "${TMPDIR:-/tmp}/gents-lean-provision-test.XXXXXX")"
scratch="$(cd "$scratch" && pwd -P)"
trap 'rm -rf "$scratch"' EXIT

make_manifest() {
    local dir="$1"
    local rev="$2"
    mkdir -p "$dir/crates/gents/proofs"
    printf 'leanprover/lean4:v4.18.0\n' > "$dir/crates/gents/proofs/lean-toolchain"
    cat > "$dir/crates/gents/proofs/lake-manifest.json" <<EOF
{"version": "1.1.0",
 "packagesDir": ".lake/packages",
 "packages": [
   {"type": "git", "rev": "$rev", "name": "mathlib"},
   {"type": "git", "rev": "pw-$rev", "name": "proofwidgets"},
   {"type": "path", "dir": "../local", "name": "local_only"}
 ]}
EOF
}

populate_packages() {
    local proofs="$1"
    local rev="$2"
    local tag="$3"
    mkdir -p "$proofs/.lake/packages/mathlib/.git"
    mkdir -p "$proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib"
    mkdir -p "$proofs/.lake/packages/proofwidgets/.git"
    mkdir -p "$proofs/.lake/packages/proofwidgets/.lake/build/js"
    printf '%s\n' "$rev" > "$proofs/.lake/packages/mathlib/.git/HEAD"
    printf 'pw-%s\n' "$rev" > "$proofs/.lake/packages/proofwidgets/.git/HEAD"
    printf '%s\n' "$tag" > "$proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean"
    printf '{"trace":"%s"}\n' "$tag" > "$proofs/.lake/packages/proofwidgets/.lake/build/js/lake.trace"
}

source_repo="$scratch/source repo"
make_manifest "$source_repo" "rev-a"
git -C "$source_repo" init -q
git -C "$source_repo" config user.email provision-test@example.invalid
git -C "$source_repo" config user.name provision-test
printf 'crates/gents/proofs/.lake/\n' > "$source_repo/.gitignore"
git -C "$source_repo" add .
git -C "$source_repo" commit -qm "manifest rev-a"

# 1. Source checkout with matching manifest & revisions clones .lake and seeds shared cache.
populate_packages "$source_repo/crates/gents/proofs" "rev-a" "from-source"
mkdir -p "$source_repo/crates/gents/proofs/.lake/build"
printf 'source-build\n' > "$source_repo/crates/gents/proofs/.lake/build/marker.txt"

wt1="$scratch/wt from source"
(cd "$source_repo" && LAKE=/nonexistent-lake "$bootstrap" branch-source "$wt1")
[[ "$(cat "$wt1/crates/gents/proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean")" == "from-source" ]]
[[ "$(cat "$wt1/crates/gents/proofs/.lake/build/marker.txt")" == "source-build" ]]
printf 'wt1-build\n' > "$wt1/crates/gents/proofs/.lake/build/marker.txt"
[[ "$(cat "$source_repo/crates/gents/proofs/.lake/build/marker.txt")" == "source-build" ]]

# 2. Removing source_repo's .lake still provisions wt2 from the shared manifest-keyed cache.
rm -rf "$source_repo/crates/gents/proofs/.lake"
rm -rf "$wt1/crates/gents/proofs/.lake"
wt2="$scratch/wt from cache"
(cd "$source_repo" && LAKE=/nonexistent-lake "$bootstrap" branch-cache "$wt2")
[[ "$(cat "$wt2/crates/gents/proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean")" == "from-source" ]]
[[ ! -e "$wt2/crates/gents/proofs/.lake/build/marker.txt" ]]

# 3. Clearing the shared cache still provisions wt3 from a sibling worktree with matching revisions.
rm -rf "$source_repo/.git/gents-lean-packages"
wt3="$scratch/wt from sibling"
(cd "$source_repo" && LAKE=/nonexistent-lake "$bootstrap" branch-sibling "$wt3")
[[ "$(cat "$wt3/crates/gents/proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean")" == "from-source" ]]

# 4. Source checkout whose .git/HEAD is stale relative to updated lake-manifest.json
#    must fetch instead of cloning stale packages or seeding the shared cache with them.
git -C "$source_repo" checkout -q -b rev-b
make_manifest "$source_repo" "rev-b"
git -C "$source_repo" add crates/gents/proofs/lake-manifest.json
git -C "$source_repo" commit -qm "manifest rev-b"
populate_packages "$source_repo/crates/gents/proofs" "rev-a" "stale-rev-a"

lake_log="$scratch/lake-calls.log"
fake_lake="$scratch/fake-lake"
cat > "$fake_lake" <<EOF
#!/bin/sh
set -eu
printf '%s\n' "\$*" >> "$lake_log"
if [ "\$1" = "build" ] && [ "\$2" = "Cache.Main" ]; then
    mkdir -p .lake/packages/mathlib/Cache
    printf 'def main := pure ()\n' > .lake/packages/mathlib/Cache/Main.lean
    exit 0
fi
if [ "\$1" = "env" ] && [ "\$2" = "lean" ] && [ "\$3" = "--run" ]; then
    mkdir -p .lake/packages/mathlib/.git .lake/packages/mathlib/.lake/build/lib/lean/Mathlib
    mkdir -p .lake/packages/proofwidgets/.git .lake/packages/proofwidgets/.lake/build/js
    printf 'rev-b\n' > .lake/packages/mathlib/.git/HEAD
    printf 'pw-rev-b\n' > .lake/packages/proofwidgets/.git/HEAD
    printf 'from-fake-lake\n' > .lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean
    printf '{"trace":"fake"}\n' > .lake/packages/proofwidgets/.lake/build/js/lake.trace
    exit 0
fi
echo "unexpected lake args: \$*" >&2
exit 1
EOF
chmod +x "$fake_lake"

wt4="$scratch/wt cold fetch"
(cd "$source_repo" && LAKE="$fake_lake" "$bootstrap" branch-cold-1 "$wt4" rev-b)
[[ "$(cat "$wt4/crates/gents/proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean")" == "from-fake-lake" ]]
[[ "$(cat "$wt4/crates/gents/proofs/.lake/packages/mathlib/.git/HEAD")" == "rev-b" ]]
[[ "$(wc -l < "$lake_log" | tr -d ' ')" == "2" ]]
grep -Fx 'build Cache.Main' "$lake_log"
grep -Fx 'env lean --run .lake/packages/mathlib/Cache/Main.lean get' "$lake_log"

# Second worktree on rev-b reuses the shared cache seeded by the fresh fetch, not stale source_repo.
# A pre-existing unlocked .lock file (as left behind after SIGKILL) must not block provisioning.
: > "$source_repo/.git/gents-lean-packages/.lock"
rm -rf "$wt4/crates/gents/proofs/.lake"
wt5="$scratch/wt warm rev-b"
(cd "$source_repo" && LAKE=/nonexistent-lake "$bootstrap" branch-cold-2 "$wt5" rev-b)
[[ "$(cat "$wt5/crates/gents/proofs/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Marker.olean")" == "from-fake-lake" ]]
[[ "$(cat "$wt5/crates/gents/proofs/.lake/packages/mathlib/.git/HEAD")" == "rev-b" ]]
[[ "$(wc -l < "$lake_log" | tr -d ' ')" == "2" ]]

# 5. Missing lake warns and exits 0 with --allow-missing-lake, and fails cleanly without it.
rm -rf "$source_repo/.git/gents-lean-packages" "$source_repo/crates/gents/proofs/.lake" \
    "$wt4/crates/gents/proofs/.lake" "$wt5/crates/gents/proofs/.lake"
warn_out="$(LAKE=nonexistent-lake-bin "$provision" --allow-missing-lake "$wt5" 2>&1)"
[[ "$warn_out" == *"make lean-packages"* ]]

if err_out="$(LAKE=nonexistent-lake-bin "$provision" "$wt5" 2>&1)"; then
    echo "expected provision-lean-packages.sh to fail when lake is missing" >&2
    exit 1
fi
[[ "$err_out" == *"make lean-packages"* ]]
