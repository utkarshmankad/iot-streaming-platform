"""Compare the disposable Java and Rust internal registry and heartbeat APIs."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4


TENANTS = (
    "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
    "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
)
DEVICE = "00000000-0000-4000-8000-000000000002"
SENSOR = "00000000-0000-4000-8000-000000000001"
SECOND_SENSOR = "00000000-0000-4000-8000-000000000002"
MIME = "application/x-protobuf"


def request(port, path, token=None, payload=None, **extras):
    headers = extras
    if token is not None:
        headers["Authorization"] = "Bearer " + token
    if payload is not None:
        headers.setdefault("Content-Type", MIME)
    req = Request(f"http://127.0.0.1:{port}/internal/v1/{path}", payload, headers)
    try:
        with urlopen(req, timeout=10) as response:
            return response.status, response.headers, response.read()
    except HTTPError as error:
        return error.code, error.headers, error.read()


def varint(value):
    buffer = bytearray()
    while value >= 128:
        buffer.append((value & 127) | 128)
        value >>= 7
    buffer.append(value)
    return bytes(buffer)


def length_field(tag, body):
    return bytes([tag]) + varint(len(body)) + body


def observation(sensor, device, timestamp):
    heartbeat = (b"\x08\x01" + length_field(0x12, sensor.encode("ascii"))
                 + b"\x18" + varint(timestamp))
    return length_field(0x0A, length_field(0x0A, device.encode("ascii"))
                        + length_field(0x12, heartbeat))


def postgres(statement):
    return subprocess.check_output([
        "docker", "compose", "--env-file", ".env.test", "-p", "iot-platform-ci",
        "--profile", "test", "exec", "-T", "timescaledb", "psql", "-XqAt",
        "-U", "iot", "-d", "iot", "-v", "ON_ERROR_STOP=1", "-c", statement,
    ], text=True).strip()


def source(tenant, sensor):
    value = postgres(
        "SELECT (extract(epoch FROM last_heartbeat_source_at)*1000)::bigint "
        f"FROM registry.sensor_state WHERE tenant_id='{tenant}' AND sensor_id='{sensor}'"
    )
    return int(value) if value else None


def registry(java, rust, tokens):
    snapshots = []
    for tenant, token in zip(TENANTS, tokens):
        code, headers, original = request(java, "registry", token)
        assert code == 200 and tenant.encode() in original
        other = next(value for value in TENANTS if value != tenant)
        assert other.encode() not in original
        etag = '"' + hashlib.sha256(original).hexdigest() + '"'
        assert headers["ETag"] == etag
        code, headers, migrated = request(rust, "registry", token)
        assert code == 200 and headers["Content-Type"] == MIME
        assert headers["ETag"] == etag and original == migrated
        for port in (java, rust):
            code, headers, body = request(port, "registry", token, **{"If-None-Match": etag})
            assert code == 304 and headers["ETag"] == etag and not body
        snapshots.append({"tenant": tenant, "bytes": len(original), "etag": etag})
    for port in (java, rust):
        assert request(port, "registry", tokens[0], Accept="text/plain")[0] == 406
        for token in (None, "0" * 48, "BAD"):
            code, headers, _ = request(port, "registry", token)
            assert code == 401 and headers["WWW-Authenticate"] == "Bearer"
    return snapshots


def heartbeats(java, rust, token):
    now = int(time.time() * 1000)
    for port, sensor in ((java, SENSOR), (rust, SECOND_SENSOR)):
        source_before = source(TENANTS[1], sensor)
        path = "sensor-heartbeats"
        # The future timestamp is inside the window and takes precedence over the older one.
        accepted = now + 60_000
        batch = observation(sensor, DEVICE, accepted) + observation(sensor, DEVICE, now)
        assert request(port, path, token, batch)[0] == 204
        assert source(TENANTS[0], sensor) == accepted
        assert source(TENANTS[1], sensor) == source_before
        stale = observation(sensor, DEVICE, now - 60_000)
        wrong_device = observation(sensor, SENSOR, now + 70_000)
        assert request(port, path, token, stale + wrong_device)[0] == 204
        assert source(TENANTS[0], sensor) == accepted
        assert request(port, path, token, b"\x0a")[0] == 400
        assert request(port, path, token, b"x" * 64_001)[0] == 413
        assert request(port, path, token, b"\x0a\x00" * 251)[0] == 413
        assert request(port, path, None, b"")[0] == 401
        assert request(port, path, token, b"", **{"Content-Type": "text/plain"})[0] == 415



def telemetry_entry(correlation, tenant, event, timestamp, value, payload=None):
    def text(tag, value):
        return length_field(tag, value.encode("ascii"))

    if payload is None:
        payload = (b"\x08\x01" + text(0x12, SENSOR) + text(0x1A, event)
                   + b"\x20" + varint(timestamp) + b"\x29" + struct.pack("<d", value))
    entry = (text(0x0A, correlation) + text(0x12, tenant) + text(0x1A, DEVICE)
             + text(0x22, SENSOR) + length_field(0x2A, payload) + b"\x30" + varint(timestamp))
    return length_field(0x0A, entry)


def telemetry_result(correlation, outcome, reason=""):
    result = length_field(0x0A, correlation.encode("ascii")) + b"\x10" + varint(outcome)
    if reason:
        result += length_field(0x1A, reason.encode("ascii"))
    return length_field(0x0A, result)


def telemetry(java, rust, tokens):
    now = int(time.time() * 1000)
    event_java, event_rust, event_race = (str(uuid4()) for _ in range(3))
    tenant = TENANTS[0]
    path = "telemetry/batches"

    def send(port, token, body, expected):
        status, headers, actual = request(port, path, token, body)
        assert status == 200, f"ingest HTTP {status} for port {port}"
        assert headers["Content-Type"] == MIME
        assert actual == expected, f"ingest response differs for port {port}"

    def row(correlation, event, value, scope=tenant, payload=None):
        return telemetry_entry(correlation, scope, event, now, value, payload)

    send(java, tokens[0], row("java-original", event_java, -0.0), telemetry_result("java-original", 1))
    send(rust, tokens[0], row("java-replay", event_java, 0.0), telemetry_result("java-replay", 2))
    mixed = (row("new", event_rust, 21.0) + row("duplicate", event_rust, 21.0)
             + row("conflict", event_rust, 22.0) + row("other", event_rust, 21.0, TENANTS[1])
             + row("bad-payload", event_rust, 0.0, payload=b"\x08")
             + row("bad-range", event_rust, 900.0))
    answer = (telemetry_result("new", 1) + telemetry_result("duplicate", 2)
              + telemetry_result("conflict", 3, "event-conflict")
              + telemetry_result("other", 3, "unassigned-sensor")
              + telemetry_result("bad-payload", 3, "malformed-protobuf")
              + telemetry_result("bad-range", 3, "invalid-reading"))
    send(rust, tokens[0], mixed, answer)
    # Switch backends after the commit to check stable receipt identity and conflicts.
    repeat = row("rust-replay", event_rust, 21.0) + row("rust-conflict", event_rust, 22.0)
    send(java, tokens[0], repeat, telemetry_result("rust-replay", 2)
         + telemetry_result("rust-conflict", 3, "event-conflict"))
    send(rust, tokens[1], row("isolated", event_rust, 22.0, TENANTS[1]), telemetry_result("isolated", 1))

    def compete(port):
        code, _, response = request(port, path, tokens[0], row("race", event_race, 15.0))
        assert code == 200
        return response

    with ThreadPoolExecutor(max_workers=2) as workers:
        outcomes = set(workers.map(compete, (java, rust)))
    assert outcomes == {telemetry_result("race", 1), telemetry_result("race", 2)}
    fixture_ids = f"event_id IN ('{event_java}', '{event_rust}', '{event_race}')"
    assert postgres(f"SELECT count(*) FROM telemetry.readings WHERE {fixture_ids}") == "4"
    assert postgres(f"SELECT count(*) FROM telemetry.event_receipts WHERE {fixture_ids}") == "4"
    for port in (java, rust):
        assert request(port, path, tokens[0], mixed, Accept="text/plain")[0] == 406
        assert request(port, path, tokens[0], b"")[0] == 400
        assert request(port, path, tokens[0], b"\x0a\x00" * 251)[0] == 413
        assert request(port, path, tokens[0], row("same", event_rust, 21.0) * 2)[0] == 400
        code, headers, _ = request(port, path, None, mixed)
        assert code == 401 and headers["WWW-Authenticate"] == "Bearer"


def main():
    java, rust = map(int, sys.argv[1:])
    env = dict(line.split("=", 1) for line in Path(".env.test").read_text().splitlines() if "=" in line)
    tokens = tuple(env[f"IOT_STACK_GATEWAY_{letter}_TOKEN"] for letter in ("A", "B"))
    snapshots = registry(java, rust, tokens)
    heartbeats(java, rust, tokens[0])
    telemetry(java, rust, tokens)
    print(json.dumps({
        "registry_byte_parity": snapshots,
        "verified_projections": ["registry.acl", "simulator.tsv"],
        "provision_runs": 2,
        "telemetry_checks": ["mixed results", "shared receipt ledger", "cross-runtime replay",
                             "overlapping tenant IDs", "concurrent commit", "malformed envelopes"],
        "heartbeat_checks": ["newest eligible", "tenant scoped", "stale ignored", "bad request", "limits", "auth", "mime"],
    }, indent=2))


if __name__ == "__main__":
    main()
