#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

export IOT_RUST_GATEWAY_TAG=${IOT_RUST_GATEWAY_TAG:-dev}
export IOT_RUST_GATEWAY_PLATFORM=linux/arm64
export IOT_LAYOUT_PROXY_IMAGE=${IOT_LAYOUT_PROXY_IMAGE:-iot-platform-frontend:test}
image=iot-platform-rust-gateway:$IOT_RUST_GATEWAY_TAG
[[ "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$image")" == linux/arm64 ]]

mkdir -p build/ci
fixture=$(mktemp -d "$PWD/build/ci/gateway-layout.XXXXXX")
project="iot-rust-gateway-layout-$(openssl rand -hex 6)"
export IOT_PRIVATE_LINK_STATE="$fixture/link"
export IOT_EDGE_STORAGE="$IOT_PRIVATE_LINK_STATE/storage"
export IOT_HTTP_PORT=0
marker="$IOT_EDGE_STORAGE/.iot-edge-storage"
umask 077

stack() {
  docker compose --env-file "$fixture/stack.env" -p "$project" --profile test \
    -f compose.yaml -f compose.private-link.yaml -f compose.rust-gateway.yaml \
    -f "$fixture/layout.yaml" "$@"
}

cleanup() {
  local status=$?
  if [[ -f "$fixture/layout.yaml" ]]; then
    if (( status != 0 )); then
      stack logs --no-color --tail 30 backend edge-uplink cloud-uplink mosquitto gateway >&2 || true
    fi
    stack down --volumes || return
  fi
  rm -rf "$fixture"
}
trap cleanup EXIT

bash scripts/private-link-init.sh "$IOT_PRIVATE_LINK_STATE" "$IOT_EDGE_STORAGE"
printf 'IOT_STACK_DB_PASSWORD=%s\nIOT_STACK_MQTT_HEALTH_PASSWORD=%s\n' \
  "$(openssl rand -hex 24)" "$(openssl rand -hex 24)" > "$fixture/stack.env"
for tenant in A B; do
  printf 'IOT_STACK_GATEWAY_%s_TOKEN=%s\nIOT_STACK_GATEWAY_%s_MQTT_PASSWORD=%s\n' \
    "$tenant" "$(openssl rand -hex 24)" "$tenant" "$(openssl rand -hex 24)" >> "$fixture/stack.env"
done
mkdir -m 755 "$fixture/registry"
cat > "$fixture/registry/registry.acl" <<'ACL'
user scaffold_health
topic read iot/scaffold/health
user gateway-a
topic read iot/v1/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa/+/+/telemetry
user gateway-b
topic read iot/v1/bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb/+/+/telemetry
ACL
cat > "$fixture/cloud-fixture.conf" <<'NGINX'
server {
    listen 8080;
    location = /internal/v1/registry {
        return 200 'cloud fixture reached';
    }
}
NGINX
chmod 644 "$fixture/registry/registry.acl" "$fixture/cloud-fixture.conf"
export IOT_LAYOUT_FIXTURE="$fixture"
cat > "$fixture/layout.yaml" <<'YAML'
services:
  backend:
    image: ${IOT_LAYOUT_PROXY_IMAGE:?}
    build: !reset null
    depends_on: !reset {}
    environment: !reset {}
    healthcheck: !reset null
    volumes:
      - ${IOT_LAYOUT_FIXTURE:?}/cloud-fixture.conf:/etc/nginx/conf.d/default.conf:ro
  mosquitto:
    depends_on: !reset {}
    volumes: !override
      - ./config/mosquitto/stack.conf:/mosquitto/config/stack.conf:ro
      - ${IOT_LAYOUT_FIXTURE:?}/registry:/run/iot-registry:ro
      - mqtt-data:/mosquitto/data
  edge-uplink:
    image: ${IOT_LAYOUT_PROXY_IMAGE:?}
  cloud-uplink:
    image: ${IOT_LAYOUT_PROXY_IMAGE:?}
YAML

# Exercise the real private-link proxies and broker with a small deterministic cloud fixture.
stack up -d --no-build --pull never --wait --wait-timeout 40 \
  gateway mosquitto backend edge-uplink cloud-uplink
gateway=$(stack ps -q gateway)
docker inspect "$gateway" | jq -e --arg image "$image" '
  .[0] | .HostConfig.NanoCpus == 4000000000
  and .Config.Image == $image
  and any(.Mounts[]; .Type == "bind" and .Destination == "/var/lib/iot" and .RW)
  and (.NetworkSettings.Networks | keys | map(split("_")[-1]) | sort) == ["edge-api", "sensors"]
' > /dev/null
stack exec -T gateway busybox nc -z -w 3 mosquitto 1883
connected=0
for attempt in {1..10}; do
  connected=$(stack exec -T gateway wget -qT 3 -O - http://127.0.0.1:8080/actuator/prometheus |
    awk '/^iot_gateway_mqtt_connected\{/ && $NF == 1 {n++} END {print n+0}')
  if [[ "$connected" == 2 ]]; then break; fi
  sleep 1
done
[[ "$connected" == 2 ]]
stack exec -T gateway wget -qT 5 -O - http://edge-listener:8081/internal/v1/registry |
  grep -Fx 'cloud fixture reached'
if unauthorized=$(stack exec -T edge-uplink wget -ST 5 --no-check-certificate -O /dev/null \
  https://cloud-uplink:8443/internal/v1/registry 2>&1); then
  printf '%s\n' 'Cloud accepted a client without a certificate.' >&2
  exit 1
fi
[[ "$unauthorized" == *'400 Bad Request'* ]]

mv "$marker" "$marker.disabled"
if stack up -d --no-deps --no-build --pull never --force-recreate --wait --wait-timeout 15 gateway; then
  printf '%s\n' 'Gateway started without the initialized storage marker.' >&2
  exit 1
fi
stack logs --no-color gateway | grep -F 'Gateway storage mount is missing, uninitialized or read-only'
mv "$marker.disabled" "$marker"
stack up -d --no-deps --no-build --pull never --force-recreate --wait --wait-timeout 20 gateway

jq -n --arg image "$image" \
  '{image: $image, platform: "linux/arm64", cpus: 4, broker_reachable: true,
    private_link_verified: true, client_certificate_required: true, storage_mount_verified: true}' \
  > build/ci/rust-gateway-layout.json
