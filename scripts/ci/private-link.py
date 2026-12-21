#!/usr/bin/env python3
"""Exercise the isolated field/cloud profile using the normal stack images."""

import argparse
import json
import os
import re
import subprocess
from collections import Counter
from pathlib import Path
from runpy import run_path

ROOT = Path(__file__).resolve().parents[2]
os.chdir(ROOT)
PROJECT = "iot-platform-private-link"
STATE = ROOT / "run-artifacts/private-link"
STORAGE = STATE / "storage"
MARKER = STORAGE / ".iot-edge-storage"
REPORT = ROOT / "build/ci/private-link.json"
LOG = REPORT.with_suffix(".log")
RUST_GATEWAY = False
SPOOL_HANDOFF = False
COMPOSE = [
    "docker", "compose", "--env-file", ".env.private-link", "-p", PROJECT, "--profile", "test",
    "-f", "compose.yaml", "-f", "compose.private-link.yaml",
]
ENV = dict(os.environ, IOT_PRIVATE_LINK_STATE=str(STATE), IOT_EDGE_STORAGE=str(STORAGE),
           IOT_HTTP_PORT="0", IOT_STACK_IMAGE_TAG=os.environ.get("IOT_PRIVATE_LINK_IMAGE_TAG", "test"))
helpers = run_path(str(ROOT / "scripts/ci/telemetry-faults.py"))
eventually, require, TENANTS = (helpers[key] for key in ("eventually", "require", "TENANTS"))
open_snapshot = run_path(str(ROOT / "scripts/pilot-reconcile.py"))["open_snapshot"]


def run(*args, check=True, capture=True):
    return subprocess.run(args, check=check, capture_output=capture, env=ENV, timeout=240, text=True)


def compose(*args, check=True):
    result = run(*COMPOSE, *args, check=False)
    if check and result.returncode:
        raise RuntimeError(f"Compose {args[0]} failed: {result.stderr.strip()}")
    return result


def database(query):
    return compose("exec", "-T", "timescaledb", "psql", "-XqAt", "-U", "iot", "-d", "iot",
                   "-v", "ON_ERROR_STOP=1", "-c", query).stdout.strip()


def commits():
    return {tenant: int(count) for tenant, count in (
        row.split("|") for row in database(
            "SELECT tenant_id, count(*) FROM telemetry.readings GROUP BY tenant_id"
        ).splitlines()
    )}


def container(service):
    return compose("ps", "-a", "-q", service).stdout.strip()


def spool_keys():
    with open_snapshot(STORAGE / "gateway.sqlite") as sqlite:
        return {
            row for tenant in TENANTS for row in
            sqlite.execute("SELECT tenant,sensor,event FROM spool WHERE tenant=? ORDER BY id LIMIT 125", (tenant,))
        }


def queued():
    text = compose("exec", "-T", "gateway", "wget", "-qO-",
                   "http://127.0.0.1:8080/actuator/prometheus").stdout
    return {tenant: float(count) for tenant, count in re.findall(
        r'^iot_gateway_spool_events\{tenant="([^"]+)"\}\s+(\S+)', text, re.MULTILINE
    )}


def receipt_keys():
    records = database("SELECT tenant_id,sensor_id,event_id FROM telemetry.event_receipts")
    return {tuple(row.split("|")) for row in records.splitlines()}


def confirm(keys):
    return keys <= receipt_keys()


def reconcile_backlog(saved, prior_receipts):
    """Check exact queued identities, including successful idempotent retries."""
    receipts = receipt_keys()
    readings = {tuple(fields[:3]): int(fields[3]) for fields in (
        line.split("|") for line in database("""
            SELECT tenant_id,sensor_id,event_id,count(*)
            FROM telemetry.readings GROUP BY tenant_id,sensor_id,event_id
        """).splitlines()
    )}
    missing_receipts = saved - receipts
    missing_readings = saved - readings.keys()
    duplicate_rows = sum(count - 1 for count in readings.values() if count > 1)
    replayed_before = Counter(key[0] for key in saved & prior_receipts)
    newly_committed = Counter(key[0] for key in saved - prior_receipts if key in receipts)
    result = {
        "already_committed": dict.fromkeys(TENANTS, 0) | dict(replayed_before),
        "new_receipts": dict.fromkeys(TENANTS, 0) | dict(newly_committed),
        "missing_receipts": len(missing_receipts),
        "missing_readings": len(missing_readings),
        "duplicate_rows": duplicate_rows,
    }
    require(not missing_receipts and not missing_readings and duplicate_rows == 0,
            f"Replay identity reconciliation failed: {result}; "
            f"missing receipt examples={sorted(missing_receipts)[:5]}; "
            f"missing reading examples={sorted(missing_readings)[:5]}")
    return result


def registry_http_status():
    result = compose("exec", "-T", "gateway", "wget", "-S", "-T", "5", "-O", "/dev/null",
                     "http://edge-listener:8081/internal/v1/registry", check=False)
    match = re.search(r"HTTP/\S+ (\d+)", result.stderr)
    return int(match[1]) if match else None


def use_overlay(overlay, enabled):
    if overlay in COMPOSE and not enabled:
        index = COMPOSE.index(overlay)
        del COMPOSE[index - 1:index + 1]
    elif enabled and overlay not in COMPOSE:
        COMPOSE.extend(("-f", overlay))


def boot_gateway(rust):
    use_overlay("compose.rust-gateway.yaml", rust)
    compose("up", "-d", "--no-deps", "--no-build", "--pull", "never",
            "--force-recreate", "--wait", "--wait-timeout", "45", "gateway")


def run_response_loss_handoffs():
    cloud = STATE / "cloud-upload-fault.conf"
    config = (ROOT / "config/nginx/cloud-uplink.conf").read_text()
    fallback = "    location / {"
    require(config.count(fallback) == 1, "Expected one fallback in the cloud test configuration")
    fault_route = """    location = /internal/v1/telemetry/batches {
        resolver 127.0.0.11 valid=5s ipv6=off;
        resolver_timeout 2s;
        set $upload_fixture http://upload-fault:8080;
        proxy_pass $upload_fixture;
        proxy_connect_timeout 2s;
        proxy_read_timeout 4s;
        proxy_next_upstream off;
    }

"""
    cloud.write_text(config.replace(fallback, fault_route + fallback))
    fault_script = ROOT / "scripts/ci/upload-response-fault.py"
    overlay = STATE / "upload-fault.json"
    overlay.write_text(json.dumps({"services": {
        "cloud-uplink": {"volumes": [f"{cloud}:/etc/nginx/conf.d/default.conf:ro"]},
        "upload-fault": {
            "image": "iot-platform-alarm-receiver:test",
            "entrypoint": ["python", "/test/upload-response-fault.py"],
            "command": [],
            "networks": ["gateway-api"],
            "volumes": [f"{fault_script}:/test/upload-response-fault.py:ro"],
        },
    }}))
    COMPOSE.extend(("-f", str(overlay)))
    compose("up", "-d", "--no-build", "--pull", "never", "upload-fault")
    compose("up", "-d", "--no-deps", "--no-build", "--pull", "never", "--force-recreate", "cloud-uplink")
    eventually("the fault proxy in pass-through mode", lambda: registry_http_status() == 401)

    evidence = []
    for source_is_rust in (True, False):
        compose("stop", "cloud-uplink")
        eventually("a populated spool for both tenants",
                   lambda: len(counts := queued()) == len(TENANTS) and min(counts.values()) >= 12)
        compose("stop", "simulator", "gateway")
        saved = spool_keys()
        baseline = receipt_keys()
        boot_gateway(source_is_rust)
        compose("exec", "-T", "upload-fault", "touch", "/tmp/iot-upload-fault/armed")
        compose("start", "cloud-uplink")
        eventually("one lost upload response for each tenant", lambda:
                   compose("exec", "-T", "upload-fault", "sh", "-ec",
                           "find /tmp/iot-upload-fault -maxdepth 1 -name 'lost-*' | wc -l"
                           ).stdout.strip() == "2", timeout=60)
        compose("stop", "gateway")
        witnessed = (receipt_keys() - baseline) & saved
        require({tenant for tenant, _, _ in witnessed} == set(TENANTS),
                "The lost responses did not produce a durable commit in both tenants")
        require(witnessed <= spool_keys(), "A lost response caused the source to discard a queued event")
        # The old benchmark count assertion would require new rows for IDs already committed.
        prior_replay = receipt_keys()
        require(witnessed <= prior_replay, "The response-loss fixture did not preserve durable receipts")
        boot_gateway(not source_is_rust)
        compose("exec", "-T", "upload-fault", "sh", "-ec",
                "rm /tmp/iot-upload-fault/armed /tmp/iot-upload-fault/lost-*")
        eventually("the replacement gateway to settle the existing queue", lambda:
                   queued() == dict.fromkeys(TENANTS, 0), timeout=90)
        reconciliation = reconcile_backlog(saved, prior_replay)
        require(sum(reconciliation["already_committed"].values()) >= len(witnessed),
                "The reconciliation failed to count successful response-loss retries")
        evidence.append({
            "source": "rust" if source_is_rust else "java",
            "target": "java" if source_is_rust else "rust",
            "reconciled": len(saved), "committed_with_response_lost": len(witnessed),
            "tenants": len(TENANTS), "duplicate_rows": reconciliation["duplicate_rows"],
            "reconciliation": reconciliation,
        })
        compose("start", "simulator")
    return evidence


def require_fresh_project():
    require(not run("docker", "ps", "-aq", "--filter",
                    f"label=com.docker.compose.project={PROJECT}").stdout.strip(),
            "Private-link drill needs a fresh disposable Compose project")
    require(not run("docker", "volume", "ls", "-q", "--filter",
                    f"label=com.docker.compose.project={PROJECT}").stdout.strip(),
            "Private-link drill found existing project volumes")
    require(not STATE.exists(), "Private-link drill needs an unused fixture storage directory")


def verify():
    require_fresh_project()
    try:
        run("./scripts/stack.sh", "private-link", "up-built", capture=False)
        if RUST_GATEWAY:
            run("docker", "build", "--target", "rust-gateway", "-t",
                "iot-platform-rust-gateway:dev", ".", capture=False)
            boot_gateway(rust=True)
            dashboard_port = int(compose("port", "frontend", "8080").stdout.strip().rsplit(":", 1)[1])
            browser_live = run_path(str(ROOT / "scripts/ci/rust-browser.py"))["live"]
            browser_live(dashboard_port, ".env.private-link", PROJECT)
        config = json.loads(compose("config", "--format", "json").stdout)["services"]
        require(set(config["gateway"]["networks"]) == {"sensors", "edge-api"},
                "Gateway can bypass the field proxy")
        require(set(config["backend"]["networks"]) == {"gateway-api", "database", "dashboard"},
                "Backend unexpectedly participates in the WAN or field network")
        require(all(not cfg.get("ports") for name, cfg in config.items() if name != "frontend"),
                "An internal service publishes a host port")
        require({name for name, cfg in config.items() if "wan" in (cfg.get("networks") or {})}
                == {"edge-uplink", "cloud-uplink"}, "Unexpected service on the WAN")
        image = config["gateway"]["image"]
        arch = run("docker", "image", "inspect", image, "--format", "{{.Architecture}}").stdout.strip()

        eventually("telemetry from both tenants over the private link", lambda: set(commits()) == set(TENANTS))
        result = compose("exec", "-T", "edge-uplink", "wget", "-S", "--no-check-certificate", "-O",
                         "/dev/null", "https://cloud-uplink:8443/internal/v1/registry", check=False)
        require(result.returncode and "400 Bad Request" in result.stderr,
                "Cloud ingress did not reject a caller without the client certificate")
        result = compose("exec", "-T", "cloud-uplink", "wget", "-S", "-T", "3", "-O",
                         "/dev/null", "http://edge-uplink:8081/", check=False)
        require(result.returncode and "HTTP/" not in result.stderr,
                "Field-only HTTP listener is accessible on the WAN")
        result = compose("exec", "-T", "gateway", "wget", "-S", "-O", "/dev/null",
                         "http://edge-listener:8081/internal/v1/other", check=False)
        require(result.returncode and "404 Not Found" in result.stderr,
                "TLS-authenticated proxy exposes an unexpected route")

        edge_proxy = container("edge-uplink")
        # Keep the gateway's network namespace stable while the remote endpoint is unreachable.
        compose("stop", "cloud-uplink")
        eventually("the gateway route to report loss of the cloud", lambda: registry_http_status() in (502, 504))
        before_cut_sample = queued()

        def both_tenants_buffered():
            counts = queued()
            return all(counts.get(tenant, 0) >= before_cut_sample.get(tenant, 0) + 8 for tenant in TENANTS)

        eventually("gateway buffering for both tenants after WAN cut", both_tenants_buffered)
        frozen = commits()
        compose("stop", "gateway")
        saved = spool_keys()
        require({tenant for tenant, _, _ in saved} == set(TENANTS), "Durable spool is missing a tenant")
        sampled = Counter(tenant for tenant, _, _ in saved)

        hidden_marker = MARKER.with_suffix(".disabled")
        MARKER.rename(hidden_marker)
        try:
            compose("up", "-d", "--no-deps", "--no-build", "--force-recreate", "gateway")
            eventually("storage preflight to reject the invalid mount", lambda: "missing, uninitialized"
                       in compose("logs", "gateway").stdout)
        finally:
            hidden_marker.rename(MARKER)

        compose("up", "-d", "--no-deps", "--no-build", "--force-recreate", "--wait", "gateway")
        def both_queues_survive():
            counts = queued()
            return all(counts.get(tenant, 0) >= sampled[tenant] for tenant in TENANTS)

        eventually("both durable queues after restart with the WAN still cut", both_queues_survive)
        require(frozen == commits(), "Cloud kept receiving readings during the WAN cut")
        compose("start", "cloud-uplink")
        eventually("the authenticated TLS link and backend route to return", lambda:
                   registry_http_status() == 401)
        eventually("recorded identities in the cloud receipt ledger", lambda: confirm(saved), timeout=65)
        require(container("edge-uplink") == edge_proxy, "Replay replaced the field uplink proxy")
        handoffs = run_response_loss_handoffs() if SPOOL_HANDOFF else []
        REPORT.parent.mkdir(parents=True, exist_ok=True)
        REPORT.write_text(json.dumps({
            "image_architecture": arch, "unauthenticated_cloud_rejected": True,
            "cloud_route_allowlist_verified": True, "storage_preflight_verified": True,
            "gateway_recreated_during_wan_outage": True, "replayed_identities": len(saved),
            "tenants": len(TENANTS),
            "gateway": "rust" if RUST_GATEWAY else "java",
            "live_controls_tested": RUST_GATEWAY,
            "shared_spool_handoffs": handoffs,
        }, indent=2) + "\n")
        print(REPORT)
    finally:
        LOG.parent.mkdir(parents=True, exist_ok=True)
        LOG.write_text(compose("logs", "--no-color", "--tail", "120", "edge-uplink", "cloud-uplink",
                               "gateway", "backend", check=False).stdout)
        compose("down", "--volumes", check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust-gateway", action="store_true")
    parser.add_argument("--spool-handoff", action="store_true")
    args = parser.parse_args()
    RUST_GATEWAY = args.rust_gateway
    SPOOL_HANDOFF = args.spool_handoff
    if SPOOL_HANDOFF and not RUST_GATEWAY:
        parser.error("The spool handoff requires --rust-gateway.")
    if RUST_GATEWAY:
        ENV.update(IOT_RUST_GATEWAY_PLATFORM="linux/amd64", IOT_RUST_GATEWAY_TAG="dev")
        REPORT = ROOT / "build/ci/rust-gateway-private-link.json"
        LOG = REPORT.with_suffix(".log")
    verify()
