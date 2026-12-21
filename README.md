# Environmental IoT streaming platform

A multi-tenant platform for exploring environmental telemetry on a laptop. The simulator generates temperature, humidity, air pressure, PM2.5, ambient light, and oxygen readings. The Rust gateway validates incoming readings and buffers accepted events before forwarding them to a Rust backend and TimescaleDB. The React dashboard shows 15-minute, hourly, daily, and weekly trends and lets operators pause or resume individual sensor streams.

## Quickstart

Install Docker with Compose and OpenSSL. Start Docker, then run these commands from the repository root:

```sh
./scripts/stack.sh local up
curl --fail http://127.0.0.1:8080/healthz
```

1. Open the [local dashboard](http://127.0.0.1:8080).
2. Sign in as `operator-a` using the generated value of `IOT_STACK_OPERATOR_A_PASSWORD` in the local `.env.stack` file. The other demo account is `operator-b` and uses `IOT_STACK_OPERATOR_B_PASSWORD`. Each starts in a separate tenant.
3. Select a metric and an enabled sensor. Once readings arrive, open a 15-minute trend. Use **Pause** and then **Resume** on the sensor and wait for the dashboard to confirm each command.

The standard local deployment runs the Rust backend and gateway, the Java simulator and Flyway registry provisioner, and the existing React dashboard. The initial build downloads images and dependencies. Later, `./scripts/stack.sh local offline-up` can recreate the stack from cached images. Use `./scripts/stack.sh local status` to check readiness and `./scripts/stack.sh local down` to stop while preserving data. The [Docker guide](docs/local-deployment.md) covers configuration, troubleshooting, and the explicit reset command.

## How it works

![Telemetry flows from the simulated sensors and their SQLite outbox over MQTT through Mosquitto to the Rust gateway and its SQLite spool, then to the Rust backend and TimescaleDB. The React dashboard queries and controls sensors through the backend API.](docs/diagrams/telemetry-pipeline.png)

The simulator keeps an event until the gateway confirms a durable write. The gateway keeps it until the backend returns a terminal outcome after its database transaction. A retry uses the original event ID, so a lost response can be recovered without writing a duplicate reading. [Ingestion and idempotency](architecture.md#3-telemetry-data-flow-and-idempotency)

### Field and cloud on one Mac

![The simulator, Mosquitto, gateway and mounted storage are on the simulated field side. TLS with mutual authentication connects only the field and cloud proxies. The backend, dashboard and database are on the cloud side.](docs/diagrams/private-link-topology.png)

Start the optional Rust field/cloud profile with `./scripts/stack.sh rust-private-link up` and open the [private-link dashboard](http://127.0.0.1:18086). It uses separate demo credentials in `.env.rust-private-link` and a mounted directory as the gateway’s SD-card stand-in. Use the [private-link runbook](docs/private-link.md) for WAN outages, replay, and the surviving-field restore drill.

## Find the right guide

| If you want to… | Start here |
|---|---|
| Run, configure, or troubleshoot the containers | [Local Docker deployment](docs/local-deployment.md) |
| Build, test, or debug a change | [Local development](docs/local-development.md) · [Code map](docs/code-map.md) · [CI](docs/ci.md) |
| Understand delivery, tenant isolation, storage, or commands | [Architecture](architecture.md) · [Browser OpenAPI](contracts/openapi/browser-v1.yaml) · [Protobuf contracts](contracts/proto/) |
| Measure throughput or reproduce a failure | [Calibration](docs/calibration.md) · [Pilot fault drills](docs/pilot-faults.md) |
| Protect data or restore after an outage | [Backup and recovery](docs/recovery.md) · [Field reconciliation](docs/private-link.md#reconcile-the-surviving-field-simulator) |

## Project status

The Java baseline, Rust migration, accelerated outage simulation and local cutover rehearsals are complete. The standard Docker deployment selects the Rust backend and gateway. Use `./scripts/stack.sh local-java up` for the Java rollback on the same local data. The owner deferred M5.5.3 soak reporting and physical ARM64 validation. The multi-tenant target is about **1 GB of unique telemetry payloads per active day**. [Requirements](specs.md) · [Implementation plan](plan.md#m5--migrate-the-cloud-backend-and-arm64-gateway-to-rust) · [Rust validation](docs/rust-release-validation.md)
