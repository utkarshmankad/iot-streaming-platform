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
python3 scripts/ci/rust-registry.py \
  "$(stack port backend 8080 | tail -1 | cut -d: -f2)" \
  "$(stack port backend-rust 8080 | tail -1 | cut -d: -f2)" \
  > build/ci/rust-registry.json
