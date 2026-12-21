#!/usr/bin/env bash
set -euo pipefail

project=iot-platform-local
label="label=com.docker.compose.project=$project"
if [[ -e .env.stack ]] || [[ -n "$(docker ps -aq --filter "$label")$(docker volume ls -q --filter "$label")$(docker network ls -q --filter "$label")" ]]; then
  printf '%s\n' 'Default-runtime smoke requires a disposable checkout and unused local project.' >&2
  exit 1
fi
export IOT_HTTP_PORT=18087
export IOT_STACK_IMAGE_TAG=local
for service in backend gateway simulator frontend alarm-receiver; do
  docker tag "iot-platform-$service:test" "iot-platform-$service:local"
done
for service in backend gateway; do
  docker tag "iot-platform-rust-$service:dev" "iot-platform-rust-$service:local"
done
cleanup() {
  ./scripts/stack.sh local reset
}
trap cleanup EXIT

stack() {
  docker compose --env-file .env.stack --project-name "$project" --profile local \
    -f compose.yaml -f compose.override.yaml "$@"
}

./scripts/stack.sh local up-built
for service in backend gateway; do
  identifier="$(stack ps -q "$service")"
  [[ "$(docker inspect --format '{{.Config.Image}}' "$identifier")" == "iot-platform-rust-$service:local" ]]
done
[[ "$(docker inspect --format '{{.HostConfig.NanoCpus}}' "$(stack ps -q gateway)")" == 4000000000 ]]

curl --fail --silent --show-error "http://127.0.0.1:$IOT_HTTP_PORT/healthz" | grep -Fx ok
for attempt in {1..30}; do
  if [[ "$(stack exec -T timescaledb psql -XqAt -U iot -d iot -c 'SELECT count(DISTINCT tenant_id) FROM telemetry.readings')" == 2 ]]; then
    printf '%s\n' 'Default Rust deployment committed telemetry for both tenants.'
    break
  fi
  if [[ "$attempt" == 30 ]]; then exit 1; fi
  sleep 1
done

# The Java rollback uses the same project, credentials and durable volume names.
./scripts/stack.sh local-java up-built
for service in backend gateway; do
  identifier="$(stack ps -q "$service")"
  [[ "$(docker inspect --format '{{.Config.Image}}' "$identifier")" == "iot-platform-$service:local" ]]
done
[[ "$(stack exec -T timescaledb psql -XqAt -U iot -d iot -c 'SELECT count(DISTINCT tenant_id) FROM telemetry.readings')" == 2 ]]
./scripts/stack.sh local up-built
for service in backend gateway; do
  identifier="$(stack ps -q "$service")"
  [[ "$(docker inspect --format '{{.Config.Image}}' "$identifier")" == "iot-platform-rust-$service:local" ]]
done
