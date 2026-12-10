#!/usr/bin/env bash
set -euo pipefail

rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="$rustup_home" CARGO_HOME="$cargo_home"
export PATH="$cargo_home/bin:$PATH"
mkdir -p "$rustup_home"

# Serialize shared rustup installation across runner slots, like setup-elan.sh:
# flock on Linux, lockf on macOS.
if [[ "${GENTS_RUST_INSTALL_LOCKED:-0}" != "1" ]]; then
  script_dir="$(cd "$(dirname "$0")" && pwd)"
  lock_file="$rustup_home/.gents-install.lock"
  if command -v flock >/dev/null 2>&1; then
    exec flock "$lock_file" env GENTS_RUST_INSTALL_LOCKED=1 \
      "$script_dir/$(basename "$0")" "$@"
  elif command -v lockf >/dev/null 2>&1; then
    exec lockf -k "$lock_file" env GENTS_RUST_INSTALL_LOCKED=1 \
      "$script_dir/$(basename "$0")" "$@"
  fi
  echo "::error::Rust setup requires flock or lockf to serialize shared rustup installation."
  exit 1
fi

if ! command -v rustup >/dev/null 2>&1; then
  echo "::error::The self-hosted Rust runner must have rustup installed."
  exit 1
fi
workspace_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$workspace_root"
# Let rustup read channel, profile and components from rust-toolchain.toml;
# do not introduce another toolchain version list or change the global default.
unset RUSTUP_TOOLCHAIN
if ! rustup toolchain install --no-self-update; then
  channel="$(awk -F'"' '/^[[:space:]]*channel[[:space:]]*=/{print $2; exit}' "$workspace_root/rust-toolchain.toml")"
  if [[ -z "$channel" ]]; then
    exit 1
  fi
  echo "::warning::Reinstalling wedged rustup toolchain $channel after install conflict"
  rustup toolchain uninstall "$channel" || true
  rustup toolchain install --no-self-update
fi
# rustup's no-name install branch does not forward CLI target options.
rustup target add wasm32-unknown-unknown "$@"
active_toolchain="$(rustup show active-toolchain)"
active_toolchain="${active_toolchain%% *}"
if [[ -z "$active_toolchain" || "$active_toolchain" == *$'\n'* ]]; then
  echo "::error::rustup did not report one active toolchain."
  exit 1
fi
export RUSTUP_TOOLCHAIN="$active_toolchain"
rustc --version --verbose
cargo --version
if [[ -n "${GITHUB_PATH:-}" ]]; then
  echo "$cargo_home/bin" >> "$GITHUB_PATH"
fi
if [[ -n "${GITHUB_ENV:-}" ]]; then
  echo "CARGO_HOME=$cargo_home" >> "$GITHUB_ENV"
  echo "RUSTUP_TOOLCHAIN=$active_toolchain" >> "$GITHUB_ENV"
fi
