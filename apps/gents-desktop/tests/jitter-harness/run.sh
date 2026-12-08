#!/usr/bin/env bash
# Runs the session-view jitter cells: the self-checks, then each cell of the selected matrix.
# Run from Terminal, in the worktree:
#   bash tests/jitter-harness/run.sh --list                  # the cell list; starts nothing
#   bash tests/jitter-harness/run.sh --subset headline       # the 13 headline cells
#   bash tests/jitter-harness/run.sh --subset all            # the small matrix (42 cells)
#   bash tests/jitter-harness/run.sh --cells <id,id,...>     # named cells (see --list for ids)
# Environment: JITTER_MATRIX=small|full (default small); JITTER_SEEDS (default 4); JITTER_REPEATS (default 3).
#
# Self-checks (each recorded in selfchecks.json; any false one stops the run, except as below):
#   self-check 5  the harness's own unit tests (vitest, no browser)
#   SC7  <group>  the emulated device scale factor, zoom and viewport took effect
#   SC8  <group>  scroll snapping grid: fractional scrollTop values written to a blank scroller read back
#                 on the 1/DSF device-pixel grid, i.e. the emulation is shown faithful (null, not
#                 judged, where no grid is expected: DSF 1 and the CSS-zoom arm)
#   SC8b <group>  fractional layout: heights of a fixed text block (informational, recorded as null)
#   SC10          headed versus headless (not run: recorded as null)
# A <group> is one emulation setting (arm, device scale factor, zoom, viewport) that several cells share.
#
# JITTER_ALLOW_UNFAITHFUL=1: run the cells even when SC8 (and only SC8) is false. SC8 itself is
# unchanged and still recorded as failed; every cell of a failed SC8 group carries
# "emulation not shown faithful (SC8 fail)" in its meta (the "emulation" field of the cell
# settings) and in its summary line.
# Any other false self-check still stops the run.
# The older single-matrix runner is run-matrix.sh.
#
# Scenarios (cell ids start with them): S1 streaming reply, S2 idle control (nothing streams; it
# measures the noise floor), S3 wheel scrolling, S4 typing, S5 scrolled back.
# A floor key names the cells that share one noise floor; its S2 cell is their idle control.
#
# Order: self-check 5, the Playwright self-checks, then for each floor key its idle control
# (S2) first, the floors from those runs (floors-cli.ts floors), then every other cell with those floors in its
# environment. Every Playwright invocation has its own --timeout and --global-timeout and ends by itself;
# nothing is cancelled from outside. Port 1421 (DESKTOP_UI_E2E_PORT) is checked before and after each
# invocation; a busy port stops the run and nothing is killed. Results: test-results/jitter-cells/<stamp>.
set -eu
set -o pipefail

cd "$(dirname "$0")/../.."
APP_DIR="$PWD"
# the jitter specs are opt-in; this runner is how they are asked for
export JITTER_RUN=1

MODE=run
SUBSET=all
CELLS=""
while [ $# -gt 0 ]; do
  case "$1" in
    --list) MODE=list ;;
    --subset) SUBSET="${2:?--subset needs all or headline}"; shift ;;
    --cells) CELLS="${2:?--cells needs cell ids, comma separated}"; shift ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done
case "$SUBSET" in all | headline) ;; *) echo "--subset is all or headline" >&2; exit 2 ;; esac

MATRIX="${JITTER_MATRIX:-small}"
SEEDS="${JITTER_SEEDS:-4}"
REPEATS="${JITTER_REPEATS:-3}"
SPEC="tests/playwright/transcript-session-jitter-stream.spec.ts"

# JITTER_HEADED, JITTER_TURN and the preview build are not supported by this runner and are refused
if [ -n "${JITTER_HEADED:-}" ] || [ -n "${JITTER_TURN:-}" ]; then
  echo "JITTER_HEADED and JITTER_TURN are not supported by this runner. Unset them and run again." >&2
  exit 2
fi
if [ "${JITTER_BUILD:-dev}" = "preview" ]; then
  echo "the preview build is not supported by this runner. Unset JITTER_BUILD and run again." >&2
  exit 2
fi

# the helper (floors-cli.ts) is bundled with the app's esbuild; the bundle starts nothing
CLI_DIR="$APP_DIR/test-results/jitter-cells/.cli"
mkdir -p "$CLI_DIR"
npx esbuild tests/jitter-harness/floors-cli.ts --bundle --platform=node --format=cjs --outfile="$CLI_DIR/floors-cli.cjs" --log-level=warning
cli() { node "$CLI_DIR/floors-cli.cjs" "$@"; }

if [ "$MODE" = "list" ]; then
  cli list --matrix "$MATRIX" --subset "$SUBSET" --cells "$CELLS"
  exit 0
fi

# the packages the app imports must be built (client, ui, operations, fleet, chat; tokens has no build)
if ! ls ../../packages/*/dist >/dev/null 2>&1; then
  echo "packages/*/dist is missing. From the worktree root run: npm ci, then npm run build in each of those packages" >&2
  exit 2
fi

# The CSS-zoom arm is in no matrix or subset; it only runs when selected by name (JITTER_ARM=css).
if [ "${JITTER_ARM:-}" = "css" ]; then
  echo "JITTER_ARM=css: the CSS-zoom arm is not faithful for this app; the real app uses native page zoom" >&2
fi

PORT="${DESKTOP_UI_E2E_PORT:-1421}"
check_port() {
  if lsof -nP -iTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1; then
    echo "port $PORT is busy $1: something is listening on it. Stop that process yourself (lsof -nP -iTCP:$PORT -sTCP:LISTEN shows it) and run again. This script kills nothing." >&2
    exit 3
  fi
}

STAMP="$(date +%Y%m%d-%H%M%S)"
JITTER_OUT="${JITTER_OUT:-$APP_DIR/test-results/jitter-cells/$STAMP}"
export JITTER_OUT
mkdir -p "$JITTER_OUT/runs" "$JITTER_OUT/floors"
export JITTER_COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
export JITTER_SEEDS="$SEEDS"
export JITTER_REPEATS="$REPEATS"
echo "JITTER_OUT=$JITTER_OUT"
echo "JITTER_RUN=$JITTER_RUN"
echo "commit: $JITTER_COMMIT"
echo "playwright: $(npx playwright --version)"

CELL_TSV="$JITTER_OUT/cells.tsv"
cli list --matrix "$MATRIX" --subset "$SUBSET" --cells "$CELLS" >"$CELL_TSV"
echo "cells: $(tail -1 "$CELL_TSV")"

# records one unit-level self-check into selfchecks.json (merged with the spec's own entries)
record_selfcheck() {
  node -e '
const fs = require("fs");
const file = process.argv[1] + "/selfchecks.json";
const current = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, "utf8")) : {};
current[process.argv[2]] = { passed: process.argv[3] === "0", detail: process.argv[4] };
fs.writeFileSync(file, JSON.stringify(current, null, 2));
' "$JITTER_OUT" "$1" "$2" "$3"
}

# one Playwright invocation: its own timeouts, one worker, port checked before and after
run_pw() { # $1 grep, $2 repeat count, $3 log name
  check_port "before a Playwright run"
  set +e
  npx playwright test "$SPEC" --project=webkit-desktop --grep "$1" --repeat-each="$2" \
    --workers=1 --timeout=600000 --global-timeout=5400000 --reporter=list 2>&1 | tee "$JITTER_OUT/$3"
  local status=${PIPESTATUS[0]}
  set -e
  check_port "after a Playwright run (the run's server should have stopped with it)"
  return "$status"
}

# step 1: self-check 5, the node unit tests of the harness (no browser)
echo "== self-check 5: harness unit tests (node, no browser)"
set +e
npx vitest run tests/jitter-harness/ 2>&1 | tee "$JITTER_OUT/vitest-jitter.log"
UNIT_STATUS=${PIPESTATUS[0]}
set -e
record_selfcheck "5-jitter-harness-unit" "$UNIT_STATUS" "vitest tests/jitter-harness/"
if [ "$UNIT_STATUS" != "0" ]; then
  echo "self-check 5 failed: the matrix will not run" >&2
  exit 1
fi

# step 2: the Playwright self-checks (SC7, SC8, SC8b, SC10). Stops if any is false (null = not run or informational).
echo "== self-checks (Playwright)"
run_pw "jitter-cell self-check" 1 "playwright-selfcheck.log" || true
if [ ! -f "$JITTER_OUT/selfchecks.json" ]; then
  echo "selfchecks.json was not written: the matrix will not run" >&2
  exit 1
fi
node -e '
const fs = require("fs");
const data = JSON.parse(fs.readFileSync(process.argv[1] + "/selfchecks.json", "utf8"));
const failed = Object.entries(data).filter(([, entry]) => entry.passed === false).map(([name]) => name);
const allow = process.argv[2] === "1";
const onlySc8 = failed.length > 0 && failed.every((name) => name.startsWith("SC8 "));
if (failed.length && !(allow && onlySc8)) { console.error("self-checks failed: " + failed.join(", ")); process.exit(1); }
if (failed.length) {
  /* SC8 false is overridden, not relaxed; the failed groups are written for the cells to read */
  const groups = failed.map((name) => name.slice("SC8 ".length));
  fs.writeFileSync(process.argv[1] + "/unfaithful-groups.txt", groups.join("\n") + "\n");
  console.error("JITTER_ALLOW_UNFAITHFUL=1: running with SC8 false in " + groups.join(", ") + ": those cells are marked \"emulation not shown faithful (SC8 fail)\"");
} else {
  fs.writeFileSync(process.argv[1] + "/unfaithful-groups.txt", "");
  console.log("self-checks: " + Object.keys(data).length + " recorded, none false");
}
' "$JITTER_OUT" "${JITTER_ALLOW_UNFAITHFUL:-}"
JITTER_UNFAITHFUL_GROUPS=""
if [ -f "$JITTER_OUT/unfaithful-groups.txt" ]; then
  JITTER_UNFAITHFUL_GROUPS="$(paste -sd, "$JITTER_OUT/unfaithful-groups.txt")"
fi
export JITTER_UNFAITHFUL_GROUPS

# the floor keys of the selected cells, each with its idle control (S2) or none
KEYS="$JITTER_OUT/keys.tsv"
cli keys --matrix "$MATRIX" --subset "$SUBSET" --cells "$CELLS" >"$KEYS"

# one cell: its floors (if its key's idle control has run) are its environment; repeats = seeds x repeats
run_cell() { # $1 cell id, $2 floor key
  local id="$1" key="$2" fname floors
  fname="$(printf '%s' "$key" | tr -c 'A-Za-z0-9._-' '_')"
  floors="$JITTER_OUT/floors/$fname.env"
  export JITTER_FOLLOW_FLOOR="0" JITTER_PAIR_NOISE_FLOOR="0"
  if [ -f "$floors" ]; then
    JITTER_FOLLOW_FLOOR="$(grep '^JITTER_FOLLOW_FLOOR=' "$floors" | cut -d= -f2)"
    JITTER_PAIR_NOISE_FLOOR="$(grep '^JITTER_PAIR_NOISE_FLOOR=' "$floors" | cut -d= -f2)"
    export JITTER_FOLLOW_FLOOR JITTER_PAIR_NOISE_FLOOR
  fi
  # the title ends with the id; escape the dots for the regex
  local pattern
  pattern=" jitter-cell $(printf '%s' "$id" | sed 's/\./\\./g')\$"
  run_pw "$pattern" "$((SEEDS * REPEATS))" "playwright-$id.log"
}

# step 3: each idle control first, then the floors from its runs
echo "== idle controls, then the floors"
while IFS=$'\t' read -r key control; do
  [ -z "${key:-}" ] && continue
  if [ "$control" = "none" ]; then
    echo "no idle control for $key: its floors are 0 (the cells say so in the summary)" >&2
  else
    echo "-- idle control $control ($key)"
    run_cell "$control" "$key" || echo "idle control $control had a failing run" >&2
  fi
  fname="$(printf '%s' "$key" | tr -c 'A-Za-z0-9._-' '_')"
  cli floors --runs "$JITTER_OUT/runs" --key "$key" >"$JITTER_OUT/floors/$fname.env"
  echo "floors $key: $(tr '\n' ' ' <"$JITTER_OUT/floors/$fname.env")"
done <"$KEYS"

# step 4: every other selected cell (the S2 cells ran in step 3)
echo "== matrix"
MATRIX_STATUS=0
while IFS=$'\t' read -r id scenario arm zoom rm viewport chunk key; do
  [ -z "${id:-}" ] && continue
  case "$id" in \#*) continue ;; esac
  if [ "$scenario" = "S2" ]; then continue; fi
  if ! run_cell "$id" "$key"; then
    MATRIX_STATUS=1
    echo "cell $id had a failing run (see playwright-$id.log)" >&2
  fi
done <"$CELL_TSV"

# step 5: the summary (node only; runs no browser). A failing cell does not stop it.
node tests/jitter-harness/summarize.mjs "$JITTER_OUT" || echo "summary failed (see the messages above)" >&2

echo ""
echo "Results: $JITTER_OUT"
echo "  cells.tsv, keys.tsv, selfchecks.json, floors/*.env, runs/*.jsonl, runs/*.analysis.json, playwright*.log"
if [ "$MATRIX_STATUS" != "0" ]; then
  echo "one or more cells had failing runs (exit 1): see the playwright-<cell>.log files" >&2
  exit 1
fi
