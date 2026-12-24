#!/bin/sh
# Harbor's async cleanup can be terminated with the controller's event loop,
# leaving task containers behind; this wrapper force-removes only new Harbor
# Compose projects when Harbor exits, including on INT/TERM.
set -eu

: "${HARBOR_BIN:=harbor}"
: "${HARBOR_HEALTHCHECK_URL:=}"
: "${HARBOR_HEALTHCHECK_INTERVAL_SECS:=15}"
: "${HARBOR_HEALTHCHECK_FAILURE_LIMIT:=3}"

baseline_file=$(mktemp "${TMPDIR:-/tmp}/gents-harbor-projects.XXXXXX")
health_failed_file=$(mktemp "${TMPDIR:-/tmp}/gents-harbor-health.XXXXXX")
harbor_pid=""
health_pid=""

compose_projects() {
  docker ps -a --format '{{.Label "com.docker.compose.project"}}' |
    sed -n '/[^[:space:]]/p' |
    sort -u
}

compose_projects >"${baseline_file}"

# shellcheck disable=SC2329 # invoked from cleanup trap
# shellcheck disable=SC2317  # invoked indirectly via EXIT/INT/TERM trap
cleanup_new_projects() {
  compose_projects | while IFS= read -r project; do
    case "${project}" in
      *__env) ;;
      *) continue ;;
    esac
    if grep -Fqx "${project}" "${baseline_file}"; then
      continue
    fi

    container_ids=$(docker ps -aq --filter "label=com.docker.compose.project=${project}")
    if [ -n "${container_ids}" ]; then
      printf '%s\n' "${container_ids}" | xargs docker rm -f >/dev/null 2>&1 || true
    fi
    network_ids=$(docker network ls -q --filter "label=com.docker.compose.project=${project}")
    if [ -n "${network_ids}" ]; then
      printf '%s\n' "${network_ids}" | xargs docker network rm >/dev/null 2>&1 || true
    fi
    volume_ids=$(docker volume ls -q --filter "label=com.docker.compose.project=${project}")
    if [ -n "${volume_ids}" ]; then
      printf '%s\n' "${volume_ids}" | xargs docker volume rm -f >/dev/null 2>&1 || true
    fi
  done
}

# shellcheck disable=SC2329 # invoked via trap below
# shellcheck disable=SC2317  # invoked indirectly via EXIT/INT/TERM trap
cleanup() {
  status=$?
  trap - EXIT INT TERM
  if [ -n "${health_pid}" ] && kill -0 "${health_pid}" >/dev/null 2>&1; then
    kill "${health_pid}" >/dev/null 2>&1 || true
    wait "${health_pid}" >/dev/null 2>&1 || true
  fi
  if [ -n "${harbor_pid}" ] && kill -0 "${harbor_pid}" >/dev/null 2>&1; then
    kill "${harbor_pid}" >/dev/null 2>&1 || true
    wait "${harbor_pid}" >/dev/null 2>&1 || true
  fi
  cleanup_new_projects
  rm -f "${baseline_file}" "${health_failed_file}"
  exit "${status}"
}
trap cleanup EXIT INT TERM

monitor_health() {
  failures=0
  while kill -0 "${harbor_pid}" >/dev/null 2>&1; do
    if curl -fsS --max-time 5 "${HARBOR_HEALTHCHECK_URL}" >/dev/null 2>&1; then
      failures=0
    else
      failures=$((failures + 1))
      echo "Harbor dependency health check failed (${failures}/${HARBOR_HEALTHCHECK_FAILURE_LIMIT}): ${HARBOR_HEALTHCHECK_URL}" >&2
      if [ "${failures}" -ge "${HARBOR_HEALTHCHECK_FAILURE_LIMIT}" ]; then
        echo "Stopping Harbor because its dependency remained unhealthy" >&2
        printf '%s\n' "${HARBOR_HEALTHCHECK_URL}" >"${health_failed_file}"
        kill "${harbor_pid}" >/dev/null 2>&1 || true
        return
      fi
    fi
    sleep "${HARBOR_HEALTHCHECK_INTERVAL_SECS}"
  done
}

if [ -n "${HARBOR_HEALTHCHECK_URL}" ]; then
  command -v curl >/dev/null 2>&1 || {
    echo "HARBOR_HEALTHCHECK_URL requires curl" >&2
    exit 2
  }
  curl -fsS --max-time 5 "${HARBOR_HEALTHCHECK_URL}" >/dev/null || {
    echo "Harbor dependency is unhealthy before launch: ${HARBOR_HEALTHCHECK_URL}" >&2
    exit 69
  }
fi

"${HARBOR_BIN}" "$@" &
harbor_pid=$!
if [ -n "${HARBOR_HEALTHCHECK_URL}" ]; then
  monitor_health &
  health_pid=$!
fi

run_status=0
wait "${harbor_pid}" || run_status=$?
harbor_pid=""
if [ -n "${health_pid}" ] && kill -0 "${health_pid}" >/dev/null 2>&1; then
  kill "${health_pid}" >/dev/null 2>&1 || true
  wait "${health_pid}" >/dev/null 2>&1 || true
fi
health_pid=""
if [ -s "${health_failed_file}" ]; then
  run_status=70
fi
exit "${run_status}"
