#!/bin/sh
set -eu

resolve_python() {
  if [ -n "${GENTS_PYTHON:-}" ] && [ -x "${GENTS_PYTHON}" ]; then
    printf '%s\n' "${GENTS_PYTHON}"
    return 0
  fi
  if command -v python3 >/dev/null 2>&1; then
    command -v python3
    return 0
  fi
  if [ -x /opt/fhe-proxy/venv/bin/python ]; then
    printf '%s\n' /opt/fhe-proxy/venv/bin/python
    return 0
  fi
  if command -v python >/dev/null 2>&1; then
    command -v python
    return 0
  fi
  echo "run_gents.sh requires python3 (or /opt/fhe-proxy/venv/bin/python)" >&2
  return 1
}

PYTHON_BIN=$(resolve_python)

response_status() {
  "${PYTHON_BIN}" - "$1" <<'PYSTATUS'
import json, sys
try:
    request = json.load(open(sys.argv[1])).get("request", {})
    state = request.get("lifecycle_state") if isinstance(request, dict) else None
    print(state if isinstance(state, str) else "missing")
except (OSError, ValueError, AttributeError):
    print("missing")
PYSTATUS
}

atif_final_metrics_extra_u64() {
  atif_path=$1
  atif_key=$2
  awk -v key="${atif_key}" '
    /^  "final_metrics": \{$/ { in_final_metrics = 1; next }
    in_final_metrics && /^    "extra": \{$/ { in_extra = 1; next }
    in_extra && /^    \}/ { exit }
    in_extra && $1 == "\"" key "\":" {
      value = $2
      sub(/,$/, "", value)
      if (value ~ /^[0-9]+$/) print value
      exit
    }
  ' "${atif_path}"
}

normalize_token_budget_outcome() {
  candidate_outcome=$1
  charged_tokens=$2
  if [ "${candidate_outcome}" = "token_budget_exhausted" ] && \
    [ "${charged_tokens}" -eq 0 ]; then
    printf 'agent_error\n'
  else
    printf '%s\n' "${candidate_outcome}"
  fi
}

classify_response() {
  "${PYTHON_BIN}" - "$1" <<'PYCLASSIFY'
import json, sys
try:
    envelope = json.load(open(sys.argv[1]))
    request = envelope.get("request", {})
    output = envelope.get("output", {})
    state = request.get("lifecycle_state") if isinstance(request, dict) else None
    reason = request.get("failure_reason") if isinstance(request, dict) else None
    end_reason = request.get("end_reason") if isinstance(request, dict) else None
    kind = output.get("kind") if isinstance(output, dict) else None
except (OSError, ValueError, AttributeError):
    state = reason = end_reason = kind = None
if state not in {"completed", "failed"}:
    outcome = "unexpected:" + (state if isinstance(state, str) else "missing")
elif kind not in {"terminal_message", "terminal_no_message"}:
    outcome = "unexpected:output"
elif state == "completed" and end_reason == "turn_budget":
    outcome = "max_turns_exhausted"
elif state == "completed":
    outcome = "completed"
elif isinstance(reason, str) and reason.startswith("agent stream failed: PromptError: MaxTurnError: "):
    outcome = "max_turns_exhausted"
elif isinstance(reason, str) and reason.startswith("agent stream failed: CompletionError: ProviderError: aggregate_token_budget_exhausted: "):
    outcome = "token_budget_exhausted"
elif isinstance(reason, str) and "compaction_provider_failure:" in reason:
    outcome = "compaction_provider_error"
else:
    outcome = "agent_error"
print(outcome)
PYCLASSIFY
}

run_self_test() {
  self_test_dir=$(mktemp -d /tmp/gents-harbor-self-test.XXXXXX)
  trap 'rm -rf "${self_test_dir}"' EXIT
  failures=0

  expect_outcome() {
    fixture_name=$1
    expected=$2
    fixture_file="${self_test_dir}/${fixture_name}.json"
    actual=$(classify_response "${fixture_file}")
    if [ "${actual}" = "${expected}" ]; then
      printf 'ok: %s -> %s\n' "${fixture_name}" "${actual}"
    else
      printf 'FAIL: %s expected %s, got %s\n' \
        "${fixture_name}" "${expected}" "${actual}" >&2
      failures=$((failures + 1))
    fi
  }

  cat >"${self_test_dir}/complete.json" <<'EOF'
{
  "request": {
    "request_id": "req-1",
    "lifecycle_state": "completed",
    "failure_reason": null
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "done"
    }
  }
}
EOF
  cat >"${self_test_dir}/trajectory.json" <<'EOF'
{
  "steps": [
    {
      "observation": {
        "final_metrics": {
          "extra": {
            "inference_call_count": 999
          }
        }
      }
    }
  ],
  "final_metrics": {
    "total_steps": 1,
    "extra": {
      "inference_call_count": 2,
      "aggregate_token_budget_used": 400
    }
  }
}
EOF
  cat >"${self_test_dir}/completed.json" <<'EOF'
{
  "request": {
    "request_id": "req-2",
    "lifecycle_state": "completed",
    "failure_reason": null
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "done"
    }
  }
}
EOF
  cat >"${self_test_dir}/max-turns.json" <<'EOF'
{
  "request": {
    "request_id": "req-3",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: PromptError: MaxTurnError: (reached max turn limit: 250)"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "partial work"
    }
  }
}
EOF
  cat >"${self_test_dir}/provider-error.json" <<'EOF'
{
  "request": {
    "request_id": "req-4",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: CompletionError: ProviderError: upstream returned HTTP 500"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF
  cat >"${self_test_dir}/token-budget.json" <<'EOF'
{
  "request": {
    "request_id": "req-token-budget",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: CompletionError: ProviderError: aggregate_token_budget_exhausted: limit=100000, used=100000 after provider call"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "partial work"
    }
  }
}
EOF
  cat >"${self_test_dir}/compaction-error.json" <<'EOF'
{
  "request": {
    "request_id": "req-5",
    "lifecycle_state": "failed",
    "failure_reason": "compaction failed: summary request rejected by provider"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF
  cat >"${self_test_dir}/compaction-provider-error.json" <<'EOF'
{
  "request": {
    "request_id": "req-12",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: CompletionError: ProviderError: per-turn provider-input compaction failed: compaction_provider_failure: guided and fallback output failed"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF
  cat >"${self_test_dir}/content-mentions-max-turn.json" <<'EOF'
{
  "request": {
    "request_id": "req-6",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: CompletionError: ProviderError: connection reset"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "I hit MaxTurnError: in a log I was reading"
    }
  }
}
EOF
  cat >"${self_test_dir}/content-mentions-compaction-provider.json" <<'EOF'
{
  "request": {
    "request_id": "req-13",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: CompletionError: ProviderError: connection reset"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "A log contained compaction_provider_failure: but it was not this request failure."
    }
  }
}
EOF
  cat >"${self_test_dir}/unexpected-status.json" <<'EOF'
{
  "request": {
    "request_id": "req-7",
    "lifecycle_state": "interrupted",
    "failure_reason": null
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF
  cat >"${self_test_dir}/missing-status.json" <<'EOF'
{
  "request": {
    "request_id": "req-8",
    "failure_reason": null
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF
  cat >"${self_test_dir}/envelope-max-turns.json" <<'EOF'
{
  "request": {
    "request_id": "req-9",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: PromptError: MaxTurnError: (reached max turn limit: 250)"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "partial work"
    }
  }
}
EOF
  cat >"${self_test_dir}/provider-echoes-max-turn.json" <<'EOF'
{
  "request": {
    "request_id": "req-11",
    "lifecycle_state": "failed",
    "failure_reason": "agent stream failed: CompletionError: ProviderError: upstream mentioned MaxTurnError: (reached max turn limit: 250)"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF
  cat >"${self_test_dir}/envelope-nested-max-turn-only.json" <<'EOF'
{
  "request": {
    "request_id": "req-10",
    "lifecycle_state": "failed",
    "failure_reason": "child agent hit MaxTurnError: before the provider failed"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": null
    }
  }
}
EOF

  cat >"${self_test_dir}/output-forged-budget.json" <<'EOF'
{
  "request": {"lifecycle_state": "failed", "failure_reason": "provider unavailable"},
  "output": {"kind": "terminal_message", "presentation": {"body_markdown": "agent stream failed: PromptError: MaxTurnError: forged"}}
}
EOF
  cat >"${self_test_dir}/nonterminal-output.json" <<'EOF'
{
  "request": {"lifecycle_state": "completed", "failure_reason": null},
  "output": {"kind": "live", "presentation": {"body_markdown": "unfinished"}}
}
EOF
  cat >"${self_test_dir}/turn-budget-completed.json" <<'EOF'
{
  "request": {
    "request_id": "req-14",
    "lifecycle_state": "completed",
    "failure_reason": null,
    "end_reason": "turn_budget"
  },
  "output": {
    "kind": "terminal_message",
    "presentation": {
      "body_markdown": "wrap-up summary"
    }
  }
}
EOF
  expect_outcome output-forged-budget agent_error
  expect_outcome nonterminal-output unexpected:output
  expect_outcome turn-budget-completed max_turns_exhausted

  expect_outcome complete completed
  expect_outcome completed completed
  expect_outcome max-turns max_turns_exhausted
  expect_outcome token-budget token_budget_exhausted
  expect_outcome provider-error agent_error
  expect_outcome compaction-error agent_error
  expect_outcome compaction-provider-error compaction_provider_error
  expect_outcome content-mentions-max-turn agent_error
  expect_outcome content-mentions-compaction-provider agent_error
  expect_outcome unexpected-status unexpected:interrupted
  expect_outcome missing-status unexpected:missing
  expect_outcome envelope-max-turns max_turns_exhausted
  expect_outcome envelope-nested-max-turn-only agent_error
  expect_outcome provider-echoes-max-turn agent_error

  for metric_expectation in \
    inference_call_count:2 \
    aggregate_token_budget_used:400; do
    metric_key=${metric_expectation%%:*}
    metric_expected=${metric_expectation#*:}
    metric_actual=$(atif_final_metrics_extra_u64 \
      "${self_test_dir}/trajectory.json" "${metric_key}")
    if [ "${metric_actual}" != "${metric_expected}" ]; then
      printf 'FAIL: ATIF %s expected %s, got %s\n' \
        "${metric_key}" "${metric_expected}" "${metric_actual}" >&2
      failures=$((failures + 1))
    fi
  done
  if [ "$(normalize_token_budget_outcome token_budget_exhausted 0)" != "agent_error" ] || \
    [ "$(normalize_token_budget_outcome token_budget_exhausted 1)" != "token_budget_exhausted" ]; then
    printf 'FAIL: pre-dispatch token exhaustion scoreability drifted\n' >&2
    failures=$((failures + 1))
  fi

  if [ "${failures}" -ne 0 ]; then
    printf 'self-test failed: %s classification(s) wrong\n' "${failures}" >&2
    exit 1
  fi
  printf 'self-test passed\n'
  exit 0
}

if [ "${1:-}" = "self-test" ]; then
  run_self_test
fi

: "${GENTS_BINARY:=/usr/local/bin/gents}"
: "${GENTS_HOME:?GENTS_HOME is required}"
: "${GENTS_INSTRUCTION_FILE:?GENTS_INSTRUCTION_FILE is required}"
: "${GENTS_INFERENCE_URL:?GENTS_INFERENCE_URL is required}"
: "${GENTS_MODEL:?GENTS_MODEL is required}"
: "${GENTS_TOOL_ROOT:=/app}"
: "${GENTS_FS_RUNNER:=}"
: "${GENTS_API_KEY:=no-key}"
: "${GENTS_TEMPERATURE:=1.0}"
: "${GENTS_TOP_P:=0.95}"
: "${GENTS_TOP_K:=}"
: "${GENTS_SEED:=}"
: "${GENTS_REASONING_EFFORT:=max}"
: "${GENTS_MAX_OUTPUT:=393216}"
: "${GENTS_MAX_TOTAL:?GENTS_MAX_TOTAL is required}"
: "${GENTS_CONTEXT_WINDOW:=458752}"
: "${GENTS_MAX_TURNS:=1000}"
: "${GENTS_RETRY_MAX_TRANSPORT:=3}"
: "${GENTS_REQUEST_TIMEOUT_SECS:=86400}"
: "${GENTS_PROVIDER_IDLE_TIMEOUT_SECS:=}"
: "${GENTS_COMMAND_TIMEOUT_SECS:=600}"
: "${GENTS_COMMAND_TIMEOUT_MAX_SECS:=3600}"
: "${GENTS_SERVER_STARTUP_TIMEOUT_SECS:=300}"
: "${GENTS_DIAGNOSTIC_TIMEOUT_SECS:=10}"
: "${GENTS_DIAGNOSTIC_HOME_MAX_BYTES:=67108864}"
: "${GENTS_SUPERVISION_POLL_SECS:=1}"
: "${GENTS_RESPONSE_WAITER_MAX_RESTARTS:=10}"
: "${GENTS_ENGINEER:=0}"
: "${GENTS_NO_DEFAULT_PACKS:=0}"
: "${GENTS_ENABLE_CORE_PACKS:=}"
: "${GENTS_FALLBACK_CA_BUNDLE:=}"
: "${GENTS_LOGS_DIR:=/logs/agent}"

if [ -z "${SSL_CERT_FILE:-}" ] || [ ! -r "${SSL_CERT_FILE}" ]; then
  if [ -n "${GENTS_FALLBACK_CA_BUNDLE}" ] && [ -r "${GENTS_FALLBACK_CA_BUNDLE}" ]; then
    SSL_CERT_FILE="${GENTS_FALLBACK_CA_BUNDLE}"
    export SSL_CERT_FILE
  fi
fi

for numeric_value in \
  "${GENTS_DIAGNOSTIC_TIMEOUT_SECS}" \
  "${GENTS_DIAGNOSTIC_HOME_MAX_BYTES}" \
  "${GENTS_RESPONSE_WAITER_MAX_RESTARTS}"; do
  case "${numeric_value}" in
    ''|*[!0-9]*|0)
      echo "diagnostic bounds must be positive integers" >&2
      exit 2
      ;;
  esac
done

logs_dir=${GENTS_LOGS_DIR}
server_log="${logs_dir}/gents-server.log"
bootstrap_server_log="${logs_dir}/gents-server-bootstrap.log"
init_log="${logs_dir}/gents-init.json"
request_log="${logs_dir}/request.json"
request_stdout="${logs_dir}/request.stdout.json"
persisted_request_log="${logs_dir}/request-persisted.json"
response_log="${logs_dir}/response.json"
response_wait_log="${logs_dir}/response-wait.stderr.log"
response_wait_attempt_log="${logs_dir}/response-wait-attempt.stderr.log"
trajectory_path="${logs_dir}/trajectory.json"
outcome_log="${logs_dir}/gents-outcome.json"
status_log="${logs_dir}/gents-status.json"
profile_log="${logs_dir}/gents-profile.json"
tools_log="${logs_dir}/gents-tools.json"
tools_explain_log="${logs_dir}/gents-tools-explain.json"
diagnostic_log="${logs_dir}/gents-diagnostic.json"
server_exit_log="${logs_dir}/gents-server-exit.json"
server_tail_log="${logs_dir}/gents-server-tail.txt"
process_tree_log="${logs_dir}/process-tree.txt"
final_status_log="${logs_dir}/gents-status-final.json"
graphql_unavailable_log="${logs_dir}/graphql-unavailable.txt"
timeline_log="${logs_dir}/partial-timeline.json"
partial_response_log="${logs_dir}/response-partial.json"
home_inventory_log="${logs_dir}/gents-home-inventory.txt"
home_archive="${logs_dir}/gents-home.tar.gz"
request_id=""
server_pid=""
waiter_pid=""
diagnostics_captured=0

GENTS_INFERENCE_URL=${GENTS_INFERENCE_URL%/}
if [ "${GENTS_TOOL_ROOT}" = "auto" ]; then
  detected_tool_root=$(pwd 2>/dev/null || true)
  case "${detected_tool_root}" in
    /*)
      if [ "${detected_tool_root}" != "/" ]; then
        GENTS_TOOL_ROOT="${detected_tool_root}"
      else
        GENTS_TOOL_ROOT="/app"
      fi
      ;;
    *)
      GENTS_TOOL_ROOT="/app"
      ;;
  esac
fi

mkdir -p "${logs_dir}"
if [ ! -x "${GENTS_BINARY}" ]; then
  echo "GENTS_BINARY is not executable: ${GENTS_BINARY}" >&2
  exit 1
fi
if [ ! -f "${GENTS_INSTRUCTION_FILE}" ]; then
  echo "GENTS_INSTRUCTION_FILE does not exist: ${GENTS_INSTRUCTION_FILE}" >&2
  exit 1
fi
if [ ! -d "${GENTS_TOOL_ROOT}" ]; then
  echo "GENTS_TOOL_ROOT is not a directory: ${GENTS_TOOL_ROOT}" >&2
  exit 1
fi

case "${GENTS_MODEL}" in
  *[!A-Za-z0-9._:/-]*)
    echo "GENTS_MODEL contains unsupported characters" >&2
    exit 2
    ;;
esac

case "${GENTS_REASONING_EFFORT}" in
  low|high|max) ;;
  *)
    echo "GENTS_REASONING_EFFORT must be one of: low, high, max" >&2
    exit 2
    ;;
esac

case "${GENTS_SEED}" in
  ''|*[!0-9]*)
    if [ -n "${GENTS_SEED}" ]; then
      echo "GENTS_SEED must be a non-negative integer" >&2
      exit 2
    fi
    ;;
esac

case "${GENTS_MAX_TURNS}" in
  ''|*[!0-9]*|0?*)
    echo "GENTS_MAX_TURNS must be a non-negative integer without leading zeros" >&2
    exit 2
    ;;
esac

case "${GENTS_MAX_TOTAL}" in
  unlimited) ;;
  ''|*[!0-9]*|0|0?*)
    echo "GENTS_MAX_TOTAL must be a positive integer without leading zeros or unlimited" >&2
    exit 2
    ;;
esac

case "${GENTS_PROVIDER_IDLE_TIMEOUT_SECS}" in
  '') ;;
  *[!0-9]*|0|0?*)
    echo "GENTS_PROVIDER_IDLE_TIMEOUT_SECS must be a positive integer without leading zeros" >&2
    exit 2
    ;;
esac

case "${GENTS_ENGINEER}" in
  0|1) ;;
  *)
    echo "GENTS_ENGINEER must be 0 or 1" >&2
    exit 2
    ;;
esac

case "${GENTS_NO_DEFAULT_PACKS}" in
  0|1) ;;
  *)
    echo "GENTS_NO_DEFAULT_PACKS must be 0 or 1" >&2
    exit 2
    ;;
esac

if [ -n "${GENTS_ENABLE_CORE_PACKS}" ] && [ "${GENTS_ENGINEER}" != "1" ]; then
  echo "GENTS_ENABLE_CORE_PACKS requires GENTS_ENGINEER=1" >&2
  exit 2
fi

set -- \
  --home "${GENTS_HOME}" \
  --node-name harbor-gents \
  --backend-preset vllm \
  --inference-url "${GENTS_INFERENCE_URL}" \
  --openai-wire-api chat-completions \
  --api-key "${GENTS_API_KEY}" \
  --model-name "${GENTS_MODEL}" \
  --max-concurrent 1 \
  --max-queue-depth 1 \
  --tool-package write \
  --tool-root "${GENTS_TOOL_ROOT}"
if [ "${GENTS_ENGINEER}" = "1" ]; then
  set -- --engineer "$@"
  if [ "${GENTS_NO_DEFAULT_PACKS}" = "1" ]; then
    set -- "$@" --no-default-packs
  fi
fi

"${GENTS_BINARY}" init "$@" >"${init_log}"

if [ -n "${GENTS_ENABLE_CORE_PACKS}" ]; then
  starter_packs_log="${logs_dir}/gents-starter-packs.log"
  : >"${starter_packs_log}"
  old_ifs=${IFS}
  IFS=','
  for core_pack in ${GENTS_ENABLE_CORE_PACKS}; do
    IFS=${old_ifs}
    case "${core_pack}" in
      ''|*[!A-Za-z0-9._/-]*)
        echo "GENTS_ENABLE_CORE_PACKS contains an invalid pack name: ${core_pack}" >&2
        exit 2
        ;;
    esac
    "${GENTS_BINARY}" config pack starter \
      --enable "${core_pack}" \
      --home "${GENTS_HOME}" \
      >>"${starter_packs_log}"
  done
  IFS=${old_ifs}
fi

start_server() {
  if [ -n "${GENTS_FS_RUNNER}" ]; then
    set -- --fs-runner "${GENTS_FS_RUNNER}"
  else
    set --
  fi
  "${GENTS_BINARY}" server \
    --home "${GENTS_HOME}" \
    --http-addr 127.0.0.1 \
    --http-port 9191 \
    --tool-ceiling readwrite \
    --tool-root "${GENTS_TOOL_ROOT}" \
    --command-timeout-secs "${GENTS_COMMAND_TIMEOUT_SECS}" \
    --command-timeout-max-secs "${GENTS_COMMAND_TIMEOUT_MAX_SECS}" \
    "$@" \
    >>"${server_log}" 2>&1 &
  server_pid=$!
}

process_is_running() {
  process_pid=$1
  kill -0 "${process_pid}" >/dev/null 2>&1 || return 1
  if [ -r "/proc/${process_pid}/stat" ]; then
    proc_stat=$(cat "/proc/${process_pid}/stat" 2>/dev/null || true)
    proc_after_comm=${proc_stat##*') '}
    case "${proc_after_comm}" in
      Z*) return 1 ;;
      *) return 0 ;;
    esac
  fi
  process_state=$(ps -o stat= -p "${process_pid}" 2>/dev/null || true)
  case "${process_state}" in
    Z*|*' Z'*) return 1 ;;
    *) return 0 ;;
  esac
}

write_outcome_json() {
  outcome_name=$1
  outcome_response_status=$2
  outcome_reason=${3:-}
  "${PYTHON_BIN}" - "${outcome_log}" "${outcome_name}" "${outcome_response_status}" \
    "${GENTS_MAX_TURNS}" "${GENTS_MAX_TOTAL}" "${request_id}" "${GENTS_TOOL_ROOT}" \
    "${GENTS_ENGINEER}" "${GENTS_ENABLE_CORE_PACKS}" "${outcome_reason}" <<'PYOUTCOME'
import json
import sys
from pathlib import Path

(path, outcome, response_status, max_turns, max_total,
 request_id, tool_root, engineer, enable_core_packs, reason) = sys.argv[1:]
enabled_packs = [p for p in enable_core_packs.split(",") if p]
payload = {
    "outcome": outcome,
    "response_status": response_status,
    "max_turns": int(max_turns),
    "max_total_tokens": None if max_total == "unlimited" else int(max_total),
    "request_id": request_id,
    "tool_root": tool_root,
    "engineer": engineer == "1",
    "enable_core_packs": enabled_packs,
}
if reason:
    payload["classification_reason"] = reason
Path(path).write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
PYOUTCOME
}

run_bounded() {
  bounded_output=$1
  bounded_timeout=$2
  shift 2
  "$@" >"${bounded_output}" 2>&1 &
  bounded_pid=$!
  bounded_elapsed=0
  while process_is_running "${bounded_pid}"; do
    if [ "${bounded_elapsed}" -ge "${bounded_timeout}" ]; then
      kill "${bounded_pid}" >/dev/null 2>&1 || true
      sleep 1
      kill -KILL "${bounded_pid}" >/dev/null 2>&1 || true
      wait "${bounded_pid}" >/dev/null 2>&1 || true
      printf '\ndiagnostic command exceeded %ss and was terminated\n' "${bounded_timeout}" >>"${bounded_output}"
      return 124
    fi
    sleep 1
    bounded_elapsed=$((bounded_elapsed + 1))
  done
  bounded_status=0
  wait "${bounded_pid}" || bounded_status=$?
  return "${bounded_status}"
}

stop_waiter() {
  if [ -z "${waiter_pid}" ]; then
    return
  fi
  if process_is_running "${waiter_pid}"; then
    kill "${waiter_pid}" >/dev/null 2>&1 || true
    waiter_stop_attempt=0
    while process_is_running "${waiter_pid}" && [ "${waiter_stop_attempt}" -lt 20 ]; do
      sleep 0.1
      waiter_stop_attempt=$((waiter_stop_attempt + 1))
    done
    if process_is_running "${waiter_pid}"; then
      kill -KILL "${waiter_pid}" >/dev/null 2>&1 || true
    fi
  fi
  wait "${waiter_pid}" >/dev/null 2>&1 || true
  waiter_pid=""
}

record_server_exit() {
  server_wait_status=0
  wait "${server_pid}" || server_wait_status=$?
  if [ "${server_wait_status}" -gt 128 ]; then
    server_signal=$((server_wait_status - 128))
    printf '{\n  "status": "signal",\n  "signal": %s,\n  "wait_status": %s\n}\n' \
      "${server_signal}" "${server_wait_status}" >"${server_exit_log}"
    server_exit_description="signal ${server_signal}"
  else
    printf '{\n  "status": "exit",\n  "exit_code": %s,\n  "wait_status": %s\n}\n' \
      "${server_wait_status}" "${server_wait_status}" >"${server_exit_log}"
    server_exit_description="exit code ${server_wait_status}"
  fi
  if [ -n "${request_id}" ]; then
    write_outcome_json "runtime_server_lost" "unavailable"
  fi
  server_pid=""
}

capture_diagnostics() {
  diagnostic_reason=$1
  if [ "${diagnostics_captured}" = "1" ]; then
    return
  fi
  diagnostics_captured=1

  tail -200 "${server_log}" >"${server_tail_log}" 2>&1 || true
  ps -ef >"${process_tree_log}" 2>&1 || printf 'process-tree snapshot unavailable\n' >"${process_tree_log}"

  graphql_available=false
  if run_bounded "${final_status_log}" "${GENTS_DIAGNOSTIC_TIMEOUT_SECS}" \
    "${GENTS_BINARY}" status --home "${GENTS_HOME}"; then
    graphql_available=true
    rm -f "${graphql_unavailable_log}"
  else
    printf 'GraphQL unavailable while capturing diagnostics; see %s\n' "${final_status_log}" \
      >"${graphql_unavailable_log}"
  fi

  if [ -n "${request_id}" ]; then
    if run_bounded "${partial_response_log}" "${GENTS_DIAGNOSTIC_TIMEOUT_SECS}" \
      "${GENTS_BINARY}" utils debug response show --home "${GENTS_HOME}" --request-id "${request_id}"; then
      if [ ! -s "${response_log}" ]; then
        cp "${partial_response_log}" "${response_log}"
      fi
    fi
    run_bounded "${timeline_log}" "${GENTS_DIAGNOSTIC_TIMEOUT_SECS}" \
      "${GENTS_BINARY}" utils debug trace timeline --home "${GENTS_HOME}" --request-id "${request_id}" || true
    if [ ! -s "${trajectory_path}" ]; then
      run_bounded "${logs_dir}/partial-atif-export.log" "${GENTS_DIAGNOSTIC_TIMEOUT_SECS}" \
        "${GENTS_BINARY}" utils debug trace project \
        --home "${GENTS_HOME}" \
        --request-id "${request_id}" \
        --projection atif \
        --format native-json \
        --output-file "${trajectory_path}" || true
    fi
  fi

  if [ -d "${GENTS_HOME}" ]; then
    find "${GENTS_HOME}" -type f -exec ls -ln {} \; 2>&1 |
      sed -n '1,2000p' >"${home_inventory_log}" || true
    home_kib=$(du -sk "${GENTS_HOME}" 2>/dev/null | sed -n 's/^[[:space:]]*\([0-9][0-9]*\).*/\1/p' || true)
    case "${home_kib}" in
      ''|*[!0-9]*) home_kib=0 ;;
    esac
    home_archive_limit_kib=$(((GENTS_DIAGNOSTIC_HOME_MAX_BYTES + 1023) / 1024))
    if [ "${home_kib}" -le "${home_archive_limit_kib}" ]; then
      home_parent=$(dirname "${GENTS_HOME}")
      home_name=$(basename "${GENTS_HOME}")
      run_bounded "${logs_dir}/gents-home-archive.log" "${GENTS_DIAGNOSTIC_TIMEOUT_SECS}" \
        tar -czf "${home_archive}" -C "${home_parent}" "${home_name}" || true
    else
      printf 'GENTS_HOME is %s KiB; archive limit is %s bytes\n' \
        "${home_kib}" "${GENTS_DIAGNOSTIC_HOME_MAX_BYTES}" \
        >"${logs_dir}/gents-home-archive-skipped.txt"
    fi
  fi

  printf '{\n  "reason": "%s",\n  "request_id": "%s",\n  "graphql_available": %s,\n  "home_archive_limit_bytes": %s\n}\n' \
    "${diagnostic_reason}" "${request_id}" "${graphql_available}" \
    "${GENTS_DIAGNOSTIC_HOME_MAX_BYTES}" >"${diagnostic_log}"
}

wait_for_server_ready() {
  server_ready=0
  attempt=0
  while [ "${attempt}" -lt "${GENTS_SERVER_STARTUP_TIMEOUT_SECS}" ]; do
    # The persisted status file can still describe the bootstrap server after
    # restart; require the new process's serving marker before racing it for
    # the persistent store.
    if grep -qF 'gents server is running with' "${server_log}" &&
      "${GENTS_BINARY}" status --home "${GENTS_HOME}" >"${status_log}" 2>/dev/null &&
      grep -q '"process_state": "ready"' "${status_log}" &&
      grep -q '"readiness_status": "ready"' "${status_log}"; then
      server_ready=1
      break
    fi
    if ! kill -0 "${server_pid}" >/dev/null 2>&1; then
      echo "Gents server exited during startup" >&2
      tail -200 "${server_log}" >&2 || true
      exit 1
    fi
    sleep 1
    attempt=$((attempt + 1))
  done
  if [ "${server_ready}" != "1" ]; then
    echo "Gents server did not become ready in ${GENTS_SERVER_STARTUP_TIMEOUT_SECS}s" >&2
    tail -200 "${server_log}" >&2 || true
    exit 1
  fi
}

: >"${server_log}"
profile_id=$(sed -n 's/^[[:space:]]*"inference_profile_id": "\([^"]*\)",*$/\1/p' "${init_log}" | head -1)
if [ -z "${profile_id}" ]; then
  echo "Gents init output did not contain inference_profile_id" >&2
  exit 1
fi
node_did=$(sed -n 's/^[[:space:]]*"node_did": "\([^"]*\)",*$/\1/p' "${init_log}" | head -1)
tools_id=$(sed -n 's/^[[:space:]]*"tools_id": "\([^"]*\)",*$/\1/p' "${init_log}" | head -1)
agent_did=$(sed -n 's/^[[:space:]]*"default_agent_did": "\([^"]*\)",*$/\1/p' "${init_log}" | head -1)
if [ -z "${node_did}" ] || [ -z "${tools_id}" ] || [ -z "${agent_did}" ]; then
  echo "Gents init output did not contain node_did, default_agent_did, and tools_id" >&2
  exit 1
fi

configure_profile() {
  config_dir="${GENTS_HOME}/harbor-inference"
  mkdir -p "${config_dir}"
  "${PYTHON_BIN}" - "${init_log}" "${config_dir}/pack_config.json" "${node_did}" "${profile_id}" \
    "${GENTS_CONTEXT_WINDOW}" "${GENTS_MAX_OUTPUT}" "${GENTS_REASONING_EFFORT}" \
    "${GENTS_TEMPERATURE}" "${GENTS_TOP_P}" "${GENTS_TOP_K}" "${GENTS_SEED}" \
    "${GENTS_MAX_TURNS}" "${GENTS_MAX_TOTAL}" "${GENTS_REQUEST_TIMEOUT_SECS}" \
    "${GENTS_PROVIDER_IDLE_TIMEOUT_SECS}" "${GENTS_RETRY_MAX_TRANSPORT}" <<'PYCONFIG'
import json
import sys
from pathlib import Path

(init_path, config_path, node, profile_id, context_window, max_output, effort,
 temperature, top_p, top_k, seed, turns, budget, timeout, idle_timeout, retries) = sys.argv[1:]
init = json.loads(Path(init_path).read_text())["init"]
sampling = {"sampling_id": "harbor", "temperature": float(temperature), "top_p": float(top_p)}
if top_k:
    sampling["top_k"] = int(top_k)
if seed:
    sampling["seed"] = int(seed)
execution = {
    "execution_id": "harbor", "retry_policy_id": "harbor",
    "max_turns": int(turns),
    "stream_liveness_timeout_secs": int(timeout) - 1, "deadline_duration_secs": int(timeout),
}
if budget != "unlimited":
    execution["max_total_tokens"] = int(budget)
if idle_timeout:
    execution["provider_idle_timeout_secs"] = int(idle_timeout)
profile = {
    "profile_id": profile_id, "backend_id": init["backend_id"], "model_name": init["model_name"],
    "reasoning_effort": effort, "context_window": int(context_window),
    "max_output_tokens": int(max_output), "sampling_id": "harbor", "execution_id": "harbor",
}
config = {
    "node": {"node_did": node},
    "inference_profiles": [profile],
    "inference_sampling": [sampling],
    "inference_execution": [execution],
    "inference_retry_policies": [{"retry_policy_id": "harbor", "max_transport_retries": int(retries)}],
}
Path(config_path).write_text(json.dumps(config))
PYCONFIG
  "${GENTS_BINARY}" config apply --home "${GENTS_HOME}" --root "${config_dir}" \
    >"${logs_dir}/gents-profile-apply.json"
  cp "${config_dir}/pack_config.json" "${profile_log}"
}

configure_tools() {
  tools_config="${GENTS_HOME}/harbor-tools.json"
  "${PYTHON_BIN}" - "${tools_config}" "${node_did}" "${tools_id}" "${GENTS_TOOL_ROOT}" <<'PY'
import json
import sys

path, node_did, tools_id, root = sys.argv[1:]
with open(path, "w", encoding="utf-8") as output:
    json.dump({
        "node_did": node_did,
        "tools_id": tools_id,
        "host": {
            "root": root,
            "files": {"mode": "ReadWrite"},
            "bash": {
                "mode": "Unrestricted",
                "execution_mode": "unrestricted",
                "background_enabled": True,
            },
        },
    }, output)
PY
  "${GENTS_BINARY}" config tools set \
    --graphql http://127.0.0.1:9191/api/v0/graphql \
    --file "${tools_config}" \
    >"${tools_log}"
}

start_server

cleanup() {
  exit_code=$?
  trap - EXIT INT TERM
  stop_waiter
  if [ "${exit_code}" -ne 0 ] && [ "${diagnostics_captured}" != "1" ]; then
    capture_diagnostics "runner_exit"
  elif [ -n "${request_id}" ] && [ ! -s "${trajectory_path}" ]; then
    capture_diagnostics "partial_trace"
  fi
  if [ -n "${server_pid}" ]; then
    kill "${server_pid}" >/dev/null 2>&1 || true
    wait "${server_pid}" >/dev/null 2>&1 || true
  fi
  exit "${exit_code}"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

wait_for_server_ready
configure_profile
configure_tools
kill "${server_pid}" >/dev/null 2>&1 || true
wait "${server_pid}" || true
mv "${server_log}" "${bootstrap_server_log}"
: >"${server_log}"
start_server
wait_for_server_ready

"${GENTS_BINARY}" config tools explain \
  --home "${GENTS_HOME}" \
  --agent-did "${agent_did}" \
  >"${tools_explain_log}"

"${GENTS_BINARY}" utils debug request submit \
  --home "${GENTS_HOME}" \
  --content-file "${GENTS_INSTRUCTION_FILE}" \
  --valid-until none \
  --no-wait \
  --output-file "${request_log}" >"${request_stdout}"

request_id=$(sed -n 's/^[[:space:]]*"request_id": "\([^"]*\)",*$/\1/p' "${request_log}" | head -1)
if [ -z "${request_id}" ]; then
  echo "Gents request output did not contain request_id" >&2
  tail -200 "${request_log}" >&2 || true
  exit 1
fi

: >"${response_wait_log}"
waiter_restart_count=0
while :; do
  : >"${response_log}"
  : >"${response_wait_attempt_log}"
  "${GENTS_BINARY}" utils debug response wait \
    --home "${GENTS_HOME}" \
    --request-id "${request_id}" \
    --timeout-secs "${GENTS_REQUEST_TIMEOUT_SECS}" \
    --poll-secs 1 \
    >"${response_log}" 2>"${response_wait_attempt_log}" &
  waiter_pid=$!

  while process_is_running "${waiter_pid}"; do
    if ! process_is_running "${server_pid}"; then
      record_server_exit
      stop_waiter
      capture_diagnostics "server_lost_during_request"
      echo "Gents server exited during active request (${server_exit_description}); waiter cancelled; diagnostics=${diagnostic_log}" >&2
      exit 70
    fi
    sleep "${GENTS_SUPERVISION_POLL_SECS}"
  done

  waiter_status=0
  wait "${waiter_pid}" || waiter_status=$?
  waiter_pid=""
  if ! process_is_running "${server_pid}"; then
    record_server_exit
    capture_diagnostics "server_lost_during_request"
    echo "Gents server exited during active request (${server_exit_description}); diagnostics=${diagnostic_log}" >&2
    exit 70
  fi

  transient_waiter_failure=0
  if grep -Eq \
    'posting GraphQL to|reading GraphQL response|decoding GraphQL response|GraphQL request retries exhausted' \
    "${response_wait_attempt_log}"; then
    transient_waiter_failure=1
  fi
  printf '%s\n' "--- response waiter attempt $((waiter_restart_count + 1)) (status ${waiter_status}) ---" \
    >>"${response_wait_log}"
  cat "${response_wait_attempt_log}" >>"${response_wait_log}"

  if [ "${waiter_status}" -eq 0 ]; then
    rm -f "${response_wait_attempt_log}"
    break
  fi
  if [ "${transient_waiter_failure}" = "1" ] &&
    [ "${waiter_restart_count}" -lt "${GENTS_RESPONSE_WAITER_MAX_RESTARTS}" ]; then
    waiter_restart_count=$((waiter_restart_count + 1))
    echo "Gents response waiter exhausted transient GraphQL retries; restarting (${waiter_restart_count}/${GENTS_RESPONSE_WAITER_MAX_RESTARTS})" \
      | tee -a "${response_wait_log}" >&2
    sleep 1
    continue
  fi

  rm -f "${response_wait_attempt_log}"
  echo "Gents response waiter exited with status ${waiter_status}" >&2
  exit "${waiter_status}"
done

"${GENTS_BINARY}" utils debug request show \
  --home "${GENTS_HOME}" \
  --request-id "${request_id}" \
  --output json \
  >"${persisted_request_log}"

# Persist the response-derived outcome before projection; if projection
# cannot reopen the store, diagnostics still carry the outcome.
response_status=$(response_status "${response_log}")
outcome=$(classify_response "${response_log}")
write_outcome_json "${outcome}" "${response_status:-missing}"

"${GENTS_BINARY}" utils debug trace project \
  --home "${GENTS_HOME}" \
  --request-id "${request_id}" \
  --projection atif \
  --format native-json \
  --output-file "${trajectory_path}"
test -s "${trajectory_path}"

classification_reason=""
aggregate_token_budget_used=$(atif_final_metrics_extra_u64 \
  "${trajectory_path}" aggregate_token_budget_used)
normalized_outcome=$(normalize_token_budget_outcome \
  "${outcome}" "${aggregate_token_budget_used:-0}")
if [ "${normalized_outcome}" != "${outcome}" ]; then
  classification_reason="aggregate token budget was exhausted before any provider call retained chargeable usage"
fi
outcome=${normalized_outcome}

# `utils debug response wait` succeeds on any terminal response; infrastructure failures
# must not be handed to the verifier as a model zero, while agent-budget
# exhaustion (turns or aggregate tokens) returns the workspace for scoring.
# Genuine failures stay agent exceptions for retry/recovery.
if [ -n "${classification_reason}" ]; then
  write_outcome_json "${outcome}" "${response_status:-missing}" "${classification_reason}"
fi
case "${outcome}" in
  completed)
    printf 'gents request %s completed; trajectory=%s\n' "${request_id}" "${trajectory_path}"
    ;;
  max_turns_exhausted)
    echo "Gents request ${request_id} exhausted its ${GENTS_MAX_TURNS}-turn budget; returning the workspace for verification" >&2
    sed -n '/^[[:space:]]*"failure_reason":/p' "${response_log}" >&2 || true
    printf 'gents request %s reached the %s-turn limit; trajectory=%s\n' \
      "${request_id}" "${GENTS_MAX_TURNS}" "${trajectory_path}"
    ;;
  token_budget_exhausted)
    echo "Gents request ${request_id} exhausted its ${GENTS_MAX_TOTAL}-token aggregate budget; returning the workspace for verification" >&2
    sed -n '/^[[:space:]]*"failure_reason":/p' "${response_log}" >&2 || true
    printf 'gents request %s reached the %s-token aggregate limit; trajectory=%s\n' \
      "${request_id}" "${GENTS_MAX_TOTAL}" "${trajectory_path}"
    ;;
  compaction_provider_error)
    echo "Gents request ${request_id} terminated because both guided and strict fallback compaction failed" >&2
    sed -n '/^[[:space:]]*"failure_reason":/p' "${response_log}" >&2 || true
    exit 1
    ;;
  agent_error)
    echo "Gents request ${request_id} terminated with an error response" >&2
    sed -n '/^[[:space:]]*"failure_reason":/p' "${response_log}" >&2 || true
    exit 1
    ;;
  *)
    echo "Gents request ${request_id} returned unexpected response status: ${response_status:-missing}" >&2
    exit 1
    ;;
esac
