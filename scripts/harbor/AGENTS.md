# Harbor / Terminal-Bench

`gents_agent.py` runs Gents as a Harbor custom agent
(`scripts.harbor.gents_agent:GentsAgent`) inside each task container. Gents
sees the verifier's `/app` tree, uses its native write and shell tools,
persists the whole request lifecycle, and writes an ATIF v1.7 trajectory to
`/logs/agent/trajectory.json`. Run Harbor from the repository root with
`PYTHONPATH="$PWD"`, so the module stays importable after Harbor changes into
the job directory. `python3 scripts/harbor/test_gents_agent.py` is the check;
CI runs it.

## Inputs

- A Linux `gents` binary with ATIF support, from `GENTS_BINARY_PATH` (a host
  path) or `GENTS_RELEASE_URL` (a release tarball), optionally pinned with
  `GENTS_BINARY_SHA256`. The adapter never builds Gents inside a task:
  compilation time and network variance would enter the score.
- For task images without a matching glibc loader (Alpine/musl or older glibc),
  a matching glibc bundle in `GENTS_GLIBC_BUNDLE_PATH` (host upload) or
  `GENTS_GLIBC_BUNDLE_URL` (downloaded and verified on the host, then uploaded),
  optionally pinned with `GENTS_GLIBC_BUNDLE_SHA256`. Build once with `build_glibc_bundle.sh`
  (`GENTS_GLIBC_SUITE=bullseye` for Bullseye-built binaries, or
  `GENTS_GLIBC_SUITE=bookworm` for the `rust:1-bookworm` release tarballs) or
  `build_glibc_bundle_aarch64.sh`. When set, Gents always runs through the
  bundled loader (for both uploaded and release-URL binaries); when unset, a
  trial whose image has no glibc loader fails.
- An OpenAI-compatible endpoint reachable from the task containers
  (`GENTS_INFERENCE_URL` or `OPENAI_BASE_URL`). Harbor isolates agent-phase
  network access, so pass its host with `--allow-agent-host`.
- `GENTS_MAX_TOTAL`, the request-wide token allowance; there is no default.
  Pass a positive integer for capped benchmarks (native / UltraTerminal), or
  the explicit value `unlimited` for uncapped benchmarks such as
  FrontierHarness.

A run passes the variables with `--ae NAME=value`, for example:

```sh
DOCKER_DEFAULT_PLATFORM=linux/amd64 PYTHONPATH="$PWD" \
  HARBOR_HEALTHCHECK_URL=http://<inference-host>:8000/v1/models \
  ./scripts/harbor/run_with_cleanup.sh run \
  -d terminal-bench/terminal-bench-2-1 \
  --agent scripts.harbor.gents_agent:GentsAgent \
  --model "$SERVED_MODEL_ID" \
  --allow-agent-host <inference-host> \
  --ae GENTS_BINARY_PATH=/path/to/gents \
  --ae GENTS_GLIBC_BUNDLE_PATH=/path/to/gents-glibc-bullseye-x86_64.tar.gz \
  --ae GENTS_INFERENCE_URL=http://<inference-host>:8000/v1 \
  --ae GENTS_MAX_TOTAL=100000
```

Add `--include-task-name <dataset>/<task>` or `--n-tasks 1` for a smoke run.

## Lifecycle

- `run_with_cleanup.sh` wraps Harbor: on interruption it removes only the new
  Harbor `__env` Compose projects, and with `HARBOR_HEALTHCHECK_URL` set it
  polls the endpoint (`HARBOR_HEALTHCHECK_INTERVAL_SECS`, default 15) and stops
  Harbor after `HARBOR_HEALTHCHECK_FAILURE_LIMIT` (default 3) consecutive
  failures.
- Each attempt gets a UUID-suffixed home under `/tmp`, so a cancelled attempt's
  open store cannot affect a retry.
- `run_gents.sh` supervises the server and the response waiter as one
  lifecycle. If the server exits during a request, the waiter is cancelled and
  the runner reports the exit code or signal, then captures bounded
  diagnostics before the home is removed.
- Every trial installs and verifies a `gents-fs-runner` shim and starts the
  server with `--fs-runner`: under the glibc loader `/proc/self/exe` names the
  loader, so the server cannot start its embedded runner.
- Foreground commands default to `GENTS_COMMAND_TIMEOUT_SECS` and are capped at
  `GENTS_COMMAND_TIMEOUT_MAX_SECS`, far below the request deadline; a command
  that times out is killed as a process group and returns a `timeout` outcome
  with partial output, and longer work belongs in `process` (`spawn`).
- Turn or aggregate-token exhaustion after at least one charged call is
  returned to the verifier as a scoreable budget outcome; missing usage, an
  observed overrun and runtime or provider failures are agent errors.
  `trajectory.json.final_metrics` totals every provider call of the root
  request, compaction included, and the adapter copies them into Harbor's
  `AgentContext` counters.

## Variables

| Variable | Default | Purpose |
|---|---:|---|
| `GENTS_TEMPERATURE` | `1.0` | Sampling temperature |
| `GENTS_TOP_P` | `0.95` | Nucleus sampling |
| `GENTS_TOP_K` | unset | Top-k |
| `GENTS_SEED` | unset | Non-negative sampling seed, configured on InferenceSampling and recorded in the Harbor result |
| `GENTS_REASONING_EFFORT` | `max` | Reasoning effort |
| `GENTS_MODEL` | Harbor `--model` | Model ID sent to the endpoint |
| `GENTS_DOCKER_PLATFORM` | unset | Platform for task images, e.g. `linux/amd64` |
| `GENTS_MAX_OUTPUT` | `393216` | Per-turn output ceiling, clamped to the context left after the assembled input (the name avoids Harbor's secret-key `TOKEN` heuristic) |
| `GENTS_MAX_TOTAL` | required | Positive integer for capped runs, or explicit `unlimited` for uncapped runs; every completed provider call is charged into ATIF `final_metrics` in both modes |
| `GENTS_CONTEXT_WINDOW` | `458752` | Prompt and compaction budget |
| `GENTS_MAX_TURNS` | `1000` | Completion-loop turn ceiling |
| `GENTS_RETRY_MAX_TRANSPORT` | `3` | Transient inference retry ceiling |
| `GENTS_REQUEST_TIMEOUT_SECS` | `86400` | Request and Harbor exec deadline |
| `GENTS_PROVIDER_IDLE_TIMEOUT_SECS` | unset | Optional per-attempt provider transport silence limit (e.g. `900` for `effort=max`) |
| `GENTS_COMMAND_TIMEOUT_SECS` | `600` | Foreground command timeout when the model omits `timeout_secs` |
| `GENTS_COMMAND_TIMEOUT_MAX_SECS` | `3600` | Cap on an explicit `timeout_secs` |
| `GENTS_DIAGNOSTIC_TIMEOUT_SECS` | `10` | Per-command ceiling while capturing failure diagnostics |
| `GENTS_DIAGNOSTIC_HOME_MAX_BYTES` | `67108864` | Largest home archived with the diagnostics; a larger one keeps only an inventory |
| `GENTS_SUPERVISION_POLL_SECS` | `1` | Supervisor poll interval |
| `GENTS_TOOL_ROOT` | `/app` | Filesystem and shell tool root (`auto` detects the container's `WORKDIR` via `pwd`) |
| `GENTS_ENGINEER` | `0` | Set to `1` to pass `--engineer` to `gents init` (uses The Engineer persona and wires its embedded core packs, including `gents/script`) |
| `GENTS_NO_DEFAULT_PACKS` | `0` | With `GENTS_ENGINEER=1`, set to `1` to pass `--no-default-packs` to `gents init` |
| `GENTS_ENABLE_CORE_PACKS` | unset | With `GENTS_ENGINEER=1`, optional comma-separated core packs to enable via `gents config pack starter --enable` (e.g. `gents/dynamic_workflows`) |
| `GENTS_BINARY_SHA256` | unset | Optional SHA-256 checksum for `GENTS_BINARY_PATH` or `GENTS_RELEASE_URL` |
| `GENTS_GLIBC_BUNDLE_URL` | unset | Optional URL for the glibc compatibility bundle (alternative to `GENTS_GLIBC_BUNDLE_PATH`) |
| `GENTS_GLIBC_BUNDLE_SHA256` | unset | Optional SHA-256 checksum for the glibc compatibility bundle |

## FrontierHarness Eval v1.1

`frontierharness_job.py` generates a pinned, Gents-only Harbor job config for
`frontier-harness-eval/frontier-harness-eval@v1.1.0` using upstream's
`adapters.runta_provider:ManagedProviderEnvironment` (loopback proxy on
`http://127.0.0.1:4011/v1`, Runta-held Baseten credentials, `GENTS_MAX_TOTAL=unlimited`,
`GENTS_TOOL_ROOT=auto`, and pinned SHA-256 digests). Upstream's
`scripts/run_baseten_eval.py` leaves every other configured harness enabled when
filtering `--tasks`/`--attempts`, so `frontierharness_job.py` asserts the
generated job contains exactly `scripts.harbor.gents_agent:GentsAgent`. Run
`python3 scripts/harbor/test_frontierharness_job.py` to check the generator.

## Retained per trial

- `trajectory.json`: the ATIF trajectory.
- `request.json`, `request.stdout.json`, `response.json`.
- `gents-init.json`, `gents-profile.json`, `gents-tools.json`,
  `gents-tools-explain.json`, `gents-status.json`, `gents-server.log`,
  `gents-outcome.json`.
- On failure: `gents-diagnostic.json`, `gents-server-exit.json` (when the
  server was reaped), `gents-server-tail.txt`, `process-tree.txt`, the final
  status or `graphql-unavailable.txt`, the partial response, timeline and ATIF
  output, `gents-home-inventory.txt`, and `gents-home.tar.gz` when the home
  fits `GENTS_DIAGNOSTIC_HOME_MAX_BYTES`.

## UltraTerminal authorization transfer check

From the repository root, stage the six pinned tasks into a new directory
outside the checkout. The set contains two Cedar reviews, two OpenFGA Check
tasks and two OpenFGA ListObjects tasks. Keep their scores and trajectories
evaluation-only and separate from native training and validation. Compare
models using the same revision, trials and inference budget. The upstream
task files specify the artifact path, isolated verifier and container images.
[UltraTerminal dataset](https://huggingface.co/datasets/harness-hub/UltraTerminal/tree/59c283d557bf0605bb345cef6d5521bc93948484)

```sh
scripts/harbor/prepare_ultraterminal_auth.sh "$AUTH_EVAL_DIR"
PYTHONPATH="$PWD" scripts/harbor/run_with_cleanup.sh run \
  --path "$AUTH_EVAL_DIR/tasks" --agent scripts.harbor.gents_agent:GentsAgent \
  --model "$SERVED_MODEL_ID" --allow-agent-host "$INFERENCE_HOST" \
  --ae GENTS_TOOL_ROOT=/tmp --ae GENTS_INFERENCE_URL="$GENTS_INFERENCE_URL" \
  --ae GENTS_BINARY_PATH="$GENTS_BINARY_PATH" --ae GENTS_MAX_TOTAL="$GENTS_MAX_TOTAL"
```

The tasks grade `/tmp/answer.json`, so the adapter's tool root here is
`/tmp`. Pass the glibc bundle as described above when the binary needs it.
