#!/usr/bin/env python3
"""Exercise the real outage state machine in a short isolated CI run."""

import json
from pathlib import Path
from runpy import run_path
from secrets import token_hex
from shutil import copyfile
import subprocess
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
outage = run_path(str(ROOT / "scripts/migration-outage.py"))
Drill, initialize, require, tenants = (outage[name] for name in ("Drill", "initialize", "require", "TENANTS"))
REPORT = ROOT / "build/ci/rust-outage-rehearsal.json"


class Rehearsal(Drill):
    partition_seconds = 80
    sample_seconds = 5
    gateway_platform = "linux/amd64"


def main():
    with TemporaryDirectory(prefix="rust-outage-rehearsal-") as directory:
        folder = Path(directory) / "run"
        initialize(folder, token_hex(5), "test")
        runner = Rehearsal(folder, json.loads((folder / "status.json").read_text()))
        try:
            runner.follow()
            report = json.loads((folder / "report.json").read_text())
            require(report["active_seconds"] >= runner.partition_seconds, "The rehearsal credited too little time")
            require(report["no_dropped_or_rejected"], "The rehearsal dropped or rejected readings")
            for tenant in tenants:
                require(report["gateway_restart"]["queued_before"][tenant] > 0,
                        f"No queued readings were present at the restart for {tenant}")
                require(report["replayed_trends_15m"][tenant]["partition_observations"] > 0,
                        f"No replayed readings were visible in the browser trend for {tenant}")
            REPORT.parent.mkdir(parents=True, exist_ok=True)
            report["scenario"] = "short hosted rehearsal"
            REPORT.write_text(json.dumps(report, indent=2) + "\n")
        finally:
            REPORT.parent.mkdir(parents=True, exist_ok=True)
            if (folder / "timeline.ndjson").is_file():
                copyfile(folder / "timeline.ndjson", REPORT.with_suffix(".ndjson"))
            logs = runner.run("logs", "--no-color", "--tail", "100", "gateway", "backend", "cloud-uplink",
                              check=False)
            REPORT.with_suffix(".log").write_bytes(logs.stdout)
            runner.run("down", "--volumes", timeout=90)
            storage = folder / "private-link/storage"
            if (storage / "registry").is_dir():
                # Remove only this disposable registry cache as the container UID that owns it.
                subprocess.run([
                    "docker", "run", "--rm", "--pull", "never", "--network", "none", "--user", "10001:10001",
                    "--mount", f"type=bind,source={storage},target=/rehearsal-spool",
                    "--entrypoint", "/bin/sh", "iot-platform-rust-gateway:test",
                    "-ec", "rm -rf -- /rehearsal-spool/registry",
                ], check=True, timeout=30)


if __name__ == "__main__":
    main()
