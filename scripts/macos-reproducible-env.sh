#!/usr/bin/env bash
set -euo pipefail

# Configure deterministic environment variables for macOS arm64 release builds.
# Preserves `.cargo/config.toml`'s ARMv8 crypto cfgs when setting
# `CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS`, refuses inherited `RUSTFLAGS`
# or `CARGO_ENCODED_RUSTFLAGS` that would silently override target flags, pins
# Apple's `/usr/bin/clang` linker without touching `scripts/macos-clang-lld.sh`,
# remaps Rust and C/C++ build paths, and pins `MACOSX_DEPLOYMENT_TARGET`,
# `ZERO_AR_DATE`, and `SOURCE_DATE_EPOCH`.

usage() {
  cat <<'EOF'
Usage: macos-reproducible-env.sh [options] [--exec <command> [args...]]

Options:
  --workspace-root PATH   Workspace root directory (default: repo root)
  --target-dir PATH       Cargo target directory (default: $CARGO_TARGET_DIR or <workspace>/target)
  --cargo-home PATH       Cargo home directory (default: $CARGO_HOME or $HOME/.cargo)
  --github-env PATH       Append exported environment variables to a GitHub Actions env file
  --print-provenance PATH Write toolchain/build provenance JSON to PATH
  --append-link-args      Append deterministic macOS link args (-Wl,-no_exported_symbols,
                          -Wl,-reproducible) to --exec (requires --exec)
  --exec                  Execute the remaining arguments under the configured environment
EOF
}

workspace_root=""
target_dir="${CARGO_TARGET_DIR:-}"
cargo_home="${CARGO_HOME:-${HOME}/.cargo}"
github_env_path=""
provenance_path=""
append_link_args="false"
exec_cmd=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --workspace-root)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      workspace_root="$2"
      shift 2
      ;;
    --target-dir)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      target_dir="$2"
      shift 2
      ;;
    --cargo-home)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      cargo_home="$2"
      shift 2
      ;;
    --github-env)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      github_env_path="$2"
      shift 2
      ;;
    --print-provenance)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      provenance_path="$2"
      shift 2
      ;;
    --append-link-args)
      append_link_args="true"
      shift
      ;;
    --exec)
      shift
      [[ $# -ge 1 ]] || { echo "error: --exec requires a command" >&2; exit 2; }
      exec_cmd=("$@")
      break
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "${append_link_args}" == "true" && ${#exec_cmd[@]} -eq 0 ]]; then
  echo "error: --append-link-args requires --exec" >&2
  exit 2
fi

if [[ -n "${RUSTFLAGS:-}" || -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
  echo "error: RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS take precedence over CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS in Cargo; unset them before running macos-reproducible-env.sh" >&2
  exit 1
fi

canonical_dir() {
  local raw="$1"
  local create_if_missing="$2"
  if [[ ! -d "${raw}" ]]; then
    if [[ "${create_if_missing}" == "true" ]]; then
      mkdir -p "${raw}"
    else
      echo "error: directory does not exist: ${raw}" >&2
      exit 1
    fi
  fi
  (cd "${raw}" && pwd -P)
}

reject_unsafe_path_chars() {
  local label="$1"
  local value="$2"
  if [[ "${value}" =~ [[:space:],=] ]]; then
    echo "error: ${label} contains whitespace, ',', or '=', which breaks RUSTFLAGS/CFLAGS prefix-map tokenization: ${value}" >&2
    exit 1
  fi
}

append_tokens_unique() {
  local existing="$1"
  shift
  local result="${existing}"
  local token word found
  for token in "$@"; do
    found="false"
    for word in ${result}; do
      if [[ "${word}" == "${token}" ]]; then
        found="true"
        break
      fi
    done
    if [[ "${found}" == "false" ]]; then
      if [[ -n "${result}" ]]; then
        result="${result} ${token}"
      else
        result="${token}"
      fi
    fi
  done
  printf '%s' "${result}"
}

append_cfg_if_missing() {
  local existing="$1"
  local cfg_name="$2"
  local prev="" word found="false"
  for word in ${existing}; do
    if [[ "${word}" == "--cfg=${cfg_name}" ]] || [[ "${prev}" == "--cfg" && "${word}" == "${cfg_name}" ]]; then
      found="true"
      break
    fi
    prev="${word}"
  done
  if [[ "${found}" == "true" ]]; then
    printf '%s' "${existing}"
  elif [[ -n "${existing}" ]]; then
    printf '%s --cfg %s' "${existing}" "${cfg_name}"
  else
    printf -- '--cfg %s' "${cfg_name}"
  fi
}

if [[ -z "${workspace_root}" ]]; then
  workspace_root="$(cd "$(dirname "$0")/.." && pwd -P)"
else
  workspace_root="$(canonical_dir "${workspace_root}" false)"
fi

if [[ -z "${target_dir}" ]]; then
  target_dir="${workspace_root}/target"
fi
target_dir="$(canonical_dir "${target_dir}" true)"
cargo_home="$(canonical_dir "${cargo_home}" true)"
rust_sysroot="$(rustc --print sysroot)"
rust_sysroot="$(canonical_dir "${rust_sysroot}" false)"

reject_unsafe_path_chars "workspace root" "${workspace_root}"
reject_unsafe_path_chars "CARGO_TARGET_DIR" "${target_dir}"
reject_unsafe_path_chars "CARGO_HOME" "${cargo_home}"
reject_unsafe_path_chars "rustc sysroot" "${rust_sysroot}"

read_cargo_config_rustflags() {
  local config_path="${workspace_root}/.cargo/config.toml"
  [[ -f "${config_path}" ]] || return 0
  python3 - "${config_path}" <<'PY'
import sys, tomllib
from pathlib import Path

doc = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
flags = doc.get("target", {}).get("aarch64-apple-darwin", {}).get("rustflags", [])
if not isinstance(flags, list) or not all(isinstance(f, str) for f in flags):
    sys.exit("error: [target.aarch64-apple-darwin].rustflags in .cargo/config.toml must be a list of strings")
for flag in flags:
    if any(ch.isspace() for ch in flag):
        sys.exit(f"error: .cargo/config.toml rustflag contains whitespace: {flag!r}")
    print(flag)
PY
}

rustflags="${CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS:-}"
# Setting CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS replaces
# `.cargo/config.toml`'s `[target.aarch64-apple-darwin].rustflags`, so derive
# and preserve its flags directly from `.cargo/config.toml`.
config_rustflags_raw="$(read_cargo_config_rustflags)"
config_rustflags=()
while IFS= read -r line; do
  [[ -n "${line}" ]] && config_rustflags+=("${line}")
done <<< "${config_rustflags_raw}"

if [[ ${#config_rustflags[@]} -gt 0 ]]; then
  idx=0
  while [[ ${idx} -lt ${#config_rustflags[@]} ]]; do
    tok="${config_rustflags[${idx}]}"
    if [[ "${tok}" == "--cfg" && $((idx + 1)) -lt ${#config_rustflags[@]} ]]; then
      rustflags="$(append_cfg_if_missing "${rustflags}" "${config_rustflags[$((idx + 1))]}")"
      idx=$((idx + 2))
    else
      rustflags="$(append_tokens_unique "${rustflags}" "${tok}")"
      idx=$((idx + 1))
    fi
  done
fi

rustflags="$(append_tokens_unique "${rustflags}" \
  "--remap-path-prefix=${cargo_home}=/cargo" \
  "--remap-path-prefix=${workspace_root}=/gents" \
  "--remap-path-prefix=${target_dir}=/target" \
  "--remap-path-prefix=${rust_sysroot}=/rustc")"

c_prefix_flags=(
  "-ffile-prefix-map=${cargo_home}=/cargo"
  "-ffile-prefix-map=${workspace_root}=/gents"
  "-ffile-prefix-map=${target_dir}=/target"
)
cflags="$(append_tokens_unique "${CFLAGS:-}" "${c_prefix_flags[@]}")"
cxxflags="$(append_tokens_unique "${CXXFLAGS:-}" "${c_prefix_flags[@]}")"

deployment_target="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
linker_path="/usr/bin/clang"

source_date_epoch="${SOURCE_DATE_EPOCH:-}"
if [[ -z "${source_date_epoch}" ]]; then
  commit_ref="${GENTS_BUILD_GIT_SHA:-HEAD}"
  if ! source_date_epoch="$(git -C "${workspace_root}" log -1 --format=%ct "${commit_ref}" 2>/dev/null)" || [[ -z "${source_date_epoch}" ]]; then
    echo "error: SOURCE_DATE_EPOCH is unset and commit timestamp could not be read from git for ${commit_ref}; pass SOURCE_DATE_EPOCH explicitly" >&2
    exit 1
  fi
fi
if [[ ! "${source_date_epoch}" =~ ^[0-9]+$ ]]; then
  echo "error: SOURCE_DATE_EPOCH must be a non-negative integer, got: ${source_date_epoch}" >&2
  exit 1
fi

export CARGO_HOME="${cargo_home}"
export CARGO_TARGET_DIR="${target_dir}"
export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="${linker_path}"
export CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS="${rustflags}"
export CFLAGS="${cflags}"
export CXXFLAGS="${cxxflags}"
export MACOSX_DEPLOYMENT_TARGET="${deployment_target}"
export SOURCE_DATE_EPOCH="${source_date_epoch}"
export ZERO_AR_DATE="1"

if [[ -n "${github_env_path}" ]]; then
  {
    printf 'CARGO_HOME=%s\n' "${CARGO_HOME}"
    printf 'CARGO_TARGET_DIR=%s\n' "${CARGO_TARGET_DIR}"
    printf 'CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=%s\n' "${CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER}"
    printf 'CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS=%s\n' "${CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS}"
    printf 'CFLAGS=%s\n' "${CFLAGS}"
    printf 'CXXFLAGS=%s\n' "${CXXFLAGS}"
    printf 'MACOSX_DEPLOYMENT_TARGET=%s\n' "${MACOSX_DEPLOYMENT_TARGET}"
    printf 'SOURCE_DATE_EPOCH=%s\n' "${SOURCE_DATE_EPOCH}"
    printf 'ZERO_AR_DATE=%s\n' "${ZERO_AR_DATE}"
  } >> "${github_env_path}"
fi

if [[ -n "${provenance_path}" ]]; then
  mkdir -p "$(dirname "${provenance_path}")"
  python3 - "${provenance_path}" "${workspace_root}" <<'PY'
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

def capture(cmd):
    try:
        out = subprocess.check_output(cmd, stderr=subprocess.STDOUT, text=True)
        return out.strip()
    except (OSError, subprocess.CalledProcessError):
        return ""

def file_sha256(path: Path) -> str:
    if not path.is_file():
        return ""
    return hashlib.sha256(path.read_bytes()).hexdigest()

workspace = Path(sys.argv[2])
core_packs_dir = Path(os.environ.get("GENTS_CORE_PACKS_DIR") or (workspace / "target" / "core-packs"))
if not core_packs_dir.is_absolute():
    core_packs_dir = (workspace / "crates" / "gents-core-packs" / core_packs_dir).resolve()

rustc_vv = capture(["rustc", "-Vv"])
clang_version = capture(["/usr/bin/clang", "--version"]).splitlines()
ld_version = capture(["/usr/bin/ld", "-v"]).splitlines()
sdk_version = capture(["xcrun", "--sdk", "macosx", "--show-sdk-version"])
sdk_build = capture(["xcrun", "--sdk", "macosx", "--show-sdk-build-version"])

doc = {
    "schema_version": 1,
    "target": "aarch64-apple-darwin",
    "linker": os.environ["CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER"],
    "macosx_deployment_target": os.environ["MACOSX_DEPLOYMENT_TARGET"],
    "source_date_epoch": os.environ["SOURCE_DATE_EPOCH"],
    "zero_ar_date": os.environ["ZERO_AR_DATE"],
    "rustc_version": rustc_vv.splitlines()[0] if rustc_vv else "",
    "clang_version": clang_version[0] if clang_version else "",
    "ld_version": ld_version[0] if ld_version else "",
    "macos_sdk_version": sdk_version,
    "macos_sdk_build_version": sdk_build,
    "cargo_lock_sha256": file_sha256(workspace / "Cargo.lock"),
    "require_core_packs": os.environ.get("GENTS_REQUIRE_CORE_PACKS", "") == "1",
    "core_packs_checksums_sha256": file_sha256(core_packs_dir / "SHA256SUMS-core-packs.txt"),
    "git_sha": os.environ.get("GENTS_BUILD_GIT_SHA", ""),
    "git_ref": os.environ.get("GENTS_BUILD_GIT_REF", ""),
    "git_tag": os.environ.get("GENTS_BUILD_GIT_TAG", ""),
    "git_dirty": os.environ.get("GENTS_BUILD_GIT_DIRTY", ""),
}
Path(sys.argv[1]).write_text(json.dumps(doc, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
fi

if [[ ${#exec_cmd[@]} -gt 0 ]]; then
  if [[ "${append_link_args}" == "true" ]]; then
    exec_cmd+=(
      "-C" "link-arg=-Wl,-no_exported_symbols"
      "-C" "link-arg=-Wl,-reproducible"
    )
  fi
  exec "${exec_cmd[@]}"
fi
