# Java laptop baseline · M4.3 and M4.4

The Java deployment committed **30,116,603 readings** across two tenants. The simulator journal, TimescaleDB readings, and receipt ledger matched event by event, with **zero unexplained losses and zero duplicate rows**. The run delivered **0.974592 GB per active day**, 2.54% below the 1 GB/day target and within its 5% tolerance.

## Run and handoff

| Measurement | Result |
| --- | --- |
| Generation window | 30 November 2026, 23:51:29 IST to 3 December 2026, 23:51:29 IST |
| Elapsed and estimated active time | 72 h elapsed, 69 h 42 min 52 s active at the configured aggregate rate of 120 readings/s |
| Workload | 60 one-hertz streams per tenant, 2 tenants, 6 sensor types, seed `20260301` |
| Java source | `7419e14b16e8037393000d059ce1e85ad2894dae`, with a local simulator deadline patch for this run |
| Runtime | Mac17,3 with 24 GiB host RAM, ARM64 Colima, Docker 29.5.2, 4 Docker vCPUs, 7.74 GiB Docker RAM, PostgreSQL 17.9, TimescaleDB 2.27.0 |
| Queue handoff | Both queues were empty when the stopped snapshots were checked. Reconciliation ran with the simulator and gateway stopped. |

| Tenant | Generated and committed readings | Committed payload bytes | GB per active day |
| --- | ---: | ---: | ---: |
| A | 15,058,285 | 1,415,478,790 | 0.487296 |
| B | 15,058,318 | 1,415,481,892 | 0.487296 |
| Total | 30,116,603 | 2,830,960,682 | 0.974592 |

Active time is estimated from generated counts at the configured fleet rate. The difference from elapsed time was 2 h 17 min 8 s. The supervisor recorded 11 gaps and the monitoring receiver recorded 17 watchdog gaps. Those counts measure different signals and can overlap. The local power log records sleep and wake transitions. A separate run with an already expired deadline produced zero new samples. The last committed observation preceded the cutoff, and the simulator process exited about 23 seconds later on the supervisor's next tick.

Final evidence was captured on 4 December at 00:07:01 IST after recovering the stopped simulator database read. The SQLite data file had been checkpointed, with no remaining WAL. The original deadline held through the finalizer failure and recovery. Startup and intentional cutoff explain the associated target-availability alerts. The monitoring-target and broker-metrics alerts observed during the generation window resolved. [Soak finalization runbook](soak-finalization-runbook.md)

## Performance and capacity

The ingest histogram counted 30,114,054 of 30,116,603 commits within three seconds of gateway receipt, or 99.9915%. The five-minute p95 estimate at the cutoff was 1.421 s. The largest recorded five-minute estimate in the one-minute export was 1.833 s. The estimator reports a value only in windows with enough commits to calculate it.

| Checkpoint | Committed readings | Database (GB) | Docker disk free (GB) | Trend p95 15m / 1h / 1d / 1w (ms) |
| --- | ---: | ---: | ---: | --- |
| Before generation | 0 | 0.011 | 62.85 | No trend probe |
| Baseline | 591 | 0.011 | 62.84 | 9.03 / 5.87 / 4.11 / 3.96 |
| Day 1 | 10,371,570 | 4.889 | 54.57 | 7.98 / 7.32 / 5.54 / 4.34 |
| Day 2 | 19,748,888 | 9.306 | 47.45 | 9.87 / 9.59 / 7.18 / 6.15 |
| Final, after cutoff | 30,116,603 | 14.184 | 39.71 | 8.11 / 7.35 / 8.25 / 9.40 |

The checkpoint probes made three sequential requests per tenant, resolution and sensor count, using 1, 3, 6 and 10 sensors. A separate test on the preserved final dataset synchronized five readers across both tenants, with three requests per reader at each resolution. It reused the CI trend mix of 6 hours for 1 sensor at 15m, 48 hours for 3 sensors at 1h, 7 days for 6 sensors at 1d, and 28 days for 10 sensors at 1w. All 60 responses were valid. The p95 values were **25.38 / 77.84 / 42.03 / 43.84 ms**, respectively. The five-reader test ran after cutoff with generation stopped. The last active checkpoint has the sequential trend measurements shown above.

The final 14.184 GB database included 3.798 GB of raw reading tables, 4.161 GB of raw indexes, 3.526 GB of receipt tables, and 2.681 GB of receipt indexes. The simulator's identity journal was 8.227 GB and the gateway queue file was about 0.27 MB. WAL generation totaled 173.914 GB, with 0.537 GB resident at the final checkpoint. The Prometheus volume reached 0.118 GB, and the final retained day of container logs measured 7.63 MB. The host had 153.94 GB free at final capture. GB and MB use decimal units.

The largest sampled queued counts were 159 simulator entries and 279 gateway entries across the two tenants. Peak sampled gateway queue age was 208 seconds during the run. TimescaleDB reached 2.51 GiB RAM in the final checkpoint sample. The last active samples recorded about 234 MiB for the backend, 217 MiB for the gateway, and 307 MiB for the simulator. These are checkpoint samples. The main storage costs were the database, indexes, and the simulator's identity journal.

## Restore and acceptance evidence

The separate M4.2 restore used a verified client-side encrypted backup downloaded from Google Drive. The isolated restore rejected a damaged queue copy and reconciled all 921 queue identities with zero unconfirmed. Database RPO was 1.212 s, gateway snapshot RPO was 2.880 s, and simulator snapshot RPO was 2.640 s. The restored system was queryable in 18.693 s, and backlog confirmation took 18.988 s of observed replay. The M4.3 soak used the preserved local volumes and had no independent backup target configured. [M4.2 recovery record](https://github.com/utkarshmankad/iot-streaming-platform/pull/62)

| Criterion | Result and evidence |
| --- | --- |
| AC-01 | Passed in the protected Compose/browser pipeline and the laptop soak. Recovery of preserved state was exercised in the restart cases. [Compose and browser CI](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/46377436568) |
| AC-02 | Passed at 0.974592 GB per active day and after full identity reconciliation. The separate fault suite verified backlog recovery. [Operational and fault verification](https://github.com/utkarshmankad/iot-streaming-platform/pull/49) |
| AC-03 | Ingest met the three-second target. Active checkpoints recorded sequential trend probes. The final-size five-reader check passed after cutoff, so simultaneous active-load latency at the last soak checkpoint remains unmeasured. Earlier five-reader live-ingest verification used the CI workload. [Trend and ingest performance checks](https://github.com/utkarshmankad/iot-streaming-platform/pull/35) |
| AC-04 | Passed in deterministic analytics and late-arrival fault tests. The soak dashboard served all four resolutions at each checkpoint. [Analytics verification](https://github.com/utkarshmankad/iot-streaming-platform/pull/31) · [Late-arrival verification](https://github.com/utkarshmankad/iot-streaming-platform/pull/49) |
| AC-05 | Passed in the laptop command and liveness checks. The soak kept the generation fleet enabled. [Command and liveness verification](https://github.com/utkarshmankad/iot-streaming-platform/pull/40) |
| AC-06 | Covered by this report and the local CSV exports for checkpoints, tenant totals, trends and interruptions. |
| AC-07 | Passed in the separate laptop pilot. It accumulated 24 active hours during isolation, checked recovery and chart repair, and reconciled both tenants. [Completed M4.2 pilot record](https://github.com/utkarshmankad/iot-streaming-platform/blob/7419e14b16e8037393000d059ce1e85ad2894dae/plan.md#m4--calibrate-pilot-soak-and-report) |
| AC-08 | Passed in the M4.2 encrypted-copy restore. The measured RPO and recovery timing are reported above. [Independent restore evidence](https://github.com/utkarshmankad/iot-streaming-platform/pull/62) |
| AC-09 | Passed in mixed-event, schema, replay, and conflict checks. The 72-hour run also reconciled the full receipt ledger. [Telemetry integration verification](https://github.com/utkarshmankad/iot-streaming-platform/pull/27) |
| AC-10 | Passed in broker restart, lost receipt, tenant ACL, and Protobuf validation checks. [Full-path reliability evidence](https://github.com/utkarshmankad/iot-streaming-platform/pull/29) · [Extended fault suite](https://github.com/utkarshmankad/iot-streaming-platform/pull/49) |
| AC-11 | Passed in the local backlog, scratch storage and overdue archive drills. The soak separately retained alarm and watchdog history. [M4.2 pilot record](https://github.com/utkarshmankad/iot-streaming-platform/blob/7419e14b16e8037393000d059ce1e85ad2894dae/plan.md#m4--calibrate-pilot-soak-and-report) |
| AC-12 | Passed in the hosted short fault suite and extended local pilot. [Hosted fault checks and artifacts](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/44820834063) · [Local pilot record](https://github.com/utkarshmankad/iot-streaming-platform/blob/7419e14b16e8037393000d059ce1e85ad2894dae/plan.md#m4--calibrate-pilot-soak-and-report) |

The workstation retains the sealed simulator database, checkpoints, sample timeline, Prometheus export, alarms, and both-tenant reconciliation JSON. The local CSVs preserve the measured counts, byte totals, checkpoint timings and gaps. The report publishes aggregate measurements and links to prior verification. The source volumes, credentials, and raw event evidence stay local.
