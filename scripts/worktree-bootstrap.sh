#!/bin/sh
set -eu

branch="${1:?usage: worktree-bootstrap.sh <branch> [dest-dir] [base-ref]}"
repo_root="$(git rev-parse --show-toplevel)"

slug="$(printf '%s' "$branch" | sed -E 's#^(fix|feat|feature|docs|perf|chore|agent)/##; s#/#-#g')"
dest="${2:-${WORKTREE_DIR:-"$(dirname "$repo_root")/gents-$slug"}}"
base="${3:-${WORKTREE_BASE:-HEAD}}"

if [ -e "$dest" ]; then
    echo "error: destination $dest already exists" >&2
    exit 1
fi

if git show-ref --verify --quiet "refs/heads/$branch"; then
    git worktree add "$dest" "$branch"
elif git show-ref --verify --quiet "refs/remotes/origin/$branch"; then
    git worktree add -b "$branch" "$dest" "origin/$branch"
else
    git worktree add -b "$branch" "$dest" "$base"
fi

for pid in $(pgrep -x cargo 2>/dev/null || true); do
    cwd="$(lsof -a -p "$pid" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p')"
    if [ "$cwd" = "$repo_root" ]; then
        echo "warning: cargo (pid $pid) is building in $repo_root; cloned artifacts it is mid-writing will just recompile" >&2
    fi
done

script_dir="$(CDPATH='' cd -- "$(dirname "$0")" && pwd)"
if [ -d "$repo_root/target" ]; then
    echo "cloning cargo target/ ..."
    "$script_dir/clone-tree.sh" "$repo_root/target" "$dest/target" "cargo target/"
else
    echo "skip: no cargo target/ to clone ($repo_root/target)"
fi
if [ -d "$dest/target" ]; then
    find "$dest/target" -type d \( -name deps -o -name build -o -name incremental \) -prune -o \
        -type d -name .fingerprint -prune -exec sh -c '
            for fingerprint do
                profile="${fingerprint%/.fingerprint}"
                rm -rf "$profile/incremental"
                # CMake embeds absolute build paths. Removing its run fingerprint
                # makes Cargo regenerate the output in this worktree.
                for output in "$profile"/build/*/out; do
                    [ -d "$output" ] || continue
                    build="${output%/out}"
                    owner="${build##*/}"
                    [ -d "$fingerprint/$owner" ] || continue
                    [ -n "$(find "$output" -type f -name CMakeCache.txt -print -quit)" ] || continue
                    rm -rf "$build" "$fingerprint/$owner"
                done
            done
        ' sh {} +
fi

"$script_dir/provision-lean-packages.sh" --source-root "$repo_root" --allow-missing-lake "$dest"

echo
echo "worktree ready: $dest (branch $branch)"
df -h "$dest" | tail -1 | awk '{print "disk: " $4 " free (" $5 " used)"}'
