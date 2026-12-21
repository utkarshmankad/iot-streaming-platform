# Rust release validation · M5.5.1

The ARM64 Rust backend and gateway passed the short release gates on 11 December 2026. They reconciled all **23,684 readings** across two tenants with zero unexplained loss, duplicate committed rows, drops or rejections. The separate [M5.4.2 accelerated outage](pilot-faults.md#rust-migration-outage-drill) validated a full day’s backlog volume.

## Workload

The ARM64 Colima VM used four CPUs, cached application images from revision `5969814d906e`, and a fresh Compose project with the private link and bind-mounted SQLite spool. Both runs used 60 one-hertz streams per tenant and seed `20260301`. The Rust measurement used 60 seconds of steady ingest after warmup at 120.41 readings per second.

Five authenticated readers across both tenants issued three requests each per resolution with the same sensor counts and lookback windows as the [Java baseline](java-soak-baseline.md#performance-and-capacity). Rust trends were measured during ingestion on the fresh database. The published Java five-reader measurements used the final 30-million-reading database after generation stopped. The separate Rust soak will provide the longer-run comparison.

| Check | Java baseline | Rust release check | Gate |
| --- | ---: | ---: | ---: |
| Ingest p95 | 1.421 s at cutoff | 1.425 s across 7,225 commits | ≤ 3 s |
| Trend p95, 15 min | 25.38 ms | 12.03 ms | ≤ 500 ms |
| Trend p95, hourly | 77.84 ms | 13.67 ms | ≤ 500 ms |
| Trend p95, daily | 42.03 ms | 12.12 ms | ≤ 500 ms |
| Trend p95, weekly | 43.84 ms | 14.15 ms | ≤ 500 ms |
| Unexplained losses and duplicate committed rows | 0 | 0 | 0 |

The Rust ingest p95 is interpolated within the 1.0–1.5 second histogram bucket. All 60 trend responses passed status and response-shape checks.

## Live replay

After 90 seconds of gateway isolation, the two gateway queues contained 5,421 and 5,520 readings. New generation continued for both tenants while the link reconnected and the two queues fell to 19 and 60 readings. The 10,862-reading decrease over 5.78 seconds gives a net backlog drain of 1,880 readings per second, **15.62×** steady load. TimescaleDB committed readings throughout recovery. Both gateway and simulator queues reached zero after the final drain. Exact journal, TimescaleDB and receipt-ledger reconciliation confirmed 11,820 events for tenant A and 11,864 for tenant B.

Raw test outputs and configuration remain in the private laptop evidence directory. This short release check covers live replay under the calibrated load. The Rust soak is tracked separately in the [implementation plan](../plan.md#m55--validate-and-cut-over-after-m44).

## Local cutover and rollback

The isolated laptop rehearsal started with Java on both sides and live traffic from both tenants. Before the first switch, the backup tool verified the PostgreSQL base backup, checkpoint WAL and both SQLite snapshots. The verified gateway snapshot contained 241 readings for tenant A and 219 for tenant B.

| Stage | Verified result |
| --- | --- |
| Backend switch, rollback and reapply | Switched Java → Rust → Java → Rust while the Java gateway continued ingesting. Both tenants resumed committing after each switch. The same TimescaleDB container preserved all sampled pre-switch receipt IDs, including writes originally accepted by Rust. |
| Gateway switch, rollback and reapply | Switched Java → Rust → Java → Rust while keeping the Rust backend. The same spool file remained mounted. At each switch, the cloud link stayed paused while online SQLite snapshots confirmed 30 retained IDs per tenant. All 60 IDs replayed after reconnection in each round. |
| Final exact reconciliation | 5,638 readings for tenant A and 5,621 for tenant B. Zero unexplained losses, duplicate committed rows, drops or rejections. |

Use the SQLite online backup operation from within the Linux VM for queue verification across runtime changes. A direct macOS read of the live VM-mounted WAL database returned a malformed-database error during the first attempt. Reading a consistent snapshot and waiting for the target rows in both tenants allowed exact verification. The rehearsal ended on the Rust pair within the isolated project. The subsequent default deployment uses the Rust pair and retains `local-java` as a rollback on the same volumes.
