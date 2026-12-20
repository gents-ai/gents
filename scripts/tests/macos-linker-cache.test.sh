#!/usr/bin/env bash
set -euo pipefail

[[ "$(uname -s)" = Darwin ]] || exit 0

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/gents-linker-test.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
source_root="$scratch/source tree"
destination="$scratch/destination tree"
mkdir -p "$source_root/"{.cargo,src,scripts/ci} "$scratch/dependency/src"
cp "$repo_root/.cargo/config.toml" "$source_root/.cargo/"
cp "$repo_root/rust-toolchain.toml" "$source_root/"
cp "$repo_root/scripts/macos-clang-lld.sh" "$source_root/scripts/"
cp "$repo_root/scripts/ci/macos_linker.py" "$source_root/scripts/ci/"
cat > "$source_root/Cargo.toml" <<'EOF'
[package]
name = "linker-cache-fixture"
version = "0.1.0"
edition = "2021"

[dependencies]
warm-dependency = { path = "../dependency" }

[profile.fast-dev]
inherits = "dev"
EOF
cat > "$scratch/dependency/Cargo.toml" <<'EOF'
[package]
name = "warm-dependency"
version = "0.1.0"
edition = "2021"
EOF
printf 'fn main() { assert_eq!(warm_dependency::value(), 7); }\n' > "$source_root/src/main.rs"
printf 'pub fn value() -> u8 { 7 }\n' > "$scratch/dependency/src/lib.rs"
printf 'target/\n' > "$source_root/.gitignore"

export LC_ALL=C RUSTC_WRAPPER='' CARGO_BUILD_JOBS=1
unset CARGO_TARGET_DIR CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER
cd "$source_root"
cargo generate-lockfile --offline
git init -q
git add .
git -c user.name=linker-cache-test -c user.email=fixture@example.invalid -c commit.gpgsign=false commit -qm fixture
build() {
    make -f "$repo_root/Makefile" build PROFILE=fast-dev CARGO='cargo --offline --locked -vv'
}
linker() {
    python3 scripts/ci/macos_linker.py python3 -c 'import os; print(os.environ["CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER"])'
}
first_linker="$(linker)"
[[ "$(stat -f '%Lp' "$first_linker")" = 500 ]]
build > "$scratch/warm.log" 2>&1
"$repo_root/scripts/worktree-bootstrap.sh" relocated "$destination"
cd "$destination"
[[ "$(linker)" = "$first_linker" ]]
build > "$scratch/cloned.log" 2>&1
grep -F 'Fresh warm-dependency' "$scratch/cloned.log"
./target/fast-dev/linker-cache-fixture

python3 - <<'PY'
from pathlib import Path
path = Path('scripts/macos-clang-lld.sh')
source = path.read_text()
anchor = 'set -euo pipefail\n'
assert source.count(anchor) == 1
path.write_text(source.replace(anchor, anchor + 'set -- "$@" -Wl,-dead_strip\n'))
PY
changed_linker="$(linker)"
[[ "$changed_linker" != "$first_linker" ]]
cmp scripts/macos-clang-lld.sh "$changed_linker"
build > "$scratch/changed.log" 2>&1
grep -F 'Dirty warm-dependency' "$scratch/changed.log" | grep -F 'the config settings changed'
./target/fast-dev/linker-cache-fixture

CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=arm-override \
CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER=intel-override \
python3 scripts/ci/macos_linker.py python3 - <<'PY'
import os
assert os.environ['CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER'] == 'arm-override'
assert os.environ['CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER'] == 'intel-override'
PY
cargo build --offline --locked --profile fast-dev > "$scratch/direct.log" 2>&1
./target/fast-dev/linker-cache-fixture

# Two independent checkouts sharing GENTS_LINKER_CACHE_DIR emit the same -C linker path.
shared_cache="$scratch/shared-linker-cache"
other_repo="$scratch/other-repo"
mkdir -p "$other_repo/scripts/ci"
cp "$repo_root/scripts/macos-clang-lld.sh" "$other_repo/scripts/"
cp "$repo_root/scripts/ci/macos_linker.py" "$other_repo/scripts/ci/"
(cd "$other_repo" && git init -q)
shared_a="$(cd "$source_root" && GENTS_LINKER_CACHE_DIR="$shared_cache" linker)"
shared_b="$(cd "$other_repo" && GENTS_LINKER_CACHE_DIR="$shared_cache" linker)"
[[ "$shared_a" = "$shared_b" ]]
[[ "$shared_a" = "$shared_cache/"* ]]
[[ "$(stat -f '%Lp' "$shared_a")" = 500 ]]
