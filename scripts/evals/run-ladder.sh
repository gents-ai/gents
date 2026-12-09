#!/usr/bin/env bash
# Run native onboarding evals with a live browser or terminal view.
#
#   scripts/evals/run-ladder.sh [SUITE|all|list] [TRIALS] [CONCURRENCY]
#       [--backend TARGET | --target TARGET] [--trials N] [--concurrency N] [--suites-dir DIR]
#
# Defaults: 3 trials per case; 4 trials at once (floor(4 / PER_TRIAL) when
# GENTS_EVAL_PER_TRIAL is set); train + validation.
# The cap covers active trials across all runs, not every provider/background call.
# Held-out cases run only with GENTS_EVAL_SPLITS=held_out.
#
# GENTS_EVAL_TARGET: target file name (default workstation-1).
# GENTS_EVAL_TARGET_FILE: target JSON path; overrides scripts/evals/targets/TARGET.json.
# GENTS_EVAL_SUITES_DIR: the directory that holds the suites when --suites-dir is not given.
# GENTS_EVAL_SHARD: 1/2 or 2/2 splits the selected suites across two launchers.
# GENTS_EVAL_HOME / GENTS_EVAL_PORT: isolated home / optional fixed port.
# GENTS_EVAL_PER_TRIAL: concurrent calls per trial; unset, each trial's backend
#   leaves max_concurrent to the shipped default, as `gents init` writes it.
# GENTS_EVAL_REASONING overrides the target profile's reasoning_effort (defaulting to high), and GENTS_EVAL_TEMPERATURE defaults to 1.
#   Set GENTS_EVAL_TOP_P to override the provider's nucleus sampling default.
#   An empty temperature or top_p leaves that parameter to the provider.
# GENTS_EVAL_WATCH: auto, 1/web, tui or 0. Auto opens the browser in a terminal.
# GENTS_EVAL_WEB_PORT: local dashboard port (default 9495).
# GENTS_BIN: existing gents binary; otherwise builds this checkout.
# GENTS_EVAL_SHA: commit label for run ids when the tree has no .git.
# Every suite runs the Engineer this checkout's `gents init --engineer` makes, written by
#   `gents utils eval subject`, with the fixtures its suite.json declares; each trial
#   installs every core pack, so the binary must carry them (`make core-packs` first).
# GENTS_EVAL_SUBJECT: subject pack directory every selected suite runs instead; select
#   one suite to override only its subject.
# GENTS_EVAL_AGENT_MEMORY: default (shipped Engineer) or off (disable its built-in memory).
# GENTS_EVAL_DEFINITION_SOURCE: definition directory every selected suite applies.
# GENTS_EVAL_COMMAND_EXECUTION: off (default: no bash, no background processes) or
#   unrestricted (the bash and background processes init gives the Engineer), the mode
#   every subject's Engineer runs commands in; unrestricted holds only inside an
#   isolating container (scripts/evals/run-container.sh).
# Before the batch starts and after it ends, a block says how the launch differs from a
#   production node running the shipped Engineer (each run records it in report.json), or
#   one plain line when it does not.
# Suites are the suite.json files under the suites directory (scripts/evals/suites.py);
# its matrix.json, or else scripts/evals/matrix.json, holds the default list `all` runs.
set -euo pipefail

usage() { awk 'NR > 1 { if ($0 !~ /^#/) exit; sub(/^# ?/, ""); print }' "$0"; exit "${1:-2}"; }
POSITIONAL=()
TARGET=${GENTS_EVAL_TARGET:-workstation-1}
NAMED_TRIALS=
NAMED_CONCURRENCY=
while [ $# -gt 0 ]; do
  case "$1" in
    --backend|--target) [ $# -ge 2 ] || usage; TARGET=$2; shift 2 ;;
    --trials) [ $# -ge 2 ] || usage; NAMED_TRIALS=$2; shift 2 ;;
    --concurrency) [ $# -ge 2 ] || usage; NAMED_CONCURRENCY=$2; shift 2 ;;
    --suites-dir) [ $# -ge 2 ] || usage; export GENTS_EVAL_SUITES_DIR=$2; shift 2 ;;
    -h|--help) usage 0 ;;
    --*) usage ;;
    *) POSITIONAL+=("$1"); shift ;;
  esac
done
[ ${#POSITIONAL[@]} -le 3 ] || usage
SELECTION=${POSITIONAL[0]:-all}

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SUITES="$ROOT/scripts/evals/suites.py"
SHA=${GENTS_EVAL_SHA:-$(git -C "$ROOT" rev-parse --short HEAD)}
TRIALS=${NAMED_TRIALS:-${POSITIONAL[1]:-3}}
CONCURRENCY=${NAMED_CONCURRENCY:-${POSITIONAL[2]:-4}}
PER_TRIAL=${GENTS_EVAL_PER_TRIAL:-}
SPLITS=${GENTS_EVAL_SPLITS:-train validation}
EVAL_HOME=${GENTS_EVAL_HOME:-$HOME/gents-eval-homes/ladder-$SHA-$TARGET}
EVAL_HOME=$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$EVAL_HOME")
PORT_OVERRIDE=${GENTS_EVAL_PORT:-}
PORT=$(python3 - "$EVAL_HOME/runtime.json" "$PORT_OVERRIDE" "$TARGET" <<'PYPORT'
import json, pathlib, sys, urllib.parse
path, override, target = sys.argv[1:]
port = 9494 if target == "workstation-2" else 9493
try:
    url = urllib.parse.urlparse(json.loads(pathlib.Path(path).read_text())["graphql"])
    if url.hostname == "127.0.0.1" and url.port:
        port = url.port
except (OSError, ValueError, KeyError, TypeError):
    pass
if override:
    try:
        port = int(override)
    except ValueError:
        sys.exit("GENTS_EVAL_PORT must be an integer between 1 and 65535")
if not 1 <= port <= 65535:
    sys.exit("GENTS_EVAL_PORT must be between 1 and 65535")
print(port)
PYPORT
)
REASONING=${GENTS_EVAL_REASONING-}
TEMPERATURE=${GENTS_EVAL_TEMPERATURE-1.0}
TOP_P=${GENTS_EVAL_TOP_P-}
TARGET_FILE=${GENTS_EVAL_TARGET_FILE:-$ROOT/scripts/evals/targets/$TARGET.json}

if [ "$SELECTION" = list ]; then
  python3 "$SUITES" list "$TRIALS"
  exit 0
fi
COMMAND_EXECUTION=$(python3 "$SUITES" command-execution)
SELECTED=()
SELECTED_TEXT=$(python3 "$SUITES" select "$SELECTION" "${GENTS_EVAL_SHARD:-1/1}")
while IFS= read -r level; do [ -z "$level" ] || SELECTED+=("$level"); done <<< "$SELECTED_TEXT"
[ ${#SELECTED[@]} -gt 0 ] || { echo "no suites selected for $SELECTION and shard ${GENTS_EVAL_SHARD:-1/1}; use list" >&2; exit 2; }
for level in "${SELECTED[@]}"; do
  [[ "$level" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || { echo "suite id $level is not a plain name" >&2; exit 2; }
done
[[ "$TRIALS" =~ ^[1-9][0-9]*$ && "$CONCURRENCY" =~ ^[1-9][0-9]*$ ]] || usage
[[ -z "$PER_TRIAL" || "$PER_TRIAL" =~ ^[1-9][0-9]*$ ]] || usage
[ -f "$TARGET_FILE" ] || { echo "no target $TARGET_FILE" >&2; exit 2; }
[ "$PORT" != 9191 ] || { echo "port 9191 belongs to the desktop node; pick another GENTS_EVAL_PORT" >&2; exit 2; }
if [ -n "$PER_TRIAL" ]; then
  (( CONCURRENCY >= PER_TRIAL )) || { echo "CONCURRENCY must be at least GENTS_EVAL_PER_TRIAL" >&2; exit 2; }
  TRIAL_CONCURRENCY=$(( CONCURRENCY / PER_TRIAL ))
  PER_TRIAL_TEXT="$PER_TRIAL call(s) per trial"
  INIT_CONCURRENCY=(--max-concurrent "$PER_TRIAL")
else
  TRIAL_CONCURRENCY=$CONCURRENCY
  PER_TRIAL_TEXT="the backend default of calls per trial"
  INIT_CONCURRENCY=()
fi
python3 - "$SPLITS" <<'PYVALIDATESPLITS'
import sys
splits = sys.argv[1].split()
if not splits or len(splits) != len(set(splits)) or any(s not in {"train", "validation", "held_out"} for s in splits):
    sys.exit("GENTS_EVAL_SPLITS must contain distinct train, validation or held_out splits")
PYVALIDATESPLITS

BUILT_HERE=0
if [ -n "${GENTS_BIN:-}" ]; then
  GENTS=$GENTS_BIN
else
  BUILT_HERE=1
  echo "building gents at $SHA ..." >&2
  BUILD_SOURCE=$(git -C "$ROOT" rev-parse HEAD)
  BUILD_REF=$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)
  BUILD_DIRTY=false
  [ -z "$(git -C "$ROOT" status --porcelain --untracked-files=no)" ] || BUILD_DIRTY=true
  env -u GENTS_BUILD_GIT_TAG GENTS_BUILD_GIT_SHA="$BUILD_SOURCE" GENTS_BUILD_GIT_REF="$BUILD_REF" GENTS_BUILD_GIT_DIRTY="$BUILD_DIRTY" \
    cargo build --quiet --manifest-path "$ROOT/Cargo.toml" -p gents-cli --bin gents
  GENTS="$ROOT/target/debug/gents"
  BUILT_VERSION=$("$GENTS" runtime version)
  case "$BUILT_VERSION" in
    *"$BUILD_SOURCE"*) ;;
    *) echo "built binary does not match checkout $BUILD_SOURCE: $BUILT_VERSION" >&2; exit 1 ;;
  esac
fi

target_field() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]][0][sys.argv[3]])' "$TARGET_FILE" "$1" "$2"; }
ENDPOINT=$(target_field inference_backends endpoint)
MODEL=$(target_field inference_profiles model_name)

mkdir -p "$EVAL_HOME/work"
if [ ! -f "$EVAL_HOME/init.json" ]; then
  echo "initializing $EVAL_HOME ..." >&2
  (cd "$EVAL_HOME/work" && "$GENTS" init --home "$EVAL_HOME" --write --inference-url "$ENDPOINT" \
    --model-name "$MODEL" ${INIT_CONCURRENCY[@]+"${INIT_CONCURRENCY[@]}"} --tool-root "$EVAL_HOME/work" >/dev/null)
fi
DID=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["node_did"])' "$EVAL_HOME/init.json")

GRAPHQL="http://127.0.0.1:$PORT/api/v0/graphql"
served() {
  grep -qF "127.0.0.1:$PORT/" "$EVAL_HOME/runtime.json" 2>/dev/null &&
    "$GENTS" utils data query --home "$EVAL_HOME" --graphql "$GRAPHQL" --collection Node --field node_did 2>/dev/null |
      python3 -c 'import json,sys; d=json.load(sys.stdin); sys.exit(0 if any(r.get("node_did")==sys.argv[1] for r in d.get("results",[])) else 1)' "$DID" 2>/dev/null
}
if ! served; then
  if [ -z "$PORT_OVERRIDE" ]; then
    PORT=$(python3 - "$PORT" <<'PYFREE'
import socket, sys
with socket.socket() as listener:
    try:
        listener.bind(("127.0.0.1", int(sys.argv[1])))
    except OSError:
        listener.bind(("127.0.0.1", 0))
    print(listener.getsockname()[1])
PYFREE
)
    GRAPHQL="http://127.0.0.1:$PORT/api/v0/graphql"
  fi
  echo "serving $EVAL_HOME on $PORT (log $EVAL_HOME/server.log) ..." >&2
  (cd "$EVAL_HOME/work" && exec nohup "$GENTS" runtime server --home "$EVAL_HOME" --http-port "$PORT" \
    </dev/null >"$EVAL_HOME/server.log" 2>&1) &
  EVAL_SERVER_PID=$!
  echo "$EVAL_SERVER_PID" >"$EVAL_HOME/server.pid"
  disown
  for _ in $(seq 1 90); do
    served && break
    if ! kill -0 "$EVAL_SERVER_PID" 2>/dev/null; then
      echo "the eval server exited during startup:" >&2
      tail -n 20 "$EVAL_HOME/server.log" >&2
      exit 1
    fi
    sleep 2
  done
  served || { echo "the eval home did not become ready; see $EVAL_HOME/server.log" >&2; tail -n 20 "$EVAL_HOME/server.log" >&2; exit 1; }
fi

DEFAULT_AGENT_DID=$("$GENTS" utils data query --home "$EVAL_HOME" --graphql "$GRAPHQL" --collection DefaultAgentSelection --field node_did --field default_agent_did | python3 -c '
import json, sys
rows = [row for row in json.load(sys.stdin).get("results", []) if row.get("node_did") == sys.argv[1]]
if len(rows) != 1 or not isinstance(rows[0].get("default_agent_did"), str) or not rows[0]["default_agent_did"].strip():
    sys.exit("initialized node has no unambiguous default agent")
print(rows[0]["default_agent_did"])
' "$DID")

apply_config() {
  local output
  if output=$("$GENTS" config apply --root "$1" --bind-node-did home --home "$EVAL_HOME"); then
    return 0
  else
    printf '%s\n' "$output" >&2
    return 1
  fi
}

PROFILE_ID="$DID:default"
INFERENCE="$EVAL_HOME/inference-$TARGET"
EFFECTIVE_REASONING=$(python3 - "$TARGET_FILE" "$DID" "$PER_TRIAL" "$INFERENCE" "$REASONING" "$TEMPERATURE" "$TOP_P" "$DEFAULT_AGENT_DID" <<'PY'
import json, os, sys
target, did, per_trial, root, reasoning, temperature, top_p, default_agent = sys.argv[1:9]
t = json.load(open(target))
backend = dict(t["inference_backends"][0])
backend.update(backend_id=f"{did}:default", node_did=did, name="Default")
backend.pop("max_concurrent", None)
if per_trial:
    backend["max_concurrent"] = int(per_trial)
sampling = {"sampling_id": f"{did}:default-sampling", "node_did": did, "display_name": "Default"}
sampling.update({key: float(value) for key, value in [("temperature", temperature), ("top_p", top_p)] if value})
src_profile = t["inference_profiles"][0]
effective_reasoning = reasoning or src_profile.get("reasoning_effort") or "high"
profile = {"profile_id": f"{did}:default", "node_did": did, "display_name": "Default",
           "backend_id": backend["backend_id"], "model_name": src_profile["model_name"],
           "reasoning_effort": effective_reasoning, "sampling_id": sampling["sampling_id"],
           "execution_id": f"{did}:default-execution"}
if src_profile.get("replay_plaintext_reasoning") is not None:
    profile["replay_plaintext_reasoning"] = src_profile["replay_plaintext_reasoning"]
execution = {"execution_id": profile["execution_id"], "node_did": did, "display_name": "Default"}
os.makedirs(root, exist_ok=True)
json.dump({"manifest_version": 1, "name": "default_inference", "version": "0.1.0",
           "description": "Default inference configuration", "authors": ["gents-ai contributors"],
           "tags": [], "assets": ["pack_config.json"], "config": "pack_config.json"},
          open(f"{root}/manifest.json", "w"))
json.dump({"node": {"node_did": did}, "default_agent_selection": {"node_did": did, "default_agent_did": default_agent}, "inference_backends": [backend], "inference_sampling": [sampling],
           "inference_execution": [execution], "inference_profiles": [profile]}, open(f"{root}/pack_config.json", "w"), indent=2)
print(effective_reasoning)
PY
)
apply_config "$INFERENCE"
echo "profile $PROFILE_ID: $MODEL, reasoning $EFFECTIVE_REASONING, temperature ${TEMPERATURE:-target}, top_p ${TOP_P:-target}, $PER_TRIAL_TEXT" >&2

STAMP=$(python3 -c 'import datetime,uuid; print(datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d-%H%M%S-%f") + "-" + uuid.uuid4().hex[:8])')
PLAN="$EVAL_HOME/batch-$STAMP.json"
DIVERGENCES="$EVAL_HOME/divergences-$STAMP.json"
GENTS_BIN="$GENTS" GENTS_EVAL_BUILT=$BUILT_HERE python3 "$SUITES" launcher-divergences "$DIVERGENCES"
RECEIPTS=()
PLAN_DRAFT="$PLAN.tmp"
printf '{"runs":[]}\n' >"$PLAN_DRAFT"
WATCH=${GENTS_EVAL_WATCH:-auto}
if [ "$WATCH" = auto ]; then WATCH=0; [ ! -t 1 ] || WATCH=1; fi
if [ "$WATCH" = 1 ] || [ "$WATCH" = web ]; then
  WATCH=web
  WEB_PORT=${GENTS_EVAL_WEB_PORT:-9495}
  if ! python3 "$ROOT/scripts/evals/watch-web.py" --root "$(dirname "$EVAL_HOME")" --port "$WEB_PORT" --ensure --open; then
    echo "web viewer unavailable; opening the terminal watcher instead" >&2
    WATCH=tui
  fi
fi
mkdir -p "$EVAL_HOME/definitions"
DEFINITIONS=$(cd "$EVAL_HOME/definitions" && pwd -P)
for level in "${SELECTED[@]}"; do
  SUITE_DIRECTORY=$(python3 "$SUITES" field "$level" directory)
  DEFINITION_ID=$(python3 "$SUITES" field "$level" definition_id)
  DEFINITION="$DEFINITIONS/$level"
  [[ "$DEFINITION" != "$DEFINITIONS" && "$(cd "$(dirname "$DEFINITION")" && pwd -P)" == "$DEFINITIONS" ]] ||
    { echo "definition directory $DEFINITION is not directly under $DEFINITIONS" >&2; exit 2; }
  RUN_SUBJECT=$(GENTS_BIN="$GENTS" python3 "$SUITES" prepare-subject "$level" "$EVAL_HOME/subjects-$STAMP/$level")
  RECEIPTS+=("$RUN_SUBJECT.receipt.json")
  python3 "$SUITES" stage-definition "${GENTS_EVAL_DEFINITION_SOURCE:-$SUITE_DIRECTORY}" "$DEFINITION" >/dev/null
  python3 - "$DEFINITION/pack_config.json" "$DEFAULT_AGENT_DID" "$DID" "$COMMAND_EXECUTION" <<'PYDEFINITION'
import json, sys
path, default_agent, did, mode = sys.argv[1:]
config = json.load(open(path))
config["node"] = {"node_did": did}
config["default_agent_selection"] = {"node_did": did, "default_agent_did": default_agent}
for definition in config["eval_definitions"]:
    definition["subject"]["host_bash"] = mode == "unrestricted"
json.dump(config, open(path, "w"), indent=2)
PYDEFINITION
  apply_config "$DEFINITION"
  for split in $SPLITS; do
    if ! python3 - "$DEFINITION" "$split" <<'PYSPLIT'
import json,pathlib,sys
root=pathlib.Path(sys.argv[1]); definition=json.load(open(root/'pack_config.json'))['eval_definitions'][0]
sys.exit(0 if any(json.load(open(root/p))['split']==sys.argv[2] for p in definition['cases']) else 1)
PYSPLIT
    then continue; fi
    RUN_ID="ladder-$level-$SHA-$TARGET-$split-$STAMP"
    cat >&2 <<EOF

== $level ($split): $TRIALS trials per case, $TRIAL_CONCURRENCY trials at once, $PER_TRIAL_TEXT, $MODEL at $ENDPOINT, command execution $COMMAND_EXECUTION
watch:  $GENTS utils eval watch $RUN_ID --home $EVAL_HOME
EOF
    python3 - "$PLAN_DRAFT" "$DEFINITION_ID" "$RUN_SUBJECT" "$PROFILE_ID" "$split" "$TRIALS" "$TRIAL_CONCURRENCY" "$RUN_ID" "$DIVERGENCES" <<'PYPLAN'
import json, pathlib, sys
path = pathlib.Path(sys.argv[1])
definition, subject, profile, split, trials, concurrency, run_id, divergences = sys.argv[2:]
plan = json.loads(path.read_text())
args = [definition, "--cell", f"engineer={subject}:engineer", "--profile", f"engineer={profile}",
        "--split", split, "--trials", trials, "--concurrency", concurrency, "--run-id", run_id,
        "--divergences", divergences]
if any(run["args"][run["args"].index("--run-id") + 1] == run_id for run in plan["runs"]):
    sys.exit(f"duplicate run id: {run_id}")
plan["runs"].append({"args": args})
path.write_text(json.dumps(plan, indent=2) + "\n")
PYPLAN
  done
done
python3 - "$PLAN_DRAFT" "$PLAN" <<'PYFINALPLAN'
import json, os, pathlib, sys
source, destination = map(pathlib.Path, sys.argv[1:])
plan = json.loads(source.read_text())
if not plan["runs"]:
    sys.exit("selected suites and splits contain no runs")
os.link(source, destination)
source.unlink()
PYFINALPLAN
python3 "$SUITES" banner "$DIVERGENCES" "${RECEIPTS[@]}" >&2
BATCH_LOG="$EVAL_HOME/batch-$STAMP.log"
FIRST_RUN_ID=$(python3 -c 'import json,sys; a=json.load(open(sys.argv[1]))["runs"][0]["args"]; print(a[a.index("--run-id")+1])' "$PLAN")
echo "saved batch plan: $PLAN" >&2
echo "requested active trial cap: $TRIAL_CONCURRENCY with $PER_TRIAL_TEXT; the eval runner holds embedded trials to its per-process ceiling; provider/background calls are not globally capped" >&2
(cd "$EVAL_HOME/work" && exec "$GENTS" utils eval batch --plan "$PLAN" --concurrency "$TRIAL_CONCURRENCY" --home "$EVAL_HOME") >"$BATCH_LOG" 2>&1 &
BATCH_PID=$!
WATCH_COMMAND="$GENTS utils eval watch $FIRST_RUN_ID --home $EVAL_HOME"
if [ "$WATCH" = web ]; then WATCH_COMMAND="http://127.0.0.1:$WEB_PORT"; fi
trap 'echo "Batch continues in process $BATCH_PID. Plan: $PLAN. Watch: $WATCH_COMMAND" >&2; disown "$BATCH_PID" 2>/dev/null || true; exit 130' INT
echo "batch log: $BATCH_LOG" >&2
if [ "$WATCH" = tui ]; then
  while kill -0 "$BATCH_PID" 2>/dev/null; do
    if [ -f "$EVAL_HOME/eval/runs/$FIRST_RUN_ID/progress.json" ] || [ -f "$EVAL_HOME/eval/runs/$FIRST_RUN_ID/report.json" ]; then
      "$GENTS" utils eval watch "$FIRST_RUN_ID" --home "$EVAL_HOME" || true
      break
    fi
    sleep 1
  done
fi
status=0
wait "$BATCH_PID" || status=$?
trap - INT
if [ "$status" != 0 ]; then tail -n 20 "$BATCH_LOG" >&2; fi
python3 "$SUITES" banner "$DIVERGENCES" "${RECEIPTS[@]}" >&2
echo "resume saved batch: $GENTS utils eval batch --plan $PLAN --concurrency $TRIAL_CONCURRENCY --home $EVAL_HOME" >&2
echo "saved plan: $PLAN; inspect each run with $GENTS utils eval show <run-id> --home $EVAL_HOME" >&2
echo "the eval home stays served on $PORT; stop it with: kill \$(cat $EVAL_HOME/server.pid)" >&2
exit "$status"
