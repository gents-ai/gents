#!/usr/bin/env bash
set -euo pipefail

# A Command Line Tools update repointed the default SDK to MacOSX27.2.sdk.
# Two different SDK resolutions disagree about it, and both fail:
#
#   xcrun --show-sdk-path                -> CLT 27.2 SDK   (what cc-rs asks for)
#   xcrun --sdk macosx --show-sdk-path   -> Xcode-beta 26.4 SDK
#
# The 27.2 SDK's libSystem.B.tbd declares arm64e.x1-macos targets that neither
# linker on the runner understands:
#   - Xcode-beta 26.4's ld-1266.5: `ld: tapi error: malformed file`
#   - rust-lld (forced by .cargo/config.toml via scripts/macos-clang-lld.sh):
#     `rust-lld: error: could not load TAPI file ... unknown target`
#
# So the SDK must match the linker that actually runs, not the newest one on
# disk. Pin SDKROOT to the macOS SDK of the selected developer directory
# (`xcode-select -p`, i.e. the toolchain the linker comes from) and export it,
# so cc-rs crates and the C fixtures the tests spawn with /usr/bin/cc all
# resolve the same readable SDK.
#
# A job that needs a different toolchain (xcodebuild) must select it in that
# step.

developer_dir="${GENTS_DEVELOPER_DIR:-}"
if [[ -z "${developer_dir}" ]]; then
  if ! command -v xcode-select >/dev/null 2>&1; then
    echo "::error::xcode-select is missing; cannot resolve the active developer directory."
    exit 1
  fi
  developer_dir="$(xcode-select -p)"
fi
probe_cc="${GENTS_PROBE_CC:-/usr/bin/cc}"

if [[ -z "${developer_dir}" || ! -d "${developer_dir}" ]]; then
  echo "::error::Developer directory not found: '${developer_dir}'."
  exit 1
fi
if ! command -v xcrun >/dev/null 2>&1; then
  echo "::error::xcrun is missing; cannot resolve the macOS SDK."
  exit 1
fi

has_ios_sdk() {
  local sdk
  sdk="$(DEVELOPER_DIR="$1" xcrun --sdk iphonesimulator --show-sdk-path 2>/dev/null)" &&
    [[ -n "${sdk}" && -d "${sdk}" ]]
}

if [[ "${GENTS_REQUIRE_IOS_SDK:-}" == "1" ]] && ! has_ios_sdk "${developer_dir}"; then
  if [[ -z "${GENTS_DEVELOPER_DIR:-}" ]]; then
    for app in "${GENTS_XCODE_APPLICATIONS_DIR:-/Applications}"/Xcode.app \
      "${GENTS_XCODE_APPLICATIONS_DIR:-/Applications}"/Xcode*.app; do
      candidate="${app}/Contents/Developer"
      if [[ -d "${candidate}" && "${candidate}" != "${developer_dir}" ]] && has_ios_sdk "${candidate}"; then
        developer_dir="${candidate}"
        break
      fi
    done
  fi
  if ! has_ios_sdk "${developer_dir}"; then
    echo "::error::No iOS simulator SDK under ${developer_dir}. Select an Xcode installation with the iOS platform."
    exit 1
  fi
fi

export DEVELOPER_DIR="${developer_dir}"
sdk_path="$(DEVELOPER_DIR="${developer_dir}" xcrun --sdk macosx --show-sdk-path)"
if [[ -z "${sdk_path}" || ! -d "${sdk_path}" ]]; then
  echo "::error::xcrun reported no macOS SDK under ${developer_dir} (got '${sdk_path}')."
  exit 1
fi
export SDKROOT="${sdk_path}"

# The failing tests compile a C fixture with /usr/bin/cc and inherit this
# environment. Prove that exact path links here, so a broken toolchain fails in
# seconds with the compiler's own words instead of 17 minutes into a suite.
probe_dir="$(mktemp -d)"
trap 'rm -rf "${probe_dir}"' EXIT
printf 'int main(void) { return 0; }\n' > "${probe_dir}/probe.c"
if ! probe_output="$("${probe_cc}" "${probe_dir}/probe.c" -o "${probe_dir}/probe" 2>&1)"; then
  echo "::error::${probe_cc} cannot link with DEVELOPER_DIR=${developer_dir} SDKROOT=${sdk_path}:"
  printf '%s\n' "${probe_output}"
  exit 1
fi

# The C probe above only proves /usr/bin/cc links. Rust does not link through
# /usr/bin/cc: .cargo/config.toml routes every macOS Rust link through
# scripts/macos-clang-lld.sh, which prefers ld64.lld. A rust-lld/SDK mismatch
# therefore passes the C probe and only surfaces ~15 minutes into a suite, so
# link a real Rust binary through the same Cargo configuration CI uses.
if [[ "${GENTS_SKIP_CARGO_PROBE:-}" != "1" ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "::error::cargo is missing; cannot probe the Rust link path."
    exit 1
  fi
  probe_crate="${probe_dir}/cargo-probe"
  mkdir -p "${probe_crate}/src"
  printf '[package]\nname = "cargo-probe"\nversion = "0.0.0"\nedition = "2021"\n\n[[bin]]\nname = "cargo-probe"\npath = "src/main.rs"\n' \
    > "${probe_crate}/Cargo.toml"
  printf 'fn main() { println!("probe"); }\n' > "${probe_crate}/src/main.rs"
  # Run from the repository root so .cargo/config.toml (the linker wrapper and
  # its rustflags) applies exactly as it does to the real build.
  #
  # The compiler wrapper is cleared for the probe. The job sets
  # RUSTC_WRAPPER=sccache, which is not on PATH this early, and a missing
  # wrapper fails the probe with "could not execute process `sccache ... rustc
  # -vV`" — a cache problem masquerading as a linker problem. The wrapper has
  # no bearing on whether the linker can read the SDK, which is what this probe
  # is for.
  #
  # Both forms are cleared because they are not equivalent: `env -u` removes
  # the environment variable, but a `build.rustc-wrapper` in a cargo config
  # file survives it, and the runner has one. `--config` overrides the config
  # file; the empty environment variable covers the variable.
  if ! probe_output="$(cd "${GITHUB_WORKSPACE:-.}" && env RUSTC_WRAPPER= cargo run --quiet \
      --config 'build.rustc-wrapper=""' \
      --manifest-path "${probe_crate}/Cargo.toml" --target-dir "${probe_dir}/target" 2>&1)"; then
    echo "::error::cargo cannot link a Rust binary with DEVELOPER_DIR=${developer_dir} SDKROOT=${sdk_path}:"
    printf '%s\n' "${probe_output}"
    exit 1
  fi
fi

echo "Selected toolchain: DEVELOPER_DIR=${developer_dir} SDKROOT=${sdk_path}"
if [[ -n "${GITHUB_ENV:-}" ]]; then
  {
    echo "DEVELOPER_DIR=${developer_dir}"
    echo "SDKROOT=${sdk_path}"
  } >> "${GITHUB_ENV}"
fi
