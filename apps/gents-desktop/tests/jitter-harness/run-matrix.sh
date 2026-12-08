#!/usr/bin/env bash
# The older single-matrix jitter runner: the analyser's unit test, the self-checks, then every
# "jitter-matrix" test 5 times. run.sh is the per-cell runner. Run from Terminal, in the worktree:
#   bash tests/jitter-harness/run-matrix.sh
# Environment: JITTER_BROWSERS=all adds Chromium to WebKit; JITTER_BUILD=preview uses port 1422.
# Stops at the first failing step (set -eu, pipefail: a failing step is never hidden
# by tee). Run it with bash as above: its exit ends only that bash process, not your shell.
# Results: test-results/jitter-matrix/<stamp>.
set -eu
set -o pipefail

cd "$(dirname "$0")/../.."
APP_DIR="$PWD"
# the jitter specs are opt-in; this runner is how they are asked for
export JITTER_RUN=1

if [ -n "${JITTER_HEADED:-}" ] || [ -n "${JITTER_TURN:-}" ]; then
  echo "JITTER_HEADED and JITTER_TURN are not supported by this runner. Unset them and run again." >&2
  exit 2
fi

# one-time setup check: the workspace packages must be built
if ! ls ../../packages/*/dist >/dev/null 2>&1; then
  echo "packages/*/dist is missing. From the worktree root run: npm ci && npm run build:packages" >&2
  exit 2
fi

PORT="${DESKTOP_UI_E2E_PORT:-1421}"
if [ "${JITTER_BUILD:-dev}" = "preview" ]; then PORT="${DESKTOP_UI_E2E_PORT:-1422}"; fi
if lsof -nP -iTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1; then
  echo "port $PORT is busy: stop that server first (or set DESKTOP_UI_E2E_PORT)" >&2
  exit 2
fi

STAMP="$(date +%Y%m%d-%H%M%S)"
JITTER_OUT="${JITTER_OUT:-$APP_DIR/test-results/jitter-matrix/$STAMP}"
export JITTER_OUT
mkdir -p "$JITTER_OUT/runs"
export JITTER_COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "JITTER_OUT=$JITTER_OUT"
echo "JITTER_RUN=$JITTER_RUN"
echo "commit: $JITTER_COMMIT"
echo "playwright: $(npx playwright --version)"

PROJECTS="--project=webkit-desktop"
if [ "${JITTER_BROWSERS:-}" = "all" ]; then PROJECTS="--project=webkit-desktop --project=chromium-desktop"; fi
SPEC="tests/playwright/transcript-session-jitter-stream.spec.ts"

# step 1: self-check 5, the analyser's unit test (node, no browser); its outcome goes into selfchecks.json
echo "== self-check 5: analyser unit test"
set +e
npx vitest run tests/jitter-harness/analyze.test.ts 2>&1 | tee "$JITTER_OUT/vitest-analyze.log"
UNIT_STATUS=${PIPESTATUS[0]}
set -e
node -e '
const fs = require("fs");
const file = process.argv[1] + "/selfchecks.json";
const current = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, "utf8")) : {};
current["5-analyser-unit"] = { passed: process.argv[2] === "0", detail: "vitest tests/jitter-harness/analyze.test.ts" };
fs.writeFileSync(file, JSON.stringify(current, null, 2));
' "$JITTER_OUT" "$UNIT_STATUS"
if [ "$UNIT_STATUS" != "0" ]; then
  echo "self-check 5 failed: the matrix will not run" >&2
  exit 1
fi

# step 2: the self-checks (WebKit, one worker). Stops if any fail.
echo "== self-checks (Playwright)"
npx playwright test $SPEC $PROJECTS --grep "self-check" --workers=1 --reporter=list 2>&1 | tee "$JITTER_OUT/playwright-selfcheck.log"

if [ ! -f "$JITTER_OUT/selfchecks.json" ]; then
  echo "selfchecks.json was not written: the matrix will not run" >&2
  exit 1
fi
node -e '
const fs = require("fs");
const data = JSON.parse(fs.readFileSync(process.argv[1] + "/selfchecks.json", "utf8"));
const failed = Object.entries(data).filter(([, entry]) => !entry.passed).map(([name]) => name);
if (failed.length) { console.error("self-checks failed: " + failed.join(", ")); process.exit(1); }
console.log("self-checks passed: " + Object.keys(data).length + " recorded");
' "$JITTER_OUT"

# step 3: the matrix (5 repeats, one worker)
echo "== matrix"
# A failed cell must not stop the summary (otherwise summary.md is never written): keep the
# matrix's own exit status, write the summary regardless, and re-raise the status at the end.
set +e
npx playwright test $SPEC $PROJECTS --grep "jitter-matrix" --grep-invert "self-check" --repeat-each=5 --workers=1 --reporter=list 2>&1 | tee "$JITTER_OUT/playwright.log"
MATRIX_STATUS=${PIPESTATUS[0]}
set -e
echo "matrix exit status: $MATRIX_STATUS (a non-zero status means at least one cell failed; the summary is still written)"

# step 4: summary (Node only; reads the run files, runs no browser)
node tests/jitter-harness/summarize.mjs "$JITTER_OUT"

# step 5: where the results are
echo ""
echo "Results: $JITTER_OUT"
echo "  summary.md, summary.json, selfchecks.json, runs/*.jsonl, runs/*.analysis.json, playwright*.log"
open "$JITTER_OUT" 2>/dev/null || true

# the matrix's failure, if any, is reported last and kept as the exit status
if [ "$MATRIX_STATUS" != "0" ]; then
  echo "one or more matrix cells failed (exit $MATRIX_STATUS): see playwright.log and the error-context.md under test-results/playwright/" >&2
  exit "$MATRIX_STATUS"
fi
