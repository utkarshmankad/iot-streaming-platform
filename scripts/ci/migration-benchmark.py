#!/usr/bin/env python3
"""Measure each Rust replacement independently under the same durable test workload."""

from collections import Counter
from datetime import datetime, timedelta, timezone
import json
import math
from pathlib import Path
import re
from runpy import run_path
import statistics
import sys
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlencode

SCRIPTS = Path(__file__).resolve().parent
sys.path.append(str(SCRIPTS.parent))
from calibrate import wait_until
from recovery import image, snapshot_queue

link = run_path(str(SCRIPTS / "private-link.py"))
browser = run_path(str(SCRIPTS / "rust-browser.py"))
compose, run, queued, commits = (link[key] for key in ("compose", "run", "queued", "commits"))
require, eventually, tenants = (link[key] for key in ("require", "eventually", "TENANTS"))

WARMUP_SECONDS = 45
SAMPLE_SECONDS = 90
SAMPLE_INTERVAL = 5
OUTAGE_SECONDS = 30
HISTOGRAM = "iot_ingest_gateway_to_commit_seconds_bucket"
REPORT = Path("build/ci/migration-benchmark.json")


def counters(service):
    output = compose("exec", "-T", service, "sh", "-ec", """
        awk '/^usage_usec / { print $2 }' /sys/fs/cgroup/cpu.stat
        cat /sys/fs/cgroup/memory.current
        awk '/^inactive_file / { print $2 }' /sys/fs/cgroup/memory.stat
    """).stdout
    cpu_us, memory, inactive_file = map(int, output.splitlines())
    return {"cpu_us": cpu_us, "ram_bytes": max(0, memory - inactive_file)}


def latency_buckets():
    metrics = compose("exec", "-T", "backend", "wget", "-qO-", "http://127.0.0.1:8080/actuator/prometheus").stdout
    return {float(bound): float(value) for bound, value in re.findall(
        rf'^{HISTOGRAM}\{{le="([^"]+)"\}}\s+(\S+)', metrics, flags=re.MULTILINE)}


def latency_percentile(cumulative, percentile):
    count = cumulative[math.inf]
    require(count > 0, "The ingest histogram contains no interval observations")
    target = count * percentile
    prior_bound, prior_count = 0.0, 0.0
    for bound, accumulated in sorted(cumulative.items()):
        if accumulated >= target:
            if not math.isfinite(bound):
                return {"estimate_seconds": None, "lower_bound_seconds": prior_bound}
            fraction = (target - prior_count) / (accumulated - prior_count)
            return {"estimate_seconds": prior_bound + (bound - prior_bound) * fraction,
                    "lower_bound_seconds": prior_bound, "upper_bound_seconds": bound}
        prior_bound, prior_count = bound, accumulated
    raise AssertionError("The ingest percentile did not fall into a histogram bucket")


def trend_clients(port):
    clients = [browser["Browser"](port, ".env.private-link") for _ in tenants]
    for client, operator in zip(clients, ("a", "b")):
        client.log_in(operator)
    start = datetime.now(timezone.utc).replace(second=0, microsecond=0)
    start = start.replace(minute=(start.minute // 15) * 15)
    path = "/trends?" + urlencode({"sensorId": browser["SENSOR"], "bucket": "15m",
                                  "from": start.isoformat(), "to": (start + timedelta(minutes=15)).isoformat()})
    return clients, path


def steady_measurement(port):
    clients, path = trend_clients(port)
    services = ("backend", "gateway")
    before, initial = latency_buckets(), {service: counters(service) for service in services}
    start = time.monotonic()
    memory = {service: [initial[service]["ram_bytes"]] for service in services}
    trends = []
    for offset in range(0, SAMPLE_SECONDS, SAMPLE_INTERVAL):
        wait_until(start + offset)
        for _ in range(5):
            for client in clients:
                sent = time.monotonic()
                code, _, body = client.call(path)
                require(code == 200 and len(body["series"]) == 1, f"Benchmark trend query failed ({code})")
                trends.append(time.monotonic() - sent)
        for service in services:
            memory[service].append(counters(service)["ram_bytes"])
    wait_until(start + SAMPLE_SECONDS)
    final = {service: counters(service) for service in services}
    after = latency_buckets()
    elapsed = time.monotonic() - start
    require(set(before) == set(after) and math.inf in before, "Ingest histogram bounds changed during measurement")
    delta = {bound: after[bound] - before[bound] for bound in before}
    ordered = [value for _, value in sorted(delta.items())]
    require(ordered == sorted(ordered) and min(ordered) >= 0 and delta[math.inf] > 0,
            "The latency histogram counters reset or lost observations")
    committed = int(delta[math.inf])
    resources = {}
    for service in services:
        elapsed_cpu = final[service]["cpu_us"] - initial[service]["cpu_us"]
        require(elapsed_cpu >= 0, f"{service} CPU counters reset")
        resources[service] = {"cpu_us_per_reading": elapsed_cpu / committed,
                              "median_ram_bytes": statistics.median(memory[service]),
                              "peak_ram_bytes": max(memory[service])}
    observed = sorted(trends)
    return {"seconds": elapsed, "committed_readings": committed, "readings_per_second": committed / elapsed,
            "resources": resources, "ingest_seconds": {
                label: latency_percentile(delta, q) for label, q in (("p95", 0.95), ("p99", 0.99))},
            "trends_15m_seconds": {label: observed[math.ceil(len(observed) * q) - 1]
                                    for label, q in (("p95", 0.95), ("p99", 0.99))},
            "trend_requests": len(trends)}


def spool_snapshot():
    receiver = image(link["container"]("alarm-receiver"))
    with TemporaryDirectory(prefix="benchmark-spool-") as directory:
        snapshot = Path(directory) / "gateway.sqlite"
        snapshot_queue(link["COMPOSE"], link["ENV"], receiver, "gateway", snapshot)
        with link["open_snapshot"](snapshot) as db:
            keys = set(db.execute("SELECT tenant,sensor,event FROM spool"))
            rejected = dict(db.execute("SELECT tenant,rejected FROM spool_totals"))
    return keys, rejected


def drain_measurement():
    compose("stop", "cloud-uplink")
    wait_until(time.monotonic() + OUTAGE_SECONDS)
    # Freeze production for a reproducible drain measurement at the same load in each case.
    compose("stop", "simulator")
    saved, rejected_before = spool_snapshot()
    backlog = dict(Counter(key[0] for key in saved))
    require(set(backlog) == set(tenants) and all(backlog.values()), "A tenant had no measured backlog")
    prior_receipts = link["receipt_keys"]()
    start = time.monotonic()
    compose("start", "cloud-uplink")
    # Metrics can lag the SQLite queue. End the measurement only after confirming an empty spool.
    def drained():
        if queued() != dict.fromkeys(tenants, 0):
            return None
        remaining, rejected = spool_snapshot()
        return (rejected,) if not remaining else None

    rejected_after, = eventually("the durable gateway spool to drain", drained, timeout=120)
    elapsed = time.monotonic() - start
    reconciliation = link["reconcile_backlog"](saved, prior_receipts)
    reconciliation["rejected"] = {tenant: rejected_after.get(tenant, 0) - rejected_before.get(tenant, 0)
                                  for tenant in tenants}
    require(all(count == 0 for count in reconciliation["rejected"].values()),
            f"Replay rejected readings: {reconciliation}")
    return {"outage_seconds": OUTAGE_SECONDS, "queued_readings": backlog, "drain_seconds": elapsed,
            "readings_per_second": sum(backlog.values()) / elapsed, "reconciliation": reconciliation}


def image_footprint():
    sizes = {}
    for service in ("backend", "gateway"):
        container = link["container"](service)
        image = run("docker", "inspect", "--format", "{{.Image}}", container).stdout.strip()
        reference = run("docker", "inspect", "--format", "{{.Config.Image}}", container).stdout.strip()
        sizes[service] = {"reference": reference, "id": image, "local_image_bytes": int(run(
            "docker", "image", "inspect", "--format", "{{.Size}}", image).stdout.strip())}
    return sizes


def measure_pair(folder, changed):
    base_flags = len(link["COMPOSE"])
    state = folder / changed
    link["ENV"].update(IOT_PRIVATE_LINK_STATE=str(state), IOT_EDGE_STORAGE=str(state / "storage"))
    try:
        run("./scripts/stack.sh", "private-link", "up-built", capture=False)
        if changed == "backend":
            link["COMPOSE"].extend(("-f", "compose.rust-backend.yaml"))
            compose("up", "-d", "--no-deps", "--no-build", "--pull", "never",
                    "--force-recreate", "--wait", "--wait-timeout", "60", "backend", "frontend")
        elif changed == "gateway":
            link["boot_gateway"](rust=True)
        images = image_footprint()
        for service, image in images.items():
            expected = f"iot-platform-rust-{service}:dev" if service == changed else f"iot-platform-{service}:test"
            require(image["reference"] == expected, f"Incorrect benchmark image for {service}")
        baseline = commits()
        def both_tenants_advanced():
            counts = commits()
            return all(counts.get(tenant, 0) > baseline.get(tenant, 0) for tenant in tenants)

        eventually("both test tenants to commit on the selected pair",
                   both_tenants_advanced)
        wait_until(time.monotonic() + WARMUP_SECONDS)
        port = int(compose("port", "frontend", "8080").stdout.strip().rsplit(":", 1)[1])
        steady = steady_measurement(port)
        return {"rust_replacement": changed, "images": images, "steady": steady, "replay": drain_measurement()}
    finally:
        if Path(".env.private-link").is_file():
            REPORT.with_name(f"migration-benchmark-{changed}.log").write_text(
                compose("logs", "--no-color", "--tail", "65", "gateway", "backend", check=False).stdout)
            compose("down", "--volumes")
        storage = state / "storage"
        if (storage / "registry").is_dir():
            # The gateway's registry directory is private to container UID 10001.
            run("docker", "run", "--rm", "--pull", "never", "--network", "none", "--user", "10001:10001",
                "--mount", f"type=bind,source={storage},target=/benchmark-spool",
                "--entrypoint", "/bin/sh", "iot-platform-rust-gateway:dev",
                "-ec", "rm -rf -- /benchmark-spool/registry")
        del link["COMPOSE"][base_flags:]


def main():
    label = f"label=com.docker.compose.project={link['PROJECT']}"
    for resource in (("ps", "-aq"), ("volume", "ls", "-q"), ("network", "ls", "-q")):
        require(not run("docker", *resource, "--filter", label).stdout.strip(), "The benchmark needs a fresh test project")
    link["ENV"].update(IOT_RUST_GATEWAY_TAG="dev", IOT_RUST_GATEWAY_PLATFORM="linux/amd64",
                       IOT_STACK_SIM_STREAMS_PER_TYPE="10", IOT_STACK_SIM_SEED="20260301")
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix="migration-benchmark-", dir=REPORT.parent.resolve()) as directory:
        cases = []
        for changed in ("neither", "backend", "gateway"):
            cases.append(measure_pair(Path(directory), changed))
            print(f"Measured Rust replacement {changed}", flush=True)
        context = run("docker", "info", "--format",
                      '{"cpus":{{.NCPU}},"ram_bytes":{{.MemTotal}},"architecture":{{json .Architecture}}}')
        REPORT.write_text(json.dumps({"environment": json.loads(context.stdout), "stream_seed": 20260301,
                                     "streams_per_tenant": 60, "gateway_cpus": 4, "warmup_seconds": WARMUP_SECONDS,
                                     "cases": cases}, indent=2) + "\n")


if __name__ == "__main__":
    main()
