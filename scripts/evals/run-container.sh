#!/usr/bin/env bash
# Run native evals with every trial in its own container.
#
#   scripts/evals/run-container.sh image [COMMIT] [--tag TAG]
#   scripts/evals/run-container.sh start --name RUN --image TAG --target FILE... --suites-dir DIR
#       [--suite SUITE|all]... [--case CASE]... [--splits "train validation"] [--trials N]
#       [--per-replica N] [--max-running N] [--seed-base N] [--command-execution off|unrestricted]
#       [--agent-memory default|off]
#       [--subject DIR] [--definition DIR] [--trial-timeout SECS] [--disk SIZE]
#       [--cpus N] [--memory SIZE] [--pids N] [--per-trial N] [--cpuset-pool LIST|auto|off]
#       [--cpuset-per-slice N] [--order lpt|lexical] [--export-jsonl]
#   scripts/evals/run-container.sh resume|status|stop --name RUN
#
# image builds gents-eval:<commit> on the docker host from `git archive COMMIT`
# (default HEAD) with this checkout's scripts/evals/container/Dockerfile: the
# Linux CLI with its core packs embedded, the archives, and the parts of
# COMMIT's tree run-ladder.sh reads, without any suite's fixtures.
# start stages a run under $GENTS_EVAL_CONTAINER_ROOT/RUN on the docker host
# (--image accepts either a locally built tag or a pulled release eval image
# such as ghcr.io/gents-ai/gents-eval:<tag>) and
# starts its orchestrator there, detached: one slot per case and trial, each
# attempt a `--network none` container (non-root, read-only image, no
# capabilities, CPU/memory/pid limits, a --disk tmpfs, default 2g, for its
# eval home and workspace, a --trial-timeout wall clock, default 3600s) that
# sees only its own suite's fixtures, reaches its replica's model through a
# relay socket opened for it alone, and runs the image's
# scripts/evals/run-ladder.sh for that one case.
# --suites-dir (default $GENTS_EVAL_SUITES_DIR) is the directory on the docker
# host that holds the suites, one checkout every run reads and none writes or
# copies whole; the run records its path and commit, and each container mounts
# its own suite from it read-only, filtered to the run's splits and without
# its grader vectors. Its
# matrix.json is the list `all` runs, or else the image commit's
# scripts/evals/matrix.json.
# Each --target is a target file whose endpoint is http://127.0.0.1:<port> on
# the docker host; slots run --per-replica (default 2) at a time on each and
# --max-running (default no cap beyond that) in all.
# --per-trial is how many model calls each trial makes at once (default 1, as
# in run-ladder.sh). Each running trial's container gets a --cpuset-cpus
# slice of --cpus CPUs (rounded up) from --cpuset-pool, a CPU list like 4-47
# (default auto: every docker host CPU from 4 up; off: none), tiled up to
# --cpuset-per-slice N containers per slice in round-robin order (default 1),
# so concurrent trials do not pile onto the same cores; no more trials run at
# once than the pool has slice slots.
# --order chooses slot launch order: lpt (default) schedules the heaviest
# multi-stage cases first from their fixture metadata (and keeps retries of
# heavy slots ahead of short tail slots) so short cases backfill the tail;
# lexical keeps suite and case order.
# --export-jsonl (default off) runs `gents utils eval export --calls final
# --redaction full` inside each finished trial container (with a bounded export
# timeout and wall-clock margin beyond --trial-timeout) while /eval/home is
# in tmpfs and writes RUN/exports/<slot>.jsonl; an export failure never
# invalidates the trial's result.json or verdict.
# RUN/summary.json includes stage_usage for matching exports.
# Every trial runs the Engineer the image's `gents init --engineer` makes
# (`gents utils eval subject`), with its suite's fixtures; --subject replaces
# it with a subject directory.
# --agent-memory off disables the shipped Engineer's memory for a comparison
# run with the same image, target, suites, splits, trials and seed base.
# --command-execution names the mode every trial's Engineer runs commands in
# (GENTS_EVAL_COMMAND_EXECUTION, default off): unrestricted keeps the host bash
# and background processes init gives the Engineer and sets
# GENTS_EVAL_ALLOW_HOST_BASH=1 inside the containers, so they hold there; such
# a run's summary is marked unauthenticated, since the trial shares a uid with
# its grader. resume restarts the orchestrator: finished slots stay, the others
# run again from a fresh eval home using the original local image ID, and it is
# refused when the suites directory changed since the run planned its slots. status
# prints the slot table and totals (also in RUN/summary.txt and RUN/summary.json).
# stop ends the orchestrator, which kills the run's containers.
#
# GENTS_EVAL_CONTAINER_HOST: docker host, reached over ssh (default `local`, this
#   machine).
# GENTS_EVAL_CONTAINER_ROOT: run root on that host (default /var/tmp/gents-evals).
# GENTS_EVAL_SUITES_DIR: the suites directory on that host when --suites-dir is not given.
set -euo pipefail

usage() { sed -n "2,$(( $(grep -n '^set -euo pipefail' "$0" | cut -d: -f1) - 1 ))p" "$0" | sed 's/^# \{0,1\}//'; exit "${1:-2}"; }
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
HOST=${GENTS_EVAL_CONTAINER_HOST:-local}
RUNS=${GENTS_EVAL_CONTAINER_ROOT:-/var/tmp/gents-evals}
ID='^[A-Za-z0-9][A-Za-z0-9._-]*$'

on_host() {
  if [ "$HOST" = local ]; then bash -c "$1"; else ssh -o BatchMode=yes "$HOST" "$1"; fi
}
quoted() { printf '%q ' "$@"; }
# The checkout's commit, marked when the named paths differ from it, untracked files included, as
# suites.py's revision reads it: a git status that fails is refused, never read as clean.
revision() {
  local head changes
  head=$(git -C "$ROOT" rev-parse HEAD) || return 1
  changes=$(git -C "$ROOT" status --porcelain --untracked-files=all -- "$@") ||
    { echo "git status failed in $ROOT, so whether it differs from its commit is unknown" >&2; return 1; }
  if [ -n "$changes" ]; then echo "$head-dirty"; else echo "$head"; fi
}
SCRATCH=$(mktemp -d)
trap 'rm -rf "$SCRATCH"' EXIT

[ $# -gt 0 ] || usage
COMMAND=$1; shift
NAME='' IMAGE='' TAG='' COMMIT='' SUBJECT='' DEFINITION='' SUITES_DIR=${GENTS_EVAL_SUITES_DIR:-}
TARGETS=() SUITES=() CASES=()
SPLITS="train validation" TRIALS=1 PER_REPLICA=2 MAX_RUNNING=0 SEED_BASE=1000 COMMAND_EXECUTION=off AGENT_MEMORY=default
CPUS=4 MEMORY=8g PIDS=4096 DISK=2g TRIAL_SECS=3600 PER_TRIAL=1 CPUSET_POOL=auto CPUSET_PER_SLICE=1 ORDER=lpt EXPORT_JSONL=0
while [ $# -gt 0 ]; do
  case "$1" in
    --name) NAME=$2; shift 2 ;;
    --image) IMAGE=$2; shift 2 ;;
    --tag) TAG=$2; shift 2 ;;
    --target) TARGETS+=("$2"); shift 2 ;;
    --suite) SUITES+=("$2"); shift 2 ;;
    --case) CASES+=("$2"); shift 2 ;;
    --splits) SPLITS=$2; shift 2 ;;
    --trials) TRIALS=$2; shift 2 ;;
    --per-replica) PER_REPLICA=$2; shift 2 ;;
    --max-running) MAX_RUNNING=$2; shift 2 ;;
    --seed-base) SEED_BASE=$2; shift 2 ;;
    --command-execution) COMMAND_EXECUTION=$2; shift 2 ;;
    --agent-memory) AGENT_MEMORY=$2; shift 2 ;;
    --subject) SUBJECT=$2; shift 2 ;;
    --definition) DEFINITION=$2; shift 2 ;;
    --suites-dir) SUITES_DIR=$2; shift 2 ;;
    --trial-timeout) TRIAL_SECS=$2; shift 2 ;;
    --disk) DISK=$2; shift 2 ;;
    --cpus) CPUS=$2; shift 2 ;;
    --memory) MEMORY=$2; shift 2 ;;
    --pids) PIDS=$2; shift 2 ;;
    --per-trial) PER_TRIAL=$2; shift 2 ;;
    --cpuset-pool) CPUSET_POOL=$2; shift 2 ;;
    --cpuset-per-slice) CPUSET_PER_SLICE=$2; shift 2 ;;
    --order) ORDER=$2; shift 2 ;;
    --export-jsonl) EXPORT_JSONL=1; shift ;;
    -h|--help) usage 0 ;;
    --*) usage ;;
    *) [ -z "$COMMIT" ] || usage; COMMIT=$1; shift ;;
  esac
done

image() {
  local commit tag dockerfile_commit context=$SCRATCH
  commit=$(git -C "$ROOT" rev-parse --verify "${COMMIT:-HEAD}^{commit}")
  dockerfile_commit=$(revision scripts/evals/container/Dockerfile)
  tag=${TAG:-gents-eval:${commit:0:12}}
  git -C "$ROOT" archive --format=tar -o "$context/context.tar" "$commit"
  mkdir -p "$context/extra/.gents-eval-image"
  cp "$HERE/container/Dockerfile" "$context/extra/.gents-eval-image/Dockerfile"
  tar -rf "$context/context.tar" -C "$context/extra" .gents-eval-image/Dockerfile
  echo "building $tag on $HOST from $commit ..." >&2
  on_host "docker build --progress=plain $(quoted --build-arg "GENTS_COMMIT=$commit" \
    --label "gents.eval.dockerfile-commit=$dockerfile_commit" \
    -f .gents-eval-image/Dockerfile -t "$tag") -" <"$context/context.tar"
  echo "$tag"
}

require_name() {
  [[ "$NAME" =~ $ID ]] || { echo "--name must be a plain directory name" >&2; exit 2; }
  RUN_DIR="$RUNS/$NAME"
}

launch() {
  on_host "cd $(quoted "$RUN_DIR") || exit 1
    setsid nohup python3 -B launcher/orchestrate.py run $(quoted "$RUN_DIR") >>orchestrator.log 2>&1 </dev/null &
    bg=\$!
    sleep 3
    if [ -f orchestrator.pid ]; then
      echo \"orchestrator process \$(cat orchestrator.pid)\"
    elif kill -0 \"\$bg\" 2>/dev/null; then
      echo \"orchestrator process \$bg\"
    else
      status=0
      wait \"\$bg\" || status=\$?
      if [ \"\$status\" -ne 0 ]; then
        tail -n 20 orchestrator.log >&2
        exit \"\$status\"
      elif [ ! -f summary.json ]; then
        tail -n 20 orchestrator.log >&2
        exit 1
      fi
    fi"
  cat >&2 <<EOF
run $NAME is orchestrated on $HOST under $RUN_DIR
follow: ssh $HOST tail -f $RUN_DIR/orchestrator.log
status: $0 status --name $NAME
resume: $0 resume --name $NAME
EOF
}

start() {
  require_name
  [[ -n "$IMAGE" && ${#TARGETS[@]} -gt 0 ]] || usage
  [ ${#SUITES[@]} -gt 0 ] || SUITES=(all)
  [[ "$TRIALS" =~ ^[1-9][0-9]*$ && "$PER_REPLICA" =~ ^[1-9][0-9]*$ && "$MAX_RUNNING" =~ ^[0-9]+$ &&
     "$SEED_BASE" =~ ^[0-9]+$ && "$TRIAL_SECS" =~ ^[1-9][0-9]*$ && "$DISK" =~ ^[1-9][0-9]*[kmgt]?$ &&
     "$COMMAND_EXECUTION" =~ ^(off|unrestricted)$ && "$PER_TRIAL" =~ ^[1-9][0-9]*$ &&
     "$AGENT_MEMORY" =~ ^(default|off)$ &&
     "$CPUSET_POOL" =~ ^(auto|off|[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*)$ &&
     "$CPUSET_PER_SLICE" =~ ^[1-9][0-9]*$ &&
     "$ORDER" =~ ^(lpt|lexical)$ ]] || usage
  if [[ "$AGENT_MEMORY" = off && -n "$SUBJECT" ]]; then
    echo '--agent-memory off requires the shipped Engineer subject' >&2
    exit 2
  fi
  local suite
  for suite in "${SUITES[@]}"; do
    [[ "$suite" =~ $ID ]] || { echo "--suite $suite is not a suite id" >&2; exit 2; }
  done
  if (( ${#CASES[@]} )); then
    [[ ${#SUITES[@]} == 1 && "${SUITES[0]}" != all ]] ||
      { echo '--case requires one named --suite' >&2; exit 2; }
    local case_id
    for case_id in "${CASES[@]}"; do
      [[ "$case_id" =~ $ID ]] || { echo "--case $case_id is not a case id" >&2; exit 2; }
    done
  fi
  [ -n "$SUITES_DIR" ] ||
    { echo "the eval suites live outside this repository: pass --suites-dir DIR or set GENTS_EVAL_SUITES_DIR to the directory on $HOST that holds them" >&2; exit 2; }
  local inspection image_id commit suites_dir suites_commit launcher_commit stage=$SCRATCH/stage
  suites_dir=$(on_host "cd -- $(quoted "$SUITES_DIR") 2>/dev/null && pwd -P") ||
    { echo "no suites directory $SUITES_DIR on $HOST" >&2; exit 2; }
  suites_commit=$(on_host "cd -- $(quoted "$suites_dir") || exit 1
    head=\$(git rev-parse HEAD 2>/dev/null) || exit 0
    changes=\$(git status --porcelain --untracked-files=all -- .) || exit 1
    [ -z \"\$changes\" ] || head=\$head-dirty
    echo \"\$head\"") ||
    { echo "git status failed in $suites_dir on $HOST, so whether the suites differ from their commit is unknown" >&2; exit 2; }
  launcher_commit=$(revision scripts/evals/container scripts/evals/run-container.sh scripts/evals/suites.py)
  inspection=$(on_host "docker image inspect --format $(quoted '{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}}' -- "$IMAGE")") ||
    { echo "no image $IMAGE on $HOST; pull it with docker pull $IMAGE or build it with $0 image" >&2; exit 2; }
  read -r image_id commit <<< "$inspection"
  [[ "$image_id" =~ ^sha256:[0-9a-f]{64}$ ]] ||
    { echo "image $IMAGE on $HOST did not resolve to a local image ID" >&2; exit 2; }
  git -C "$ROOT" cat-file -e "$commit^{commit}" 2>/dev/null ||
    { echo "image $IMAGE was built from $commit, which this repository lacks; fetch it" >&2; exit 2; }
  mkdir -p "$stage/launcher" "$stage/targets" "$stage/overrides" "$stage/logs" "$stage/slots" "$stage/relay" "$stage/source"
  cp "$HERE/container/orchestrate.py" "$HERE/container/relay.py" "$HERE/container/entrypoint.sh" "$HERE/suites.py" \
    "$stage/launcher/"
  git -C "$ROOT" archive --format=tar "$commit" -- scripts/evals/matrix.json | tar -x -C "$stage/source"
  local names=() target name
  for target in "${TARGETS[@]}"; do
    name=$(basename "$target" .json)
    [[ "$name" =~ $ID ]] || { echo "target file name $name is not a plain name" >&2; exit 2; }
    [ ! -e "$stage/targets/$name.json" ] || { echo "two --target files are named $name" >&2; exit 2; }
    cp "$target" "$stage/targets/$name.json"
    names+=("$name")
  done
  [ -z "$SUBJECT" ] || cp -R "$SUBJECT" "$stage/overrides/subject"
  [ -z "$DEFINITION" ] || cp -R "$DEFINITION" "$stage/overrides/definition"
  python3 - "$stage" "$NAME" "$IMAGE" "$image_id" "$commit" "$suites_dir" "$suites_commit" "$launcher_commit" \
    "$SPLITS" "$TRIALS" "$PER_REPLICA" "$MAX_RUNNING" "$SEED_BASE" "$COMMAND_EXECUTION" "$AGENT_MEMORY" "$CPUS" "$MEMORY" "$PIDS" "$DISK" \
    "$TRIAL_SECS" "$PER_TRIAL" "$CPUSET_POOL" "$CPUSET_PER_SLICE" "$ORDER" "$EXPORT_JSONL" "${#SUITES[@]}" "${#CASES[@]}" "${SUITES[@]}" ${CASES[@]+"${CASES[@]}"} "${names[@]}" <<'PY'
import hashlib, json, pathlib, sys
(stage, name, image, image_id, commit, suites_dir, suites_commit, launcher, splits, trials, per_replica, max_running, seed_base, command_execution, agent_memory, cpus, memory,
 pids, disk, trial_secs, per_trial, cpuset_pool, cpuset_per_slice, order, export_jsonl, suite_count, case_count, *rest) = sys.argv[1:]
stage = pathlib.Path(stage)
suite_end = int(suite_count)
case_end = suite_end + int(case_count)
suites, cases, replicas = rest[:suite_end], rest[suite_end:case_end], rest[case_end:]
valid = {"train", "validation", "held_out"}
if not splits.split() or set(splits.split()) - valid:
    sys.exit("--splits must name train, validation or held_out")
launcher_files = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                  for path in sorted((stage / "launcher").iterdir())}
json.dump({"name": name, "image": image, "image_id": image_id, "image_commit": commit, "launcher_commit": launcher,
           "launcher_sha256": launcher_files, "suites_dir": suites_dir, "suites_commit": suites_commit or None,
           "suites": suites, "cases": cases, "splits": splits.split(), "trials": int(trials), "per_replica": int(per_replica),
           "per_trial": int(per_trial), "cpuset_pool": cpuset_pool, "cpuset_per_slice": int(cpuset_per_slice), "order": order,
           "export_jsonl": export_jsonl == "1",
           "max_running": int(max_running) or None,
           "seed_base": int(seed_base), "command_execution": command_execution, "agent_memory": agent_memory, "replicas": replicas,
           "limits": {"cpus": cpus, "memory": memory, "pids": int(pids), "disk": disk,
                      "trial_secs": int(trial_secs)}},
          open(stage / "run.json", "w"), indent=2)
PY
  on_host "test ! -e $(quoted "$RUN_DIR") && mkdir -p $(quoted "$RUN_DIR")" ||
    { echo "$RUN_DIR exists on $HOST; resume it or pick another --name" >&2; exit 2; }
  tar -C "$stage" -cf - . | on_host "tar -C $(quoted "$RUN_DIR") -xf -"
  launch
}

resume() {
  require_name
  on_host "test -f $(quoted "$RUN_DIR/run.json")" || { echo "no run $NAME under $RUNS on $HOST" >&2; exit 2; }
  local image_id
  image_id=$(on_host "python3 -c $(quoted 'import json, sys; image_id = json.load(open(sys.argv[1])).get("image_id"); print(image_id) if image_id else sys.exit("run has no pinned image ID; start a new run")' "$RUN_DIR/run.json")")
  on_host "docker image inspect $(quoted "$image_id") >/dev/null" ||
    { echo "pinned image $image_id for run $NAME is missing on $HOST" >&2; exit 2; }
  launch
}

case "$COMMAND" in
  image) image ;;
  start) start ;;
  resume) resume ;;
  status)
    require_name
    on_host "python3 -B $(quoted "$RUN_DIR/launcher/orchestrate.py") status $(quoted "$RUN_DIR")" ;;
  stop)
    require_name
    on_host "pid=\$(cat $(quoted "$RUN_DIR/orchestrator.pid") 2>/dev/null) || { echo 'no orchestrator is running' >&2; exit 1; }
      if tr '\\0' ' ' </proc/\$pid/cmdline 2>/dev/null | grep -qF $(quoted "orchestrate.py run $RUN_DIR"); then
        kill \"\$pid\"
      else
        echo \"process \$pid is not this run's orchestrator; nothing stopped\" >&2; exit 1
      fi" ;;
  -h|--help|help) usage 0 ;;
  *) usage ;;
esac
