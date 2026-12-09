#!/usr/bin/env bash
set -euo pipefail

mode="${1:-run}"
if [[ $# -gt 1 || ( "${mode}" != build && "${mode}" != run ) ]]; then
  echo "usage: $0 [build|run]" >&2
  exit 2
fi

profile="${PROFILE:-test}"

# Build only the runtime binaries from gents-cli/gents-media-host (without
# pulling gents-cli's dev-dependencies into the feature graph), and build
# gents-client-host's integration test separately so it shares the same
# dependency graph as the macOS-only gents-client-host tests.
cargo build --profile "${profile}" -p gents-cli -p gents-client-host -p gents-media-host --bins
cargo build --profile "${profile}" -p gents-client-host --features runtime-e2e --test integration
if [[ "${mode}" == run ]]; then
  cargo test --profile "${profile}" -p gents-client-host --features runtime-e2e --test integration -- runtime:: --test-threads=1
fi
