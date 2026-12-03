#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

label=label=com.docker.compose.project=iot-platform-ci
if [[ -e .env.backup-test || -n "$(docker ps -aq --filter "$label")$(docker volume ls -q --filter "$label")" ]]; then
  printf '%s\n' 'Rust registry parity needs a fresh test Compose project.' >&2
  exit 1
fi

export IOT_STACK_IMAGE_TAG=test IOT_HTTP_PORT=0 PYTHONDONTWRITEBYTECODE=1
stack() {
  docker compose --env-file .env.test -p iot-platform-ci --profile test \
    -f compose.yaml -f compose.rust-registry.yaml "$@"
}
fixture=$(mktemp -d)
cleanup() {
  if [[ -f .env.test ]]; then
    stack down --volumes
  fi
  rm -rf "$fixture"
}
trap cleanup EXIT
./scripts/stack.sh test up-built
stack stop simulator gateway
stack build backend-rust
stack up -d --no-build --pull never --wait --wait-timeout 90 backend backend-rust

for name in registry.acl simulator.tsv; do
  stack cp "registry-provision:/var/lib/iot/$name" "$fixture/java-$name"
done
for attempt in 1 2; do
  stack up --no-deps --no-build --force-recreate --exit-code-from registry-provision-rust registry-provision-rust
  for name in registry.acl simulator.tsv; do
    stack cp "registry-provision-rust:/tmp/iot-registry/$name" "$fixture/rust-$name"
    cmp "$fixture/java-$name" "$fixture/rust-$name"
  done
done

mkdir -p build/ci
java_port=$(stack port backend 8080 | tail -1 | cut -d: -f2)
rust_port=$(stack port backend-rust 8080 | tail -1 | cut -d: -f2)
python3 scripts/ci/rust-registry.py "$java_port" "$rust_port" > build/ci/rust-registry.json
python3 scripts/ci/rust-browser.py "$java_port" "$rust_port" > build/ci/rust-browser.json
IOT_CONTROL_RESTORE_HOLD=true IOT_TRENDS_PER_TENANT_PER_MINUTE=1 stack up -d --no-deps --no-build --pull never --wait \
  --wait-timeout 90 backend-rust
rust_port=$(stack port backend-rust 8080 | tail -1 | cut -d: -f2)
python3 scripts/ci/rust-browser.py --hold "$rust_port" > build/ci/rust-browser-hold.json

# Only the disposable hosted project's backend changes. The Java gateway and simulator
# keep their original volumes and return through the existing React/Nginx entry point.
stack -f compose.rust-backend.yaml up -d --no-deps --no-build --pull never --wait --wait-timeout 90 backend
stack -f compose.rust-backend.yaml up -d --no-deps --no-build --pull never --force-recreate \
  --wait --wait-timeout 90 frontend
stack up -d --no-deps --no-build --pull never --wait --wait-timeout 90 simulator gateway
dashboard_port=$(stack port frontend 8080 | tail -1 | cut -d: -f2)
python3 scripts/ci/rust-browser.py --live "$dashboard_port" > build/ci/rust-browser-live.json
stack exec -T backend wget -qO- http://127.0.0.1:8080/actuator/prometheus |
  awk '/^iot_ingest_gateway_to_commit_seconds_count / && $NF > 0 { ingest=1 }
       /^iot_command_ack_seconds_count / && $NF >= 2 { commands=1 }
       /^http_server_requests_seconds_count\{/ && /uri="\/api\/v1\/trends"/ && $NF > 0 { trends=1 }
       END { exit !(ingest && commands && trends) }'

# Exercise the same private alert path used by the Java reference deployment.
IOT_HTTP_PORT="$dashboard_port" bash scripts/ci/alarms.sh
mv build/ci/alarms.ndjson build/ci/rust-alarms.ndjson
