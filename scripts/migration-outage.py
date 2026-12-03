#!/usr/bin/env python3
"""Run the 24-active-hour Rust outage drill in a disposable private-link project."""

import argparse
import fcntl
import json
import math
import os
import re
import secrets
import subprocess
import sys
import time
from pathlib import Path
from runpy import run_path
from urllib.parse import urlencode

from calibrate import DAY_SECONDS, utc
from recovery import atomic, write_stream

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts/ci"))
fault = run_path(str(ROOT / "scripts/ci/telemetry-faults.py"))
Suite, eventually, require, TENANTS = (fault[name] for name in ("Suite", "eventually", "require", "TENANTS"))
Browser = fault["Browser"]
GEN, OUTBOX, SPOOL, OLDEST, ACCEPTED = (fault[name] for name in ("GEN", "OUTBOX", "SPOOL", "OLDEST", "ACCEPTED"))
GW_BYTES = "iot_gateway_spool_bytes"
DELIVERED = "iot_gateway_delivered_events_total"
DROPPED = "iot_simulator_dropped_events_total"
PROBE_SENSOR = fault["SENSORS"][0]
QUARTER_SECONDS = 15 * 60
STREAMS_PER_TYPE = 10
STREAMS_PER_TENANT = STREAMS_PER_TYPE * len(fault["SENSORS"])
CREDENTIAL_NAMES = (
    "DB_PASSWORD", "MQTT_HEALTH_PASSWORD", "MIGRATE_PASSWORD", "APP_PASSWORD",
    "GATEWAY_A_TOKEN", "GATEWAY_B_TOKEN", "GATEWAY_A_MQTT_PASSWORD", "GATEWAY_B_MQTT_PASSWORD",
    "DEVICE_A_MQTT_PASSWORD", "DEVICE_B_MQTT_PASSWORD", "OPERATOR_A_PASSWORD", "OPERATOR_B_PASSWORD",
    "ALARM_WEBHOOK_TOKEN",
)


def update_status(path, state):
    atomic(path, json.dumps(state, sort_keys=True, indent=2) + "\n")


def write_stack_credentials(path):
    atomic(path, "".join(f"IOT_STACK_{name}={secrets.token_hex(24)}\n" for name in CREDENTIAL_NAMES))


def active_increment(previous, current):
    wall = current["epoch"] - previous["epoch"]
    counts = [current[metric][tenant] - previous[metric][tenant]
              for metric in ("generated", "accepted") for tenant in TENANTS]
    require(all(count >= 0 for count in counts), "A durable simulator or gateway counter regressed")
    elapsed = max(0.0, wall)
    return min(elapsed, min(counts) / STREAMS_PER_TENANT)


def gateway_space_available(runner):
    metrics = runner.exec("gateway", "wget", "-qO-", "http://127.0.0.1:8080/actuator/prometheus")
    match = re.search(r"^iot_gateway_spool_storage_available_bytes\s+(\d+)\s*$", metrics, re.MULTILINE)
    require(match is not None, "Missing gateway storage availability metric")
    return int(match[1])


def reconcile_closed_run(runner, folder):
    runner.run("stop", "-t", "30", "simulator", "gateway", timeout=55)
    snapshot = runner.snapshot_database("simulator", "simulator.sqlite", folder)
    for name, query in (
        ("readings.csv", "SELECT tenant_id,sensor_id,event_id,(extract(epoch FROM observed_at)*1000)::bigint "
                         "FROM telemetry.readings ORDER BY tenant_id,sensor_id,event_id"),
        ("receipts.csv", "SELECT tenant_id,sensor_id,event_id FROM telemetry.event_receipts "
                         "ORDER BY tenant_id,sensor_id,event_id"),
    ):
        target = folder / name
        if not target.exists():
            partial = target.with_suffix(".partial")
            partial.unlink(missing_ok=True)
            write_stream(partial, [*runner.command, "exec", "-T", "timescaledb", "psql", "-XqAt",
                         "-U", "iot", "-d", "iot", "-v", "ON_ERROR_STOP=1",
                         "-c", f"COPY ({query}) TO STDOUT WITH CSV"], env=runner.environment)
            partial.replace(target)
    result = subprocess.check_output(
        [sys.executable, "scripts/pilot-reconcile.py", str(snapshot), str(folder / "readings.csv"),
         str(folder / "receipts.csv")], cwd=ROOT, text=True, timeout=14400,
    )
    reconciliation = json.loads(result)
    require(set(reconciliation["tenants"]) == set(TENANTS), "The reconciliation lost a tenant")
    return reconciliation


class Drill(Suite):
    partition_seconds = DAY_SECONDS
    sample_seconds = 60
    gateway_platform = "linux/arm64"

    def __init__(self, folder, state):
        self.folder = folder
        self.state = state
        self.project = "iot-m5-outage-" + state["run_id"]
        state_dir = folder / "private-link"
        tag = state["image_tag"]
        self.environment = dict(
            os.environ, IOT_STACK_IMAGE_TAG=tag, IOT_RUST_BACKEND_TAG=tag,
            IOT_RUST_GATEWAY_TAG=tag, IOT_RUST_GATEWAY_PLATFORM=self.gateway_platform,
            IOT_PRIVATE_LINK_STATE=str(state_dir), IOT_EDGE_STORAGE=str(state_dir / "storage"),
            IOT_HTTP_PORT="0", IOT_STACK_SIM_STREAMS_PER_TYPE=str(STREAMS_PER_TYPE),
            IOT_STACK_SIM_SEED="20260301", IOT_STACK_GATEWAY_MAX_BYTES_PER_TENANT="640000000",
            IOT_STACK_SIM_MAX_BYTES_PER_TENANT="640000000",
        )
        self.command = [
            "docker", "compose", "--env-file", str(folder / "stack.env"), "-p", self.project,
            "--profile", "test", "-f", "compose.yaml", "-f", "compose.private-link.yaml",
            "-f", "compose.pilot-fault.yaml", "-f", "compose.rust-backend.yaml", "-f", "compose.rust-gateway.yaml",
        ]

    def checkpoint(self, **changes):
        self.state.update(changes, updated_at=utc(time.time()))
        update_status(self.folder / "status.json", self.state)

    def sample(self):
        simulator = self.metrics("simulator", GEN, OUTBOX, DROPPED)
        gateway = self.metrics("gateway", SPOOL, OLDEST, GW_BYTES, DELIVERED, ACCEPTED)
        return {
            "epoch": time.time(), "generated": simulator[GEN], "pending": simulator[OUTBOX],
            "dropped": simulator[DROPPED], "accepted": gateway[ACCEPTED],
            "spool": gateway[SPOOL], "oldest_seconds": gateway[OLDEST],
            "spool_payload_bytes": gateway[GW_BYTES], "delivered": gateway[DELIVERED],
            "gateway_storage_available_bytes": gateway_space_available(self),
        }

    def append_sample(self, sample):
        with (self.folder / "timeline.ndjson").open("a", encoding="utf-8") as timeline:
            timeline.write(json.dumps({"phase": self.state["phase"], **sample}) + "\n")

    def alarm_history(self, phase):
        rows = self.exec("alarm-receiver", "python", "/app/receiver.py", "history")
        (self.folder / f"alarms-{phase}.ndjson").write_text(rows + "\n", encoding="utf-8")
        return [json.loads(line) for line in rows.splitlines()]

    def backlog_alarm_tenants(self, phase, status):
        return {row["tenant"] for row in self.alarm_history(phase)
                if row.get("name") == "DeliveryStalled" and row.get("status") == status}

    def boot(self):
        subprocess.run(["sh", "scripts/private-link-init.sh", self.environment["IOT_PRIVATE_LINK_STATE"],
                        self.environment["IOT_EDGE_STORAGE"]], cwd=ROOT, check=True, timeout=60)
        self.run("up", "-d", "--no-build", "--pull", "never", "--wait", "--wait-timeout", "180", timeout=205)
        eventually("live telemetry for both tenants", lambda: all(self.committed().values()), timeout=90)
        self.checkpoint(phase="cutting")

    def cut(self):
        self.run("stop", "cloud-uplink", timeout=30)
        first = self.sample()
        self.checkpoint(phase="partitioned", started_at=utc(first["epoch"]),
                        first=first, previous=first, frozen=self.committed(), active_seconds=0, gaps=[])
        self.append_sample(first)

    def partition_sample(self):
        require(not self.run("ps", "-q", "cloud-uplink").stdout.strip(), "The cloud link restarted during isolation")
        require(self.committed() == self.state["frozen"], "Cloud readings changed during isolation")
        current = self.sample()
        previous = self.state["previous"]
        credit = active_increment(previous, current)
        elapsed = current["epoch"] - previous["epoch"]
        gaps = self.state["gaps"]
        if elapsed > 2 * self.sample_seconds or elapsed < 0:
            gaps = [*gaps, {"from": utc(previous["epoch"]), "to": utc(current["epoch"]),
                           "wall_seconds": elapsed, "credited_seconds": credit}]
        active = self.state["active_seconds"] + credit
        self.append_sample(current)
        self.checkpoint(previous=current, active_seconds=active, gaps=gaps)
        if active >= self.partition_seconds / 2 and "restart" not in self.state:
            self.checkpoint(phase="restarting-gateway", restart_sample=current)
            return
        if active >= self.partition_seconds:
            require(all(current["spool"][tenant] > 0 for tenant in TENANTS), "A tenant has no queued readings")
            firing = self.backlog_alarm_tenants("partition", "firing")
            self.checkpoint(phase="reconnecting", peak=current, partition_ended_at=utc(current["epoch"]),
                            backlog_alarm_fired=sorted(firing))

    def restart_gateway(self):
        previous = self.state["restart_sample"]
        self.run("restart", "gateway", timeout=50)

        def retained_spool():
            try:
                return self.metrics("gateway", SPOOL)[SPOOL]
            except (RuntimeError, subprocess.SubprocessError, AssertionError):
                return None

        queued = eventually("the gateway to expose its durable spool after restart", retained_spool, timeout=60)
        require(all(queued[tenant] >= previous["spool"][tenant] for tenant in TENANTS),
                "A tenant lost queued readings during restart")
        require(not self.run("ps", "-q", "cloud-uplink").stdout.strip(), "The cloud link restarted with the gateway")
        self.checkpoint(phase="partitioned", restart={
            "at": utc(time.time()), "queued_before": previous["spool"], "queued_after": queued,
        })

    def replay_sample(self):
        current = self.sample()
        self.append_sample(current)
        if all(current["spool"][tenant] < 1000 for tenant in TENANTS):
            self.checkpoint(phase="draining", live_replay_end=current)

    def drain_sample(self):
        self.silence(True)
        current = self.sample()
        self.append_sample(current)
        if not (any(current["spool"].values()) or any(current["pending"].values())):
            self.checkpoint(phase="reconciling", drained_at=utc(current["epoch"]))

    def verify_replayed_trends(self):
        # Probe the busiest quarter in each tenant that contains observations from the partition.
        started = math.ceil(self.state["first"]["epoch"])
        ended = math.floor(self.state["peak"]["epoch"])
        windows = dict((tenant, (first, count)) for tenant, first, count in json.loads(self.sql(f"""
            WITH backed_up AS (
                SELECT tenant_id, public.time_bucket(interval '15 minutes', observed_at) AS first,
                       count(*) AS samples
                FROM telemetry.readings
                WHERE sensor_id = '{PROBE_SENSOR}'
                  AND observed_at >= to_timestamp({started}) AND observed_at < to_timestamp({ended})
                GROUP BY tenant_id, first
            ), selected AS (
                SELECT DISTINCT ON (tenant_id) tenant_id, extract(epoch FROM first) AS start_epoch, samples
                FROM backed_up ORDER BY tenant_id, samples DESC, first
            )
            SELECT coalesce(json_agg(json_build_array(tenant_id, start_epoch, samples)), '[]'::json)
            FROM selected
        """)))
        require(set(windows) == set(TENANTS), "A tenant has no replayed readings in a trend window")
        port = self.run("port", "frontend", "8080").stdout.decode().strip().rsplit(":", 1)[1]
        evidence = {}
        for tenant, operator in zip(TENANTS, ("a", "b")):
            epoch, replayed = windows[tenant]
            first, last = int(epoch), int(epoch) + QUARTER_SECONDS
            expected = json.loads(self.sql(f"""
                SELECT json_build_array(count(*), min(value), max(value), avg(value))
                FROM telemetry.readings
                WHERE tenant_id = '{tenant}' AND sensor_id = '{PROBE_SENSOR}'
                  AND observed_at >= to_timestamp({first}) AND observed_at < to_timestamp({last})
            """))
            browser = Browser(self.folder / "stack.env", port, operator)
            url = "/trends?" + urlencode({"sensorId": PROBE_SENSOR, "bucket": "15m",
                                         "from": utc(first), "to": utc(last)})

            def matching_bucket():
                code, response = browser.call(url)
                require(code == 200, f"Replay trend request failed for tenant {tenant} (HTTP {code})")
                series, = response["series"]
                point, = series["buckets"]
                if point["count"] == expected[0] and all(
                    math.isclose(point[key], value, rel_tol=1e-12, abs_tol=1e-8)
                    for key, value in zip(("min", "max", "mean"), expected[1:])
                ):
                    return point
                return None

            point = eventually(f"the replayed 15-minute trend for tenant {tenant}", matching_bucket, timeout=90)
            evidence[tenant] = {"from": utc(first), "to": utc(last), "partition_observations": replayed,
                                "count": point["count"], "min": point["min"], "max": point["max"],
                                "mean": point["mean"]}
        return evidence

    def reconcile_exports(self):
        if "replayed_trends" not in self.state:
            self.checkpoint(replayed_trends=self.verify_replayed_trends())
        if "backlog_alarm_resolved" not in self.state:
            deadline = time.monotonic() + 90
            fired = set(self.state["backlog_alarm_fired"])
            while True:
                resolved = self.backlog_alarm_tenants("recovery", "resolved")
                if fired <= resolved or time.monotonic() >= deadline:
                    break
                time.sleep(5)
            # Capture resolutions while the receiver can still see both running services.
            self.checkpoint(backlog_alarm_resolved=sorted(resolved))
        reconciliation = reconcile_closed_run(self, self.folder)
        start, end = self.state["peak"], self.state["live_replay_end"]
        replay_seconds = end["epoch"] - self.state["reconnected_epoch"]
        require(replay_seconds > 0, "The recorded live replay interval is invalid")
        report = {
            "active_seconds": self.state["active_seconds"], "sleep_or_unobserved_gaps": self.state["gaps"],
            "started_at": self.state["started_at"], "partition_ended_at": self.state["partition_ended_at"],
            "partition_wall_seconds": self.state["peak"]["epoch"] - self.state["first"]["epoch"],
            "reconnected_at": self.state["reconnected_at"], "drained_at": self.state["drained_at"],
            "live_replay": {"seconds": replay_seconds, "spool_end": end["spool"],
                            "delivered_per_second": {tenant: (end["delivered"][tenant] - start["delivered"][tenant])
                                                     / replay_seconds for tenant in TENANTS}},
            "gateway_restart": self.state["restart"],
            "partition_end_sample": self.state["peak"], "reconciliation": reconciliation,
            "replayed_trends_15m": self.state["replayed_trends"],
            "backlog_alarm_fired": self.state["backlog_alarm_fired"],
            "backlog_alarm_resolved": self.state["backlog_alarm_resolved"],
        }
        report["no_dropped_or_rejected"] = all(not counts.get("dropped") and not counts.get("rejected")
                                              for counts in reconciliation["tenants"].values())
        update_status(self.folder / "report.json", report)
        self.checkpoint(phase="evidence-ready")

    def follow(self):
        while self.state["phase"] != "evidence-ready":
            phase = self.state["phase"]
            if phase == "starting":
                self.boot()
            elif phase == "cutting":
                self.cut()
            elif phase == "restarting-gateway":
                self.restart_gateway()
            elif phase == "reconnecting":
                started = time.time()
                self.run("start", "cloud-uplink")
                self.checkpoint(phase="replaying", reconnected_at=utc(started), reconnected_epoch=started)
            elif phase == "reconciling":
                self.reconcile_exports()
            else:
                try:
                    {"partitioned": self.partition_sample, "replaying": self.replay_sample,
                     "draining": self.drain_sample}[phase]()
                except (RuntimeError, subprocess.SubprocessError):
                    print("A sample was unavailable. The drill will retry from its checkpoint.", file=sys.stderr)
                if self.state["phase"] == phase:
                    time.sleep(self.sample_seconds)


def initialize(folder, run_id, tag):
    require(re.fullmatch(r"[a-z0-9][a-z0-9-]{0,29}", run_id), "Use a short lowercase run ID")
    require(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}", tag), "Use a valid, staged Docker image tag")
    project = "iot-m5-outage-" + run_id
    label = f"label=com.docker.compose.project={project}"
    for resource in (("ps", "-aq"), ("volume", "ls", "-q"), ("network", "ls", "-q")):
        matches = subprocess.check_output(["docker", *resource, "--filter", label], cwd=ROOT, text=True)
        require(not matches.strip(), "This drill ID already has Docker resources")
    folder.mkdir(parents=True, mode=0o700)
    write_stack_credentials(folder / "stack.env")
    state = {"phase": "starting", "run_id": run_id, "image_tag": tag,
             "started_from_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT,
                                                           text=True).strip()}
    update_status(folder / "status.json", state)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="operation", required=True)
    for operation in ("start", "resume", "status"):
        task = sub.add_parser(operation)
        task.add_argument("folder", type=Path)
        if operation == "start":
            task.add_argument("--run-id", required=True)
            task.add_argument("--image-tag", required=True,
                              help="tag already staged for both Rust images and the Java support images")
    args = parser.parse_args()
    folder = args.folder.resolve()
    if args.operation == "start":
        initialize(folder, args.run_id, args.image_tag)
    status = folder / "status.json"
    if args.operation == "status":
        print(status.read_text(encoding="utf-8"), end="")
        return
    with (folder / ".drill.lock").open("a", encoding="utf-8") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise SystemExit("The drill already has an active runner.") from None
        Drill(folder, json.loads(status.read_text(encoding="utf-8"))).follow()


if __name__ == "__main__":
    main()
