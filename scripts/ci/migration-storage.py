#!/usr/bin/env python3
"""Exhaust only a bounded scratch spool and reconcile the Rust stack after replay."""

import json
from pathlib import Path
from runpy import run_path
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
drill = run_path(str(ROOT / "scripts/migration-outage.py"))
Suite, eventually, require, tenants = (drill[key] for key in ("Suite", "eventually", "require", "TENANTS"))
SPOOL, OUTBOX, DROPPED = (drill[key] for key in ("SPOOL", "OUTBOX", "DROPPED"))

REPORT = ROOT / "build/ci/rust-storage-fault.json"
FILLER = "/var/lib/iot/.m5-ci-spool-filler"


def bytes_available(runner):
    values = runner.exec("gateway", "wget", "-qO-", "http://127.0.0.1:8080/actuator/prometheus")
    return int(next(line.split()[1] for line in values.splitlines()
                    if line.startswith("iot_gateway_spool_storage_available_bytes ")))


def fill_scratch(runner):
    runner.exec("gateway", "sh", "-ec", r'''
        awk '$2 == "/var/lib/iot" && $3 == "tmpfs" { found=1 } END { exit !found }' /proc/mounts
        blocks=$(df -Pk /var/lib/iot | awk 'NR==2 {print $4}')
        test "$blocks" -gt 0 && test "$blocks" -le 16384
        test ! -e "$1"
        dd if=/dev/zero of="$1" bs=1024 count="$blocks" 2>/dev/null || true
        test -f "$1"
        test "$(df -Pk /var/lib/iot | awk 'NR==2 {print $4}')" -eq 0
    ''', "fill", FILLER)


def verify(runner, folder):
    runner.run("up", "-d", "--no-build", "--wait", "--wait-timeout", "180", timeout=205)
    eventually("live Rust telemetry for both tenants", lambda: set(runner.committed()) == set(tenants))
    initial = bytes_available(runner)
    require(0 < initial <= 16 * 1024 * 1024, "Rust gateway metrics do not reflect the scratch filesystem")
    runner.run("stop", "backend")

    def admitted():
        counts = runner.metrics("gateway", SPOOL)[SPOOL]
        return counts if min(counts.values()) >= 24 else None

    before = eventually("durably queued readings for both tenants", admitted)
    fill_scratch(runner)
    require(bytes_available(runner) == 0, "The gateway did not report the exhausted filesystem")

    def retrying():
        logs = runner.run("logs", "--no-color", "gateway").stdout.decode()
        if not all(f"Gateway SQLite ingest failed for tenant {tenant}: 13" in logs for tenant in tenants):
            return None
        source = runner.metrics("simulator", OUTBOX, DROPPED)
        return source if min(source[OUTBOX].values()) > 0 else None

    source = eventually("SQLITE_FULL in both tenants with simulator events held for retry", retrying, timeout=110)
    require(not any(source[DROPPED].values()), "The simulator dropped a reading under the disk fault")
    during = runner.metrics("gateway", SPOOL)[SPOOL]
    require(all(during[tenant] >= before[tenant] for tenant in tenants), "Queued readings disappeared during the fault")
    runner.exec("gateway", "rm", "--", FILLER)
    require(bytes_available(runner) > 0, "Freeing the scratch filler did not restore available space")
    runner.run("start", "backend")
    runner.silence(True)
    runner.drain()
    reconciliation = drill["reconcile_closed_run"](runner, folder)
    require(all(not value.get("dropped") and not value.get("rejected")
                for value in reconciliation["tenants"].values()), "Unexpected drops or rejects after replay")
    return {"scratch_capacity_bytes": 16 * 1024 * 1024, "sqlite_error": 13,
            "spool_before": before, "spool_during": during, "reconciliation": reconciliation}


def main():
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix="rust-storage-", dir=REPORT.parent) as path:
        folder = Path(path)
        credentials = folder / "stack.env"
        drill["write_stack_credentials"](credentials)
        overlay = folder / "scratch.yaml"
        overlay.write_text("""services:
  gateway:
    command: !reset null
    cpus: 4
volumes:
  gateway-spool:
    driver: local
    driver_opts:
      type: tmpfs
      device: tmpfs
      o: size=16m,uid=10001,gid=10001,mode=0700
""")
        runner = Suite()
        runner.command = ["docker", "compose", "--env-file", str(credentials), "-p", runner.project,
                          "--profile", "test", "-f", "compose.yaml", "-f", "compose.pilot-fault.yaml",
                          "-f", "compose.rust-backend.yaml", "-f", "compose.rust-gateway.yaml", "-f", str(overlay)]
        runner.environment.update(IOT_RUST_GATEWAY_PLATFORM="linux/amd64", IOT_RUST_GATEWAY_TAG="dev",
                                  IOT_STACK_SIM_STREAMS_PER_TYPE="1")
        try:
            REPORT.write_text(json.dumps(verify(runner, folder), indent=2) + "\n")
        finally:
            REPORT.with_suffix(".log").write_bytes(
                runner.run("logs", "--no-color", "--tail", "100", "gateway", "backend", check=False).stdout)
            runner.run("down", "--volumes", check=False, timeout=90)


if __name__ == "__main__":
    main()
