#!/usr/bin/env bash
set -euo pipefail

cache_dir="${RUNNER_TEMP:?}/trivy-cache"
mkdir -p "$cache_dir"

if (( $# == 0 )); then
  set -- iot-platform-{backend,gateway,simulator,frontend,alarm-receiver}:test
fi

for image in "$@"; do
  printf 'Scanning %s\n' "$image"
  docker save "$image" |
    docker run --rm -i --entrypoint /bin/sh -v "$cache_dir:/root/.cache/trivy" \
      aquasec/trivy:0.76.2 -ec '
        cat > /tmp/image.tar
        exec trivy image --input /tmp/image.tar --scanners vuln \
          --severity HIGH,CRITICAL --ignore-unfixed --exit-code 1
      '
done
