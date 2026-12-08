#!/usr/bin/env bash
# Runs TLC on one model config with the pinned tools and prints its full
# output, counterexample included. `tla_check.py run --config <MC>` compares
# the result with the config's header instead. TLA_DIR names another spec
# directory; TLA_LIBRARY_DIRS adds absolute module directories, colon-separated,
# that TLC searches after its generated/.
set -euo pipefail
scripts="$(cd "$(dirname "$0")" && pwd)"
cd "${TLA_DIR:-$scripts/..}"

MODULE="${1:?usage: run-tlc.sh <module> [extra TLC args...]}"
shift

tools="$(python3 "$scripts/tla_check.py" install)"
JAVA="$(sed -n 's/^java: //p' <<<"$tools")"
JAR="$(sed -n 's/^tla2tools: //p' <<<"$tools")"
read -r -a JVM <<<"$(sed -n 's/^jvm: //p' <<<"$tools")"

mkdir -p states
exec "$JAVA" "${JVM[@]}" -DTLA-Library="$PWD/generated${TLA_LIBRARY_DIRS:+:$TLA_LIBRARY_DIRS}" -cp "$JAR" tlc2.TLC \
  -workers auto \
  -metadir states \
  "$@" \
  "$MODULE"
