#!/usr/bin/env bash
# Start the core and the GitHub App, send a signed `issues.labeled` webhook,
# and require the dry-run comment to contain the placeholder plan.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
server_pid=""
app_pid=""

cleanup() {
  if [[ -n "${server_pid}" ]]; then
    kill "${server_pid}" 2>/dev/null || true
  fi
  if [[ -n "${app_pid}" ]]; then
    kill "${app_pid}" 2>/dev/null || true
  fi
  rm -rf "${tmp}"
}
trap cleanup EXIT

free_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'
}

wait_http() {
  local url=$1
  local log=$2
  local _i
  for _i in $(seq 1 50); do
    if curl -sf "${url}" >/dev/null; then
      return 0
    fi
    sleep 0.1
  done
  echo "timed out waiting for ${url}" >&2
  echo "----- ${log} -----" >&2
  cat "${log}" >&2 || true
  return 1
}

core_port=$(free_port)
app_port=$(free_port)
secret="smoke-webhook-secret"
token="smoke-token"

echo "building factory-server"
# Offline mode keeps this build off the database. The smoke server uses memory.
SQLX_OFFLINE=true cargo build -p factory-server --manifest-path "${root}/Cargo.toml"

FACTORY_BIND="127.0.0.1:${core_port}" \
FACTORY_STORE="memory" \
FACTORY_TRIGGER_LABEL="factory" \
FACTORY_API_TOKEN="${token}" \
  "${root}/target/debug/factory-server" >"${tmp}/server.log" 2>&1 &
server_pid=$!

wait_http "http://127.0.0.1:${core_port}/health" "${tmp}/server.log"

(
  cd "${root}/apps/github-app"
  export GITHUB_APP_HOST="127.0.0.1"
  export GITHUB_APP_PORT="${app_port}"
  export GITHUB_WEBHOOK_SECRET="${secret}"
  export FACTORY_API_URL="http://127.0.0.1:${core_port}"
  export FACTORY_API_TOKEN="${token}"
  export FACTORY_DRY_RUN="true"
  export FACTORY_TRIGGER_LABEL="factory"
  exec node --import tsx src/index.ts
) >"${tmp}/app.log" 2>&1 &
app_pid=$!

wait_http "http://127.0.0.1:${app_port}/health" "${tmp}/app.log"

(
  cd "${root}/apps/github-app"
  GITHUB_APP_PORT="${app_port}" GITHUB_WEBHOOK_SECRET="${secret}" \
    node --import tsx scripts/demo-webhook.ts
)

if ! grep -q "Software Factory plan" "${tmp}/app.log"; then
  echo "dry-run comment was not logged" >&2
  cat "${tmp}/app.log" >&2
  exit 1
fi
if ! grep -q "Add a health endpoint" "${tmp}/app.log"; then
  echo "plan summary did not include the issue title" >&2
  cat "${tmp}/app.log" >&2
  exit 1
fi
if ! grep -q "stub-planner-v0" "${tmp}/app.log"; then
  echo "plan did not name the stub model" >&2
  cat "${tmp}/app.log" >&2
  exit 1
fi
if ! grep -q "plan-only" "${tmp}/app.log"; then
  echo "missing factory.yml did not produce a plan-only comment" >&2
  cat "${tmp}/app.log" >&2
  exit 1
fi

echo "smoke ok: labeled issue reached the core and produced a placeholder plan"
