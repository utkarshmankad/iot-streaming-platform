#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
export PYTHONDONTWRITEBYTECODE=1

fixture_only=false
restore_backend=java
restore_gateway=java
case "${1:-}" in
  "") ;;
  --fixture-only) fixture_only=true; shift ;;
  --verify-rust) restore_backend=rust; shift ;;
  --verify-rust-stack) restore_backend=rust; restore_gateway=rust; shift ;;
esac
if (( $# )); then
  printf '%s\n' 'Usage: scripts/ci/recovery.sh [--fixture-only|--verify-rust|--verify-rust-stack]' >&2
  exit 2
fi
keep_fixture=false
restore_started=false

label=label=com.docker.compose.project=iot-platform-ci
if [[ -f .env.backup-test || -n "$(docker ps -aq --filter "$label")$(docker volume ls -q --filter "$label")" ]]; then
  printf '%s\n' 'Point-in-time drill needs a fresh, unconfigured test project.' >&2
  exit 1
fi
mkdir -p build/ci
target=$(mktemp -d "$PWD/build/ci/recovery-target.XXXXXX")
stamp=$(openssl rand -hex 4)
restore_name="ci-$stamp"
project="iot-restore-$restore_name"
restore_port=18084
export IOT_STACK_IMAGE_TAG=test
if [[ "$restore_gateway" == rust ]]; then
  export IOT_RUST_GATEWAY_TAG=dev IOT_RUST_GATEWAY_PLATFORM=linux/amd64
fi

source_db() {
  docker compose -f compose.yaml --env-file .env.test --profile test -p iot-platform-ci exec -T timescaledb \
    psql -XqAt -U iot -d iot -v ON_ERROR_STOP=1 -c "$1"
}
archive_move() {
  docker compose -f compose.yaml --env-file .env.test --profile test -p iot-platform-ci exec -T --user 0:0 timescaledb \
    mv "/archive/$system_id/$1" "/archive/$system_id/$2"
}
restore_stack() {
  local overlays=(-f compose.yaml)
  if [[ "$restore_gateway" == rust ]]; then overlays+=(-f compose.rust-gateway.yaml); fi
  overlays+=(-f compose.recovery.yaml)
  if [[ "$restore_backend" == rust ]]; then overlays+=(-f compose.rust-backend.yaml); fi
  IOT_HTTP_PORT=$restore_port IOT_RESTORE_WAL="$target/wal/$system_id" \
    docker compose --env-file "$target/$backup_id/stack.env" --profile test -p "$project" \
    "${overlays[@]}" "$@"
}
restored_db() {
  restore_stack exec -T timescaledb psql -XqAt -U iot -d iot -v ON_ERROR_STOP=1 -c "$1"
}
cleanup() {
  if [[ "$restore_started" == true ]]; then
    restore_stack logs --no-color > build/ci/recovery-compose.log 2>&1 || true
    restore_stack down --volumes || true
  fi
  ./scripts/stack.sh test reset || true
  rm -f .env.backup-test
  if [[ "$keep_fixture" == true ]]; then
    return
  fi
  if [[ -d "$target/wal" ]]; then
    # The PostgreSQL UID owns the archive subdirectories on Linux.
    docker run --rm --pull never --network none --user 0:0 --entrypoint /bin/sh \
      --mount "type=bind,src=$target/wal,dst=/archive" timescale/timescaledb:2.27.0-pg17 \
      -ec 'find /archive -type d -exec chmod a+w {} +' || true
  fi
  rm -rf "$target"
}
trap cleanup EXIT
python3 scripts/recovery.py test configure "$target"
./scripts/stack.sh test up-built

source_filter=""
if [[ "$restore_gateway" == rust ]]; then
  cat > "$target/source-gateway.yaml" <<'YAML'
services:
  gateway:
    command: !reset null
YAML
  docker compose --env-file .env.test --profile test -p iot-platform-ci \
    -f compose.yaml -f compose.rust-backend.yaml -f compose.rust-gateway.yaml \
    -f "$target/source-gateway.yaml" up -d --no-deps --no-build --pull never \
    --force-recreate --wait --wait-timeout 90 backend gateway frontend
  source_cutoff=$(source_db 'SELECT clock_timestamp()')
  source_filter="WHERE backend_received_at > '$source_cutoff'"
fi

wait_for() {
  local query=$1 expected=$2 attempt
  for attempt in {1..30}; do
    if [[ "$(source_db "$query")" == "$expected" ]]; then return; fi
    sleep 1
  done
  printf '%s\n' 'Live backup fixture did not become ready.' >&2
  return 1
}

wait_for "SELECT count(DISTINCT tenant_id) FROM telemetry.readings $source_filter" 2
source_db "CREATE TABLE public.recovery_fixture (sample text PRIMARY KEY);
  INSERT INTO public.recovery_fixture VALUES ('base')"
# Cache the registry through ordinary ingest before creating the delivery partition.
docker compose -f compose.yaml --env-file .env.test --profile test -p iot-platform-ci stop backend
source_db "INSERT INTO registry.commands (tenant_id,command_id,sensor_id,device_id,gateway_id,operator_id,
      idempotency_key,version,requested_enabled,created_at,expires_at)
  SELECT s.tenant_id,'00000000-0000-4000-8000-000000000044',s.sensor_id,d.device_id,
         d.gateway_id,m.operator_id,'restore-fixture',77,false,now(),now()+interval '1 hour'
  FROM registry.sensors s JOIN registry.devices d USING(tenant_id,device_id)
  JOIN registry.operator_memberships m USING(tenant_id)
  ORDER BY s.tenant_id,s.sensor_id LIMIT 1"
both_queues_populated=false
for attempt in {1..20}; do
  if docker compose -f compose.yaml --env-file .env.test --profile test -p iot-platform-ci exec -T gateway \
      wget -qO- http://127.0.0.1:8080/actuator/prometheus |
      awk '/^iot_gateway_spool_events\{tenant="/ && $NF > 0 { n++ } END { exit n != 2 }'; then
    both_queues_populated=true
    break
  fi
  sleep 1
done
if [[ "$both_queues_populated" == false ]]; then
  printf '%s\n' 'Both test tenants must have queued gateway readings for the migration fixture.' >&2
  exit 1
fi
backup_id=$(python3 scripts/recovery.py test take | tail -1)
[[ -n "$backup_id" ]]
system_id=$(jq -er .database.system_id "$target/$backup_id/manifest.json")
manifest="$target/$backup_id/manifest.json"
jq -e '.queued.gateway | length == 2 and all(.[]; . > 0)' "$manifest" >/dev/null
python3 scripts/recovery.py test verify "$backup_id" >/dev/null

# Capture the baseline fixture metadata when the source uses Java.
if [[ "$restore_gateway" == java ]]; then
  committed=$(source_db "SELECT json_object_agg(tenant_id, n)
    FROM (SELECT tenant_id, count(*) AS n FROM telemetry.readings GROUP BY tenant_id) AS counts")
  jq --argjson committed "$committed" '{
    java_revision: .repository_revision,
    database_version: .database,
    committed_per_tenant: $committed,
    gateway_queued_per_tenant: .queued.gateway,
    files: (.files | with_entries(select(.key == "database.tar.gz" or .key == "gateway.sqlite"))),
    verified_utc
  }' "$manifest" > build/ci/migration-fixtures.json
fi

# Keep the full verified bundle only when explicitly requested for a local drill.
if [[ "$fixture_only" == true ]]; then
  keep_fixture=true
  printf 'Verified Java fixture: %s/%s\n' "$target" "$backup_id"
  exit 0
fi

source_db "INSERT INTO public.recovery_fixture VALUES ('wanted')"
recovery_time=$(source_db "SELECT clock_timestamp()")
sleep 1
source_db "INSERT INTO public.recovery_fixture VALUES ('too-late')"
segment=$(source_db "SELECT pg_walfile_name(pg_current_wal_insert_lsn())")
source_db 'SELECT pg_switch_wal()' >/dev/null
for attempt in {1..45}; do
  [[ -f "$target/wal/$system_id/$segment.gz" ]] && break
  sleep 1
done
[[ -f "$target/wal/$system_id/$segment.gz" ]]
restore_started=true
report=$(python3 scripts/recovery.py test restore "$backup_id" "$restore_name" \
  --target-time "$recovery_time" --port "$restore_port" --backend "$restore_backend" \
  --gateway "$restore_gateway" | tail -1)
[[ "$(restored_db "SELECT string_agg(sample,',' ORDER BY sample) FROM public.recovery_fixture")" == 'base,wanted' ]]
[[ "$(restored_db "SELECT status FROM registry.commands WHERE command_id='00000000-0000-4000-8000-000000000044'")" == "superseded" ]]
[[ "$(restored_db "SELECT version_floor>77 FROM registry.restore_generations")" == "t" ]]
[[ "$(source_db 'SELECT count(*) FROM public.recovery_fixture')" == 3 ]]
curl -fsS "http://127.0.0.1:$restore_port/healthz" | grep -Fx ok
if [[ "$restore_backend" == rust ]]; then
  rust_image=$(docker image inspect --format '{{.Id}}' iot-platform-rust-backend:dev)
  [[ "$(docker inspect --format '{{.Image}}' "$(restore_stack ps -q backend)")" == "$rust_image" ]]
fi

# The isolated hold serves browser reads and blocks mutating sensor controls.
python3 scripts/ci/recovery_browser.py .env.test "$restore_port" hold
python3 scripts/recovery.py test resume "$restore_name" --drain-seconds 90
python3 scripts/ci/recovery_browser.py .env.test "$restore_port" resumed
if [[ "$restore_backend" == rust ]]; then
  [[ "$(docker inspect --format '{{.Image}}' "$(restore_stack ps -q backend)")" == "$rust_image" ]]
fi
if [[ "$restore_gateway" == rust ]]; then
  rust_gateway_image=$(docker image inspect --format '{{.Id}}' iot-platform-rust-gateway:dev)
  [[ "$(docker inspect --format '{{.Image}}' "$(restore_stack ps -q gateway)")" == "$rust_gateway_image" ]]
fi
incident_at=$(source_db "SELECT clock_timestamp()")
python3 scripts/recovery.py test measure-rpo "$restore_name" --incident-at "$incident_at"
jq -e '.hold == false and .seconds_to_queryable > 0 and .seconds_to_confirm_backlog >= 0
  and (.tenant_inventory | length == 2)
  and (.queues_after_replay | length > 0 and all(.[]; .unconfirmed == 0))' "$report" >/dev/null
if [[ "$restore_gateway" == rust ]]; then
  jq -e '.backend == "rust" and .gateway == "rust"' "$report" >/dev/null
  jq '. + {source_backend: "rust", source_gateway: "rust"}' "$report" > build/ci/rust-stack-recovery.json
elif [[ "$restore_backend" == rust ]]; then
  jq -e '.backend == "rust" and (.queues_after_replay | all(.[]; .unconfirmed == 0))' "$report" >/dev/null
  cp "$report" build/ci/rust-recovery.json
else
  cp "$report" build/ci/recovery.json
fi

# Missing checkpoint WAL must fail checksum verification before recovery starts.
checkpoint_wal=$(jq -er .checkpoint_wal.name "$target/$backup_id/manifest.json")
archive_move "$checkpoint_wal" "$checkpoint_wal.fixture"
if python3 scripts/recovery.py test verify "$backup_id"; then
  printf '%s\n' 'Expected verification to reject the incomplete archive.' >&2
  exit 1
fi
archive_move "$checkpoint_wal.fixture" "$checkpoint_wal"

# A modified SQLite snapshot must fail verification before it can be restored.
printf 'damage' >> "$target/$backup_id/gateway.sqlite"
if python3 scripts/recovery.py test verify "$backup_id"; then
  printf '%s\n' 'Expected the tampered snapshot to fail verification.' >&2
  exit 1
fi
printf '%s\n' 'Point-in-time recovery, isolated control replay, tenant boundaries and checksum rejection passed.'
