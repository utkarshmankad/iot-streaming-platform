#!/usr/bin/env python3
"""Verify the Rust gateway resends the original reading after a first-chunk deadlock."""

from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
from pathlib import Path
import re
from runpy import run_path
import struct
import time
from uuid import UUID, uuid4

HERE = Path(__file__).resolve().parent
rehearsal = run_path(str(HERE / "migration-outage-rehearsal.py"))
outage = rehearsal["outage"]
fault = outage["fault"]
eventually, require, TENANTS = (outage[name] for name in ("eventually", "require", "TENANTS"))
SENSOR, DEVICE = fault["SENSORS"][0], fault["DEVICE"]
ACCEPTED, REJECTED, SPOOL, DELIVERED = (outage["ACCEPTED"], fault["REJECTED"], outage["SPOOL"], outage["DELIVERED"])
REPORT = HERE.parents[1] / "build/ci/rust-chunk-boundary.json"
UPLOAD = re.compile(r"\bchunk_fixture (\d+\.\d+) POST /internal/v1/telemetry/batches (\d+) (\d+)\s*$")


def trace_gateway_uploads(runner):
    source = HERE.parents[1] / "config/nginx/cloud-uplink.conf"
    nginx = runner.folder / "cloud-log.conf"
    config = source.read_text()
    require(config.count("access_log off;") == 1, "The cloud proxy log directive changed")
    nginx.write_text("log_format chunk_fixture 'chunk_fixture $msec $request_method $uri $status $upstream_status';\n"
                     + config.replace("access_log off;", "access_log /dev/stdout chunk_fixture;"))
    override = runner.folder / "cloud-log.yaml"
    override.write_text(json.dumps({"services": {"cloud-uplink": {"volumes": [{
        "type": "bind", "source": str(nginx), "target": "/etc/nginx/conf.d/default.conf", "read_only": True,
    }]}}}))
    runner.command.extend(("-f", str(override)))


def uploads(runner):
    lines = runner.run("logs", "--no-color", "cloud-uplink").stdout.decode().splitlines()
    return [match.groups() for line in lines if (match := UPLOAD.search(line))]


def duplicate_count(runner, tenant):
    metrics = runner.exec("backend", "wget", "-qO-", "http://127.0.0.1:8080/actuator/prometheus")
    return sum(float(line.split()[-1]) for line in metrics.splitlines()
               if line.startswith("iot_ingest_events_total{")
               and f'tenant="{tenant}"' in line and 'outcome="duplicate"' in line)


def fixture_write(runner, tenant, event, observed, value, length, fingerprint):
    # The competing writer reserves the same receipt, then waits inside PostgreSQL for the
    # Rust gateway's transaction to block on it before reaching the new chunk's foreign key.
    # The writer detects deadlocks later so the gateway observes the retryable response.
    runner.sql(f"""
        SET application_name = 'fu12-chunk-writer';
        BEGIN;
        SET LOCAL deadlock_timeout = '4s';
        INSERT INTO telemetry.event_receipts (tenant_id,sensor_id,event_id,fingerprint)
        VALUES ('{tenant}','{SENSOR}','{event}',decode('{fingerprint}','hex'));
        DO $$
        DECLARE deadline timestamptz := clock_timestamp() + interval '25 seconds';
        BEGIN
          LOOP
            EXIT WHEN EXISTS (
              SELECT 1 FROM pg_locks w
              WHERE w.locktype = 'transactionid' AND NOT w.granted
                AND pg_backend_pid() = ANY(pg_blocking_pids(w.pid))
            );
            IF clock_timestamp() >= deadline THEN
              RAISE EXCEPTION 'Expected Rust receipt claim never blocked';
            END IF;
            PERFORM pg_sleep(0.02);
          END LOOP;
        END $$;
        INSERT INTO telemetry.readings
          (tenant_id,sensor_id,event_id,observed_at,gateway_received_at,
           backend_received_at,schema_version,value,payload_bytes)
        VALUES ('{tenant}','{SENSOR}','{event}',to_timestamp({observed}/1000.0),
                clock_timestamp(),clock_timestamp(),1,{value},{length});
        COMMIT;
    """)


def verify(runner, tenant, principal, days_ago):
    observed = (int(time.time()) // 86400 * 86400 - days_ago * 86400 + 43200) * 1000
    value = 19.5
    event = str(uuid4())
    payload = fault["reading"](SENSOR, event, observed, value)
    canonical = struct.pack(">I16s16sqd", 1, UUID(SENSOR).bytes, UUID(event).bytes, observed, value)
    fingerprint = sha256(canonical).hexdigest()
    require(runner.sql(f"""
        SELECT NOT EXISTS (
          SELECT 1 FROM timescaledb_information.chunks
          WHERE hypertable_schema = 'telemetry' AND hypertable_name = 'readings'
            AND range_start <= to_timestamp({observed}/1000.0)
            AND range_end > to_timestamp({observed}/1000.0)
        )
    """) == "t", "Expected a fresh daily TimescaleDB chunk")
    baseline = runner.metrics("gateway", ACCEPTED, REJECTED, DELIVERED)
    prior_duplicates = duplicate_count(runner, tenant)
    previous_uploads = len(uploads(runner))
    deadlocks = runner.run("logs", "--no-color", "timescaledb").stdout.count(b"deadlock detected")
    runner.run("stop", "cloud-uplink")
    runner.publish_packet(f"iot/v1/{tenant}/{DEVICE}/{SENSOR}/telemetry", payload, principal)
    eventually("the real Rust gateway to buffer the reading during isolation",
               lambda: runner.metrics("gateway", SPOOL)[SPOOL][tenant] == 1, timeout=20)
    with ThreadPoolExecutor(max_workers=1) as writer:
        held = writer.submit(fixture_write, runner, tenant, event, observed, value, len(payload), fingerprint)
        eventually("the fixture writer to hold the ledger relation before replay", lambda: runner.sql("""
            SELECT EXISTS (
              SELECT 1 FROM pg_stat_activity JOIN pg_locks USING (pid)
              WHERE application_name = 'fu12-chunk-writer'
                AND relation = 'telemetry.event_receipts'::regclass
                AND mode = 'RowExclusiveLock' AND granted
            )
        """) == "t", timeout=10)
        runner.run("start", "cloud-uplink")
        held.result(timeout=35)

    def successfully_retried():
        history = uploads(runner)[previous_uploads:]
        failed = next((float(at) for at, status, upstream in history if status == upstream == "503"), None)
        if failed is None:
            return None
        done = next((float(at) for at, status, upstream in history
                     if status == upstream == "200" and float(at) > failed), None)
        return (failed, done) if done is not None else None

    failed, done = eventually("HTTP 503 followed by HTTP 200 on the Rust gateway's retry",
                              successfully_retried, timeout=35)
    eventually("the durable spool to release the retried reading",
               lambda: runner.metrics("gateway", SPOOL)[SPOOL][tenant] == 0)
    after = runner.metrics("gateway", ACCEPTED, REJECTED, DELIVERED)
    require(after[ACCEPTED][tenant] - baseline[ACCEPTED][tenant] == 1, "Gateway admission count changed")
    require(after[REJECTED][tenant] == baseline[REJECTED][tenant], "Gateway rejected the original reading")
    require(after[DELIVERED][tenant] - baseline[DELIVERED][tenant] == 1, "Gateway did not finish the reading")
    require(duplicate_count(runner, tenant) - prior_duplicates == 1, "Rust backend did not recognize the same ID and payload")
    require(runner.run("logs", "--no-color", "timescaledb").stdout.count(b"deadlock detected") == deadlocks + 1,
            "PostgreSQL did not report the expected first-chunk deadlock")
    require(runner.sql(f"""
        SELECT (SELECT count(*) FROM telemetry.readings WHERE event_id = '{event}') = 1
           AND (SELECT count(*) FROM telemetry.event_receipts WHERE event_id = '{event}') = 1
           AND EXISTS (SELECT 1 FROM telemetry.readings
                       WHERE tenant_id = '{tenant}' AND sensor_id = '{SENSOR}' AND event_id = '{event}'
                         AND observed_at = to_timestamp({observed}/1000.0) AND value = {value})
           AND EXISTS (SELECT 1 FROM telemetry.event_receipts
                       WHERE tenant_id = '{tenant}' AND sensor_id = '{SENSOR}' AND event_id = '{event}'
                         AND fingerprint = decode('{fingerprint}','hex'))
    """) == "t", "The retried identity did not reconcile to exactly one reading and receipt")
    return {"tenant": tenant, "event_id": event, "observed_at_ms": observed,
            "http_statuses": [503, 200], "seconds_from_503_to_delivery": round(done - failed, 3),
            "postgres_deadlock": True, "reading_rows": 1, "receipt_rows": 1, "backend_duplicates": 1}


def main():
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    with rehearsal["isolated_rehearsal"](REPORT) as runner:
        trace_gateway_uploads(runner)
        runner.boot()
        runner.silence(True)
        runner.drain()
        cases = [verify(runner, tenant, principal, index)
                 for index, (tenant, principal) in enumerate(zip(TENANTS, ("device-a", "device-b")), start=1)]
        REPORT.write_text(json.dumps({"cases": cases}, indent=2) + "\n")


if __name__ == "__main__":
    main()
