#!/usr/bin/env bash
set -euo pipefail

wrapper_name=""
if [[ -n "${RUSTC_WRAPPER:-}" ]]; then
  wrapper_name="$(basename "${RUSTC_WRAPPER}")"
fi

if [[ "${wrapper_name}" == "kache" ]] || { [[ -z "${wrapper_name}" && "${GENTS_CI_COMPILER_CACHE:-}" == "kache" ]]; }; then
  kache_bin="kache"
  if [[ "${RUSTC_WRAPPER:-}" == /* && "${wrapper_name}" == "kache" ]]; then
    kache_bin="${RUSTC_WRAPPER}"
  fi
  if command -v "${kache_bin}" >/dev/null 2>&1; then
    "${kache_bin}" stats || true
  fi
  exit 0
fi

if [[ "${wrapper_name}" == "rustc-direct.sh" && "${GENTS_CI_COMPILER_CACHE:-}" == "kache" ]]; then
  echo "Compiler cache disabled for this job (${RUSTC_WRAPPER})."
  exit 0
fi

# The setup step points RUSTC_WRAPPER at the sccache that speaks to this
# host's server; an older one on PATH would start a server of its own.
sccache_bin="sccache"
if [[ "${RUSTC_WRAPPER:-}" == /* && "${wrapper_name}" == "sccache" ]]; then
  sccache_bin="${RUSTC_WRAPPER}"
fi
if command -v "${sccache_bin}" >/dev/null 2>&1; then
  "${sccache_bin}" --show-stats || true
fi

if [[ -n "${SCCACHE_ERROR_LOG:-}" && -f "${SCCACHE_ERROR_LOG}" ]]; then
  echo "::group::sccache error log"
  cat "${SCCACHE_ERROR_LOG}"
  echo "::endgroup::"
fi
