#!/usr/bin/env python3
"""Verify the four backend and gateway pairings through the private-link fixture."""

from datetime import datetime, timedelta, timezone
import json
import math
from pathlib import Path
from runpy import run_path
from urllib.parse import urlencode
from uuid import uuid4

SCRIPTS = Path(__file__).resolve().parent
link = run_path(str(SCRIPTS / "private-link.py"))
browser = run_path(str(SCRIPTS / "rust-browser.py"))
compose, database, run = (link[key] for key in ("compose", "database", "run"))
require, eventually, tenants = (link[key] for key in ("require", "eventually", "TENANTS"))
device = link["helpers"]["DEVICE"]
reading = link["helpers"]["reading"]
sensor = browser["SENSOR"]
CREDENTIALS = ".env.private-link"
REPORT = Path("build/ci/migration-matrix.json")


def runtime_images(backend, gateway):
    images = {}
    for service, language in (("backend", backend), ("gateway", gateway)):
        identifier = link["container"](service)
        actual = run("docker", "inspect", "--format", "{{.Config.Image}}", identifier).stdout.strip()
        expected = f"iot-platform-rust-{service}:dev" if language == "rust" else f"iot-platform-{service}:test"
        require(actual == expected, f"Expected {expected}, found {actual}")
        images[service] = actual
    return images


def fixture_readings(publisher, quarter):
    identities = [uuid4(), uuid4()]
    observed = int(quarter.timestamp() * 1000)
    values = ((10, 20), (60, 80))
    for tenant, principal, samples in zip(tenants, ("device-a", "device-b"), values):
        topic = f"iot/v1/{tenant}/{device}/{sensor}/telemetry"
        for index, (event, value) in enumerate(zip(identities, samples), start=1):
            publisher.publish_packet(
                topic, reading(sensor, str(event), observed + index * 1000, value), principal)

    denied = uuid4()
    publisher.publish_packet(f"iot/v1/{tenants[1]}/{device}/{sensor}/telemetry",
                             reading(sensor, str(denied), observed + 3000, 90), "device-a", allowed=False)
    events = ",".join(f"'{event}'" for event in (*identities, denied))

    def committed():
        return json.loads(database(f"""
            SELECT coalesce(json_object_agg(tenant_id, samples), '{{}}'::json)
            FROM (
                SELECT tenant_id, json_agg(value ORDER BY value) AS samples
                FROM telemetry.readings
                WHERE sensor_id='{sensor}' AND event_id IN ({events})
                GROUP BY tenant_id
            ) AS fixture
        """))

    expected = dict(zip(tenants, map(list, values)))
    eventually("distinct MQTT fixtures with shared IDs in both tenants",
               lambda: committed() == expected, timeout=40)
    return expected


def window_stats(tenant, first, last):
    return json.loads(database(f"""
        SELECT json_build_array(count(*),min(value),max(value),avg(value))
        FROM telemetry.readings
        WHERE tenant_id='{tenant}' AND sensor_id='{sensor}'
          AND observed_at >= '{first.isoformat()}'::timestamptz
          AND observed_at < '{last.isoformat()}'::timestamptz
    """))


def verify_trends(clients, quarter):
    day = quarter.replace(hour=0, minute=0)
    windows = (
        ("15m", quarter, timedelta(minutes=15)),
        ("1h", quarter.replace(minute=0), timedelta(hours=1)),
        ("1d", day, timedelta(days=1)),
        ("1w", day - timedelta(days=day.weekday()), timedelta(weeks=1)),
    )
    checked = {}
    for bucket, first, duration in windows:
        last = first + duration
        query = "/trends?" + urlencode({"sensorId": sensor, "bucket": bucket,
                                       "from": first.isoformat(), "to": last.isoformat()})
        checked[bucket] = {}
        for tenant, client in clients.items():
            code, _, result = client.call(query)
            require(code == 200, f"Trend {bucket} failed with HTTP {code}")
            series, = result["series"]
            point, = series["buckets"]
            require(result["bucket"] == bucket and series["sensorId"] == sensor,
                    f"Unexpected series for {tenant} at {bucket}")
            expected = window_stats(tenant, first, last)
            require(point["count"] == expected[0] and expected[0] >= 2,
                    f"Wrong sample count for {tenant} at {bucket}: {point['count']} != {expected[0]}")
            require(all(math.isclose(point[key], value, rel_tol=1e-12, abs_tol=1e-8)
                        for key, value in zip(("min", "max", "mean"), expected[1:])),
                    f"Trend values differ from raw readings for {tenant} at {bucket}")
            checked[bucket][tenant] = point["count"]
    return checked


def verify_pair(publisher, refresh_jobs, quarter, backend, gateway):
    images = runtime_images(backend, gateway)
    compose("start", "simulator")
    port = int(compose("port", "frontend", "8080").stdout.strip().rsplit(":", 1)[1])
    command_id = browser["live"](port, CREDENTIALS, link["PROJECT"])
    clients = {tenant: browser["Browser"](port, CREDENTIALS) for tenant in tenants}
    for (tenant, client), operator in zip(clients.items(), ("a", "b")):
        require(client.log_in(operator)["activeTenantId"] == tenant, f"Incorrect session tenant for {operator}")
    require(clients[tenants[0]].call("/session/tenant", "PUT", {"tenantId": tenants[1]})[0] == 403,
            "Tenant A could switch to tenant B")
    require(clients[tenants[1]].call(f"/commands/{command_id}")[0] == 404,
            "Tenant B could read tenant A's sensor control")

    compose("stop", "simulator")
    eventually("the gateway spool to settle before measuring trends",
               lambda: link["queued"]() == dict.fromkeys(tenants, 0), timeout=45)
    expected = fixture_readings(publisher, quarter)
    for job in refresh_jobs:
        database(f"CALL public.run_job({job})")
    trends = verify_trends(clients, quarter)
    print(f"{backend} backend and {gateway} gateway passed", flush=True)
    return {"backend": backend, "gateway": gateway, "images": images, "mqtt_samples": expected,
            "tenant_access_denied": True, "pause_and_resume": True, "trend_counts": trends}


def verify():
    link["require_fresh_project"]()
    link["ENV"].update(IOT_RUST_GATEWAY_TAG="dev", IOT_RUST_GATEWAY_PLATFORM="linux/amd64")
    publisher = link["helpers"]["Suite"]()
    publisher.command = link["COMPOSE"]
    publisher.environment = link["ENV"]
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    try:
        run("./scripts/stack.sh", "private-link", "up-built", capture=False)
        jobs = dict(row.split("|") for row in database("""
            SELECT proc_name, job_id FROM timescaledb_information.jobs
            WHERE proc_schema='telemetry' AND proc_name IN ('refresh_recent_analytics','repair_analytics')
        """).splitlines())
        refresh_jobs = [int(jobs[name]) for name in ("repair_analytics", "refresh_recent_analytics")]
        for job in refresh_jobs:
            database(f"SELECT public.alter_job({job}, scheduled => false)")
        now = datetime.now(timezone.utc).replace(second=0, microsecond=0)
        sample_quarter = now.replace(minute=(now.minute // 15) * 15) - timedelta(hours=2)
        pairings = (("java", "java"), ("java", "rust"), ("rust", "rust"), ("rust", "java"))
        verified = []
        previous_backend, previous_gateway = "java", "java"
        for index, (backend, gateway) in enumerate(pairings):
            if previous_backend != backend:
                link["use_overlay"]("compose.rust-backend.yaml", backend == "rust")
                compose("up", "-d", "--no-deps", "--no-build", "--pull", "never",
                        "--force-recreate", "--wait", "--wait-timeout", "60", "backend", "frontend")
            if previous_gateway != gateway:
                link["boot_gateway"](gateway == "rust")
            verified.append(verify_pair(publisher, refresh_jobs, sample_quarter - timedelta(minutes=15 * index),
                                        backend, gateway))
            previous_backend, previous_gateway = backend, gateway
        REPORT.write_text(json.dumps({"pairings": verified}, indent=2) + "\n")
    finally:
        if Path(CREDENTIALS).is_file():
            REPORT.with_suffix(".log").write_text(compose(
                "logs", "--no-color", "--tail", "140", "gateway", "backend", "cloud-uplink", check=False).stdout)
            compose("down", "--volumes")


if __name__ == "__main__":
    verify()
