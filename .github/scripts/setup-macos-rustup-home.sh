#!/usr/bin/env bash
set -euo pipefail

# Cargo fingerprints the toolchain by its path and modification time.

if [[ -z "${RUNNER_NAME:-}" ]]; then
  echo "::error::RUNNER_NAME must be set to isolate the Rust toolchain per runner process."
  exit 1
fi
if [[ -z "${RUNNER_TEMP:-}" ]]; then
  echo "::error::RUNNER_TEMP must be set; a job-scoped Rust toolchain is installed under it."
  exit 1
fi

if [[ "${GENTS_CI_KEEP_TARGET_TREE:-}" == "true" ]]; then
  sanitized="$(printf '%s' "${RUNNER_NAME}" | LC_ALL=C tr -c 'A-Za-z0-9._-' '_')"
  digest="$(printf '%s' "${RUNNER_NAME}" | shasum -a 256)"
  rustup_home="${GENTS_CI_RUSTUP_ROOT:-${HOME}/.cache/gents-rustup}/${sanitized}-${digest:0:8}"
  mkdir -p "${rustup_home}"
  echo "Keeping this runner's Rust toolchain in ${rustup_home}."
else
  rustup_home="$(mktemp -d "${RUNNER_TEMP}/rustup.XXXXXX")"
  echo "This ref's jobs keep nothing on the runner; installing the Rust toolchain in ${rustup_home}."
fi
echo "RUSTUP_HOME=${rustup_home}" >> "${GITHUB_ENV}"
