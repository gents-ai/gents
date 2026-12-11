#!/usr/bin/env bash
# Runs TLC on one model config with the pinned tools and prints its full
# output, counterexample included. `tla_check.py run --config <MC>` compares
# the result with the config's header instead. TLC checks the module named
# after the config; where no such module exists, the config's `\* spec:` line
# names the spec and TLC runs it with `-config <cfg> <Spec>`. TLA_DIR names
# another spec directory; TLA_LIBRARY_DIRS adds absolute module directories,
# colon-separated, that TLC searches after its generated/.
set -euo pipefail
scripts="$(cd "$(dirname "$0")" && pwd)"
cd "${TLA_DIR:-$scripts/..}"

MODULE="${1:?usage: run-tlc.sh <module> [extra TLC args...]}"
shift

CONFIG=()
if [ ! -f "$MODULE.tla" ]; then
  if [ ! -f "$MODULE.cfg" ]; then
    echo "run-tlc.sh: neither $MODULE.tla nor $MODULE.cfg exists here" >&2
    exit 1
  fi
  BASE="$(sed -n 's/^\\\* spec: //p' "$MODULE.cfg")"
  if [ -z "$BASE" ] || [ ! -f "$BASE.tla" ]; then
    echo "run-tlc.sh: $MODULE.cfg names no existing spec on its '\\* spec:' line" >&2
    exit 1
  fi
  CONFIG=(-config "$MODULE.cfg")
  MODULE="$BASE"
fi

tools="$(python3 "$scripts/tla_check.py" install)"
JAVA="$(sed -n 's/^java: //p' <<<"$tools")"
JAR="$(sed -n 's/^tla2tools: //p' <<<"$tools")"
read -r -a JVM <<<"$(sed -n 's/^jvm: //p' <<<"$tools")"

mkdir -p states
exec "$JAVA" "${JVM[@]}" -DTLA-Library="$PWD/generated${TLA_LIBRARY_DIRS:+:$TLA_LIBRARY_DIRS}" -cp "$JAR" tlc2.TLC \
  -workers auto \
  -metadir states \
  "$@" \
  ${CONFIG[@]+"${CONFIG[@]}"} \
  "$MODULE"