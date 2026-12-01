# Environmental IoT streaming platform implementation plan

**Version 0.1 · Baseline [specs.md v0.5](specs.md) and [architecture.md v0.5](architecture.md)**

Repository baseline: `architecture.md` is recorded in local commit `af3a48d`. This plan uses M0 for scaffolding and environment setup, then builds each feature on that foundation. Deployment means a local Docker Compose stack on the laptop. GitHub hosts the source and runs CI.

## How to work through the plan

M5 uses the integration branch described in its milestone. The following workflow applies to tasks targeting `main`.

Each checklist item is a short-lived branch and pull request from current `main`, named `<type>/<task-id>-<description>`. Use a Conventional Commit title and include the relevant spec IDs, verification evidence and any known limits. Split items that cannot land independently into smaller task IDs. Keep the task unchecked in its implementation PR. After GitHub confirms that PR merged into `main`, open a docs-only PR to check off the task and link the implementation PR in the Change history. The completion PR uses the same required CI and squash-merge rules. Keep unfinished feature paths behind configuration until they can pass a full smoke test.

Use a separate checkout for implementation. The hourly runner fetches and fast-forwards the laptop checkout of `main` at the start of each run and after a confirmed merge. It verifies that the local commit and tracked tree match `origin/main`. If local changes, a different branch or divergent commits prevent a safe fast-forward, report the blocker and preserve the checkout.

## M0 · Scaffold the project and development and deployment environments

- [x] **M0.1 · Clean repository setup.** Land this documentation baseline through the repository bootstrap PR. Set `main` as trunk. Add the initial README, local setup guide, configuration conventions and ignore rules for credentials, local state, logs, backup files and benchmark exports. Establish a one-task PR template and CODEOWNERS. *(GIT-01, GIT-02)*
- [x] **M0.2 · Toolchain and source tree.** Create the Gradle Kotlin DSL root and separate `backend/`, `gateway/` and `simulator/` Java modules. Scaffold `frontend/` with React, TypeScript and Vite. Add `contracts/openapi/`, `contracts/proto/`, `perf/`, `observability/` and `scripts/`. Pin Temurin Java 25, Spring Boot, Gradle Wrapper, Node and npm. Commit dependency locks and verify the chosen PostgreSQL/TimescaleDB and MQTT images for laptop and CI architectures. *(REQ-01, ING-01, CI-01)*
- [x] **M0.3 · Development environment.** Supply `.env.example`, per-environment configuration, disposable credential setup and documented commands for build, lint, unit and integration tests, frontend hot reload, debugging and stack teardown. A dev Compose override can expose needed debug ports on loopback. Validate from a clean checkout without relying on installed application dependencies outside the documented toolchain. *(REQ-01, ING-04, OPS-01)*
- [x] **M0.4 · Local deployment environment.** Build separate images for simulator, gateway, Java API and React/Nginx. Wire Mosquitto, TimescaleDB, Prometheus, Alertmanager and alarm-receiver scaffolds. Set up private networks, health/readiness checks, named volumes for persistent state and bounded container logs. Publish only the dashboard on loopback by default. Add local deployment and test profiles, a separate CI project name and disposable CI volumes. Demonstrate that the built stack can restart with internet access blocked after images are present. *(REQ-01, OPS-01, OBS-01, OBS-03, FT-01)*
- [x] **M0.5 · CI bootstrap.** Set up GitHub Actions for PRs, pushes to `main` and manual dispatch. Start with branch/title hygiene, secret and tracked-data guards, actionlint, Java formatting and test infrastructure, frontend checks, image lint/build/scan and Compose health smoke. Add the remaining Invoice Intel-style checks as their components land, including merged JaCoCo coverage ≥85%, static analysis, CodeQL, dependency review and Gatling. Aggregate all expected jobs into `CI gate`. Validate docs-only skip behavior and schedule nightly mutation and image checks as their inputs become available. *(CI-01, CI-02, CI-03)*
- [x] **M0.6 · Branch protection.** Once the Actions check is visible, apply and verify `main-trunk`: required PRs, strict `CI gate`, squash-only merge, linear history, resolved threads, no bypass, and no force-push or deletion. Verify enforcement on the public repository following the owner decision recorded in M0.1. Configure available security features and grouped Dependabot updates. *(GIT-02, CI-03)*

**Exit gate.** A clean clone can build, start the dev and local deployment profiles, open the React shell, and pass the Compose health smoke and CI gate. Versions, configuration, persistent destinations and reset procedures are documented. Verify branch protection before marking its task complete.

## M1 · Provision tenants and deliver the telemetry path

- [x] **M1.1 · Tenant and registry foundation.** Add Flyway migrations for tenant memberships, gateway and device assignment, sensor registry, schema-version metadata and sensor state. Implement tenant authorization, credential provisioning, broker topic ACL generation and verified gateway registry snapshots. Seed two tenants with overlapping sensor and event IDs. *(TEN-01–03, ING-04)*
- [x] **M1.2 · Payload contracts and generator.** Check in Protobuf messages, per-type validators and fixtures for all six simulated sensor types. Implement seeded one-hertz generation, byte accounting, heartbeats and durable simulator checkpoints and outbox. Publish over MQTT 5 and correlate application receipts separately from PUBACK. *(REQ-02–04, ING-01–02)*
- [x] **M1.3 · Gateway spool.** Implement MQTT subscriptions, topic/identity and schema checks, atomic SQLite enqueue, durable receipts, and per-tenant queue budgets. Flush HTTP Protobuf batches at 250 records or one second. Add bounded retries, fair live/replay scheduling and permanent rejection accounting. *(ING-01–02, TEN-02, OPS-04)*
- [x] **M1.4 · Idempotent backend ingest.** Create the TimescaleDB hypertable, tenant/time indexes, and receipt ledger. Revalidate events and transactionally commit ledger and reading changes. Return stable per-event outcomes for mixed batches. Test concurrent duplicates, changed-content conflicts and retries after a lost commit response. *(ING-01–03, AC-09)*
- [x] **M1.5 · Telemetry smoke and reliability verification.** Add CI tests for tenant MQTT isolation, simulator silence, gateway and broker restart, lost application receipt and backend/database failure. Assert a traceable terminal result for each generated event after drain. Wire the full-path smoke test into `CI gate`. *(FT-01–03, AC-02, AC-09–10)*

**Exit gate.** Two tenants send validated readings from the simulator through MQTT and the durable gateway to TimescaleDB. Restart and replay checks prove original event identity is preserved and duplicate rows are suppressed.

## M2 · Ship the trend API and React dashboard

- [x] **M2.1 · Analytics storage.** Implement per-tenant 15-minute continuous aggregates, a consistent raw-tail boundary, weighted rollups and durable repair for late events. Test UTC and Monday alignment, gaps, partial buckets and late arrivals. *(UI-02–03, AC-04)*
- [x] **M2.2 · Read API and sessions.** Complete browser OpenAPI definitions and implement tenant-aware login/session behavior, sensor list and trends endpoints. Enforce pagination, bucket alignment, 30-day history and ten-sensor query limits. Test boundary and error responses, tenant switching and isolation. *(UI-01–02, TEN-01–03)*
- [x] **M2.3 · Dashboard and performance gate.** Add tenant selection, registry and sensor status, the four trend resolutions, freshness, partial and empty buckets, polling and failures. Add browser and Gatling tests, including five concurrent readers during ingest. Wire short performance assertions into CI. *(UI-01–03, AC-01, AC-03–04, CI-01–02)*

**Exit gate.** The dashboard displays accurate tenant-scoped results at all four resolutions. Short load tests report ingest and trend latency and compare them with AC-03.

## M3 · Ship acknowledged controls, alarms and recovery

- [x] **M3.1 · Control APIs and durable command state.** Implement the command create/status API, idempotency, operator permissions, outbox, expiry and monotonic per-sensor versions. Add gateway polling and MQTT relay, durable simulator apply and acknowledgment. Verify retries, expired and superseded commands, and tenant boundaries. *(CTL-01–02, TEN-01–03, AC-05)*
- [x] **M3.2 · Control UI and liveness.** Add per-sensor on/off actions and show desired, pending and confirmed state. Distinguish stale readings, lost heartbeat and confirmed pause. Test the online five-second p95 command target and offline pending/expiry behavior. *(UI-01, CTL-01–02, AC-05)*
- [x] **M3.3 · Observability and alarms.** Add pipeline metrics, structured logs, daily exports and capacity alerts. Configure Prometheus rules, Alertmanager routing and a persistent SQLite alarm ledger independent of TimescaleDB. Test firing, resolution, duplicate notifications, receiver recreation, access control and missing-metrics behavior. *(OBS-01–04, AC-11)*
- [x] **M3.4 · Backup and restore tooling.** Add PostgreSQL base backup and continuous WAL archival, SQLite online queue snapshots, manifests, checksums and isolated restore commands. Document target storage, backup expiry, recovery reconciliation and stale-command prevention. Measure RPO, restore time and backlog drain separately. *(OPS-04–06, AC-07–08)*
- [x] **M3.5 · Fault suites and operational handoff.** Implement the remaining CI fault scenarios, package the pilot fault profile and runbook, and attach evidence per architecture §9. Test fault durations, alerts, tenant isolation and reconciled readings. Ensure CI artifacts are retained and confirm nightly checks and security jobs run. *(FT-01–03, AC-09–12, CI-02–03)*

**Exit gate.** A browser pause/resume round trip succeeds only after simulator confirmation. CI exercises the short failure suite, and all commands and evidence locations for the outage and restore drills are documented.

## M4 · Calibrate, pilot, soak and report

- [x] **M4.1 · One-hour calibration.** Measure original binary payload size, choose a one-hertz sensor count for 1 GB per active day across at least two tenants, and estimate raw, index, ledger, WAL, queue and backup growth. Record hardware, versions, Compose limits, seeds and headroom. *(REQ-03–04, OPS-01–02)*
- [x] **M4.2 · 24-hour steady pilot and 24-hour outage test.** Validate 1 GB/day ±5%, throughput, latency and resource headroom during 24 hours of steady ingestion. Align the pilot runbook with architecture FT-01G. In a separate fault window, disconnect the gateway from the backend and accumulate 24 active hours at the calibrated rate. Record laptop sleep and wake times separately, keep the link disconnected, and extend the same run to recover the active time. Verify the partition after wake and report the sleep gap. Measure peak backlog, replay rate and drain time while live ingestion continues. Verify chart repair and reconcile each tenant. Also run WAN-only isolation, a separate queue saturation case, an isolated restore from the independent encrypted backup and the alarm watchdog drill. The restore may use a freshly downloaded, client-side encrypted Google Drive copy. Run the local archive interruption check separately and record cloud transfer and internet dependency. Record actual gaps, RPO and recovery times. Fix failures and repeat affected checks. *(OPS-02–06, OBS-04, AC-02–03, AC-07–08, AC-11–12)*
- [ ] **M4.3 · Passive laptop soak, up to three elapsed days.** After M4.2 passes, run the calibrated multi-tenant workload in the background on the Mac. Generate readings and collect evidence while the Mac is awake and the local Docker stack is ready. Let the Mac sleep normally. Resume automatically in the same run with the same volumes after wake and stack readiness. Record sleep and service interruptions as gaps and count only actual generation toward active runtime. Stop the soak at 72 elapsed hours from first start, including sleep and downtime. If the deadline passes while the Mac is asleep, finalize on wake without restarting the soak. Record actual active hours, throughput per active day, per-tenant counts, storage growth, latency and alarms. Measure comparable trend queries at baseline, at daily checkpoints reached during active operation and in the final available sample. Hand preserved queues and evidence to M4.4 for drain and reconciliation. Verify sleep, automatic resume and expiry across sleep with a short local test. *(REQ-03–04, OPS-02–03, AC-02–06)*
- [ ] **M4.4 · Reconcile and publish the local run report.** Drain queues, reconcile identities and losses per tenant, verify restore evidence, and export CSV and Markdown covering volume, storage growth, performance, downtime, alarms and limits. Link each acceptance criterion to its evidence in the report. *(AC-01–12)*

**Exit gate.** The report records pass/fail and supporting evidence for every acceptance criterion. Performance and recovery targets are confirmed by observations from the actual laptop deployment.

## M5 · Migrate the cloud backend and ARM64 gateway to Rust

Build and test M5.1–M5.4 on `work/rust-migration` while the Java soak and M4.4 proceed. Open M5 task PRs against that branch and run the existing CI gate. Use an isolated Compose project for development and CI for load tests during the soak. Start release validation and cutover only after M4.4 publishes the Java baseline.

### M5.1 · Scaffold Rust and establish compatibility

- [x] **M5.1.1.** Set up the Cargo workspace, Rust Docker build targets, isolated Compose project, and Rust checks in the existing CI gate.
- [x] **M5.1.2.** Generate Rust types from the existing Protobuf contracts and reuse the browser OpenAPI contract.
- [x] **M5.1.3.** Capture Java behavior and prepare populated TimescaleDB and SQLite fixtures for migration and rollback tests.

### M5.2 · Replace the cloud backend

- [x] **M5.2.1.** Port registry provisioning, gateway authentication, telemetry ingestion, and heartbeats. Preserve schema validation, idempotency, and per-tenant authorization.
- [x] **M5.2.2.** Port dashboard sessions, trends, sensor controls, and command expiry. Preserve the existing TimescaleDB schema and migration history.
- [ ] **M5.2.3.** Verify the Java gateway and React dashboard against the Rust backend, including alerts and restore behavior.

### M5.3 · Replace the ARM64 gateway

- [ ] **M5.3.1.** Build the Linux ARM64 image and run it on the Mac with the four-CPU limit, Mosquitto, the private link, and a separate mount representing the SD card.
- [ ] **M5.3.2.** Port MQTT validation, the registry cache, durable SQLite buffering, fair replay, and command acknowledgments. Send the application-level acceptance receipt only after the reading is durably queued.
- [ ] **M5.3.3.** Verify that Rust and Java can each resume from the same populated spool, including after a restart or lost upload response.

### M5.4 · Prove compatibility and recovery

- [ ] **M5.4.1.** Test all four Java/Rust backend and gateway combinations. Verify tenant isolation, trend accuracy, and sensor controls.
- [ ] **M5.4.2.** Repeat the 24-active-hour outage and replay drill, storage and restart faults, and backup and restore. Reconcile both tenants’ event IDs.
- [ ] **M5.4.3.** Benchmark each replacement independently under the same load and durability settings. Record image size, RAM, CPU per reading, p95/p99 latency, and backlog drain time.

### M5.5 · Validate and cut over after M4.4

- [ ] **M5.5.1.** Compare the release candidate with the completed Java report. Require zero unexplained event loss or duplicate committed rows, trend p95 ≤ **500 ms**, ingest p95 ≤ **3 s**, and replay throughput ≥ **4×** steady load.
- [ ] **M5.5.2.** Rehearse both switches and rollbacks with verified backups. Cut over the local backend first using the existing TimescaleDB, then switch the gateway with its existing spool. If rollback is needed, restart Java against the current data so writes accepted by Rust are preserved.
- [ ] **M5.5.3.** Run a separate Rust soak, publish the comparison, and merge through protected `main`. Before production field rollout, validate restart, power loss, and SD-card behavior on one real ARM64 gateway.

## Acceptance evidence map

| Spec acceptance | Primary evidence |
|---|---|
| AC-01 · Clean startup and restart | M0 health smoke and M1–M3 integrated Compose/browser smoke |
| AC-02–03 · Volume, reconciliation and latency | M4 calibration, pilot and soak measurements |
| AC-04–05 · Correct trends and controls | M2 analytics/browser tests and M3 command tests, with M4 spot checks |
| AC-06 · Run report | M4 CSV and Markdown exports |
| AC-07–08 · 24-hour outage and restore | M4.2 24-active-hour queue/replay and isolated restore drill results |
| AC-09–10 · Schema, duplicates and MQTT | M1 ingest and CI fault results |
| AC-11–12 · Alerts, failure suites and tenant boundaries | M3 CI artifacts and M4 pilot evidence |

## Follow-ups

Record validated work discovered during implementation with a stable ID, originating task or PR, expected outcome, and dependencies. Use checklist entries. The hourly runner can select an actionable follow-up after earlier eligible milestone tasks. A follow-up requiring an owner decision stays blocked until the decision is recorded.

- [x] **FU-01 · Nightly mutation testing.** Origin: M0.5. After M1.4 and M3.1 add PIT coverage for the critical ingestion and command code to the nightly workflow and retain its report. Validate the scheduled run in M3.5. *(CI-03)*

- [x] **FU-02 · Reuse Gradle downloads in local image builds.** Origin: M1.4. After M1.5, verify that the laptop’s Compose build reuses one pinned Gradle download and shared Java build inputs for the three service images. Exercise both clean and warm builds and keep the existing offline recreation path. *(OPS-01, CI-01)*

- [x] **FU-03 · Simulate the field/cloud private link on the Mac.** Origin [PR #37](https://github.com/utkarshmankad/iot-streaming-platform/pull/37) and the approved private-link decision. Add an optional Compose deployment with the gateway and Mosquitto on the simulated field side and the backend, TimescaleDB and dashboard on the simulated cloud side. Verify ARM64 image use, mounted storage preflight, authenticated encryption, network boundaries, gateway restart persistence and replay after the uplink is cut. *(REQ-05–06, OPS-04)*

- [x] **FU-04 · Reconcile surviving simulated field devices before restoring control.** Origin [PR #45](https://github.com/utkarshmankad/iot-streaming-platform/pull/45). After FU-03, keep the field simulator's state across a cloud-side restore. Verify its reported sampling state and applied-version floor before reopening control. Exercise late acknowledgments and stale commands over the private-link profile, then confirm a new command applies. *(REQ-06, CTL-01–02, OPS-06)*

- [x] **FU-05 · Exercise database ingestion paths under PIT.** Origin [PR #47](https://github.com/utkarshmankad/iot-streaming-platform/pull/47). After FU-01 and M3.5, use focused database fixtures to exercise the backend mutation gaps in tenant-scoped admission, deduplication and conflict persistence. Compare executed mutations and publish the report without changing the required PR checks. *(CI-03, ING-01–03)*

- [x] **FU-06 · Confirm the scheduled Nightly trigger.** Origin [M3.5 completion PR #50](https://github.com/utkarshmankad/iot-streaming-platform/pull/50). The manual Nightly run on main passed PIT and image scanning, and GitHub had yet to report a scheduled run when M3.5 closed. Check the next 03:00 IST trigger on protected main and retain the scheduled run and mutation-report links. Keep Nightly outside the required PR gate. *(CI-03)*

- [x] **FU-07 · Measure ingest latency below the three-second threshold.** Origin [M4.1 calibration](docs/calibration.md). The current histogram verifies the three-second p95 bound. Add finer buckets below that threshold so the soak report can compare observed p95 estimates across days. Preserve the existing SLO check and verify the reported percentile against a known latency distribution. *(OPS-02, AC-03, AC-06)*

- [x] **FU-08 · Preserve the primary SQLite write error during spool recovery.** Origin M4.2 bounded filesystem drill. The full gateway volume surfaced a generic SQLite result code. Check whether JDBC rollback or autocommit cleanup masks the original write error and preserve both errors in diagnostics. Verify on an independent scratch volume after M4.2. *(OPS-04, AC-11)*

- [x] **FU-09 · Preserve the primary SQLite write error in the simulator outbox.** Origin FU-08 review. The outbox uses the same JDBC rollback and autocommit cleanup sequence. After FU-08, reproduce and fix error masking on a disposable simulator volume. Verify that the simulator reports the original write error and any cleanup error, recovers when space is freed, and preserves queued events and generation checkpoints. *(ING-02, OPS-04, AC-11)*

## Change history

Record changes to milestone sequence, tasks or exit gates here in the same pull request as the edit. Add one entry per change request with its date or version, a short summary, and the affected IDs or sections when applicable. Use a PR or commit reference when available. When a request changes more than one document, record its effect in each affected file.

| Baseline or change | Local commit | Delivery changes recorded |
|---|---|---|
| v0.1 | `c0ef289` | Established M0 as scaffolding from scratch, including development, laptop deployment and CI. Sequenced telemetry, trends, controls and recovery, then calibration, pilot and 15-day soak. Added milestones, exit gates and acceptance evidence. |
| Documentation tracking | This revision | Added a record of delivery-plan changes and the convention for future entries. |
| Hourly task runner | This revision | Added a Follow-ups section for implementation discoveries and owner decisions. |
| M0.1 repository setup | This revision | Recorded the public repository decision, protected trunk and bootstrap CI from PR #1. Added onboarding, contribution and local file conventions. |
| M0.2 toolchain scaffold | This revision | Added the three Java modules, React shell, locked dependencies, and the planned source directories. Verified build and image-platform availability. |
| Post-merge task tracking and sync | This revision | Moved the completion checkbox to a protected follow-up PR after the implementation merge. Added safe local synchronization and verification against GitHub main. |
| M0.3 development environment | [PR #5](https://github.com/utkarshmankad/iot-streaming-platform/pull/5) | Completed after the implementation merged. Verified a clean build, backend startup test, and authenticated loopback development services. |
| M0.4 local deployment environment | [PR #7](https://github.com/utkarshmankad/iot-streaming-platform/pull/7) | Completed after merge. Verified nine healthy services, bounded logs, internal networking and offline recreation with retained database and spool data. |
| M0.5 PR pipeline | This revision | Added the requested CI stages and wired them into the required gate. Documented the initial scaffold coverage and performance policies. |
| M0.5 nightly scan | This revision | Scheduled fresh image scans outside the merge gate. Tracked mutation testing once ingestion and command code is available. |
| M0.5 CI bootstrap | [PR #9](https://github.com/utkarshmankad/iot-streaming-platform/pull/9) | Completed after merge. Verified all PR stages and the strict gate, configured the nightly image rescan, and recorded deferred PIT work in FU-01. |
| M0.6 repository protection | This revision | Verified the active public-repository ruleset, enabled secret scanning, push protection, and Dependabot security fixes, and added grouped weekly dependency updates. |
| M0.6 branch protection | [PR #11](https://github.com/utkarshmankad/iot-streaming-platform/pull/11) | Completed after merge. Verified live branch rules and GitHub security settings, and landed grouped Dependabot updates. |
| M1.1 registry foundation | This revision | Added registry migrations, scoped authorization, demo provisioning and snapshot/cache integration coverage. Kept telemetry generation and browser sessions in their scheduled tasks. |
| M1.1 tenant and registry foundation | [PR #20](https://github.com/utkarshmankad/iot-streaming-platform/pull/20) | Completed after merge. Verified the TimescaleDB registry, row-level tenant isolation, MQTT topic restrictions and gateway snapshot persistence through offline recreation. |
| M1.2 simulator contracts and outbox | This revision | Added six sensor fixtures, registry-driven generation, tenant byte budgets, and a broker integration test that verifies replay after PUBACK until an application receipt arrives. Added a Compose smoke check for buffering and reconnect during a broker restart. |
| M1.2 payload contracts and generator | [PR #23](https://github.com/utkarshmankad/iot-streaming-platform/pull/23) | Completed after merge. Verified all six sensor schemas, tenant-scoped durable generation, unchanged retries until a valid application receipt, and broker outage recovery. |
| M1.3 gateway spool | This revision | Added per-tenant MQTT admission, durable receipts, SQLite queue accounting, and bounded HTTP delivery. Verified restart and retry using a real broker and a backend fixture. |
| M1.3 gateway spool | [PR #25](https://github.com/utkarshmankad/iot-streaming-platform/pull/25) | Completed after merge. Verified tenant-scoped durable admissions, quota and duplicate behavior, and restart with a cached registry followed by correlated HTTP delivery. |
| M1.4 transactional backend ingest | This revision | Added the internal Protobuf endpoint, TimescaleDB storage and tenant receipt ledger. Added coverage for mixed batches, concurrent claims, rollback and lost responses. Recorded repeated local container build downloads in FU-02. |
| M1.4 idempotent backend ingest | [PR #27](https://github.com/utkarshmankad/iot-streaming-platform/pull/27) | Completed after merge. Verified two-tenant TimescaleDB writes, mixed results, concurrent claims, transactional rollback, and idempotent replay after a lost response. |
| M1.5 telemetry fault suite | This revision | Added isolated Compose fault checks and CI evidence for receipt loss, silence, restarts, schema and tenant isolation, and exact terminal reconciliation. |
| M1.5 telemetry fault verification | [PR #29](https://github.com/utkarshmankad/iot-streaming-platform/pull/29) | Completed after merge. The required Smoke test verified receipt loss, silence, service recovery, tenant and schema isolation, and exact terminal reconciliation with zero duplicate rows or unexplained losses. |
| M2.1 analytics storage | This revision | Added TimescaleDB refresh and repair jobs, scoped trend storage, and integration checks for UTC alignment, weighted means, gaps, partial buckets and late arrivals. |
| M2.1 analytics storage | [PR #31](https://github.com/utkarshmankad/iot-streaming-platform/pull/31) | Completed after merge. Verified scheduled refresh and repair, snapshot-consistent raw and materialized coverage, weighted UTC rollups, tenant isolation, partial buckets, gaps, and existing-history backfill. |
| M2.2 browser read API | [PR #33](https://github.com/utkarshmankad/iot-streaming-platform/pull/33) | Completed after merge. Verified session and CSRF rotation, tenant switching and isolation, cursor pagination, four UTC trend resolutions, OpenAPI validation, and authenticated Compose smoke. |
| M2.3 dashboard and performance | This revision | Added tenant-scoped trends and registry, Chromium workflow coverage, and a protected performance check for live ingest and all four trend resolutions. |
| M2.3 dashboard and performance | [PR #35](https://github.com/utkarshmankad/iot-streaming-platform/pull/35) | Completed after merge. Verified live Chromium trends, tenant isolation, and all four resolutions under five simultaneous readers while 132 simulated sensor streams were ingesting. |
| M3.1 control APIs and durable command state | [PR #38](https://github.com/utkarshmankad/iot-streaming-platform/pull/38) | Completed after merge. Verified tenant-scoped pause and resume through Compose, duplicate handling, and terminal expiry with monotonic confirmation after valid late acknowledgments. |
| M3.2 control UI and liveness | [PR #40](https://github.com/utkarshmankad/iot-streaming-platform/pull/40) | Completed after merge. Verified distinct live, stale, paused and offline states, idempotent control retries, terminal offline expiry and the five-second command p95 target. Recorded the remaining physical local deployment verification and profiles in FU-03. |
| M3.3 observability and alarms | [PR #42](https://github.com/utkarshmankad/iot-streaming-platform/pull/42) | Completed after merge. Verified queue warning and critical thresholds, database and backup alarms, private operator access, and persistent firing, resolution, deduplication and watchdog gaps. The recurring backup signal producer remains part of M3.4. |
| M3.4 backup and restore tooling | [PR #45](https://github.com/utkarshmankad/iot-streaming-platform/pull/45) | Completed after merge. Verified timestamp recovery, fresh volumes, held and reconciled controls, tenant isolation, original-ID replay, and checksum and archive-gap rejection. Recorded physical device recovery reconciliation in FU-04. |
| FU-01 nightly mutation testing | [PR #47](https://github.com/utkarshmankad/iot-streaming-platform/pull/47) | Completed after merge. Added targeted PIT runs for four modules. Verified the Nightly jobs and reports by manual dispatch. Scheduled-run confirmation remains in M3.5. Added FU-05 for the backend database paths the first mutation run did not exercise. |
| M3.5 fault verification and pilot profile | This revision | Added CI checks for liveness transitions, aggregate repair, durable command acknowledgments and tenant isolation. Packaged the FT-01G–J pilot profile and instructions for the extended M4 drills. |
| M3.5 operational handoff | [PR #49](https://github.com/utkarshmankad/iot-streaming-platform/pull/49) | Merged the fault and pilot implementation after the required CI gate. Hosted smoke passed all eight scenarios with zero duplicates and no unexplained losses. [Fault, alarm and restore evidence](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/44820834063/artifacts/14673285577) is retained for 14 days. The extended pilot drills are part of M4. |
| M4.1 calibration runner | This revision | Added a reproducible isolated calibration with one-hour payload and resource sampling, short queue growth probes, and local storage projections. Recorded scheduled Nightly verification in FU-06 and finer ingest latency measurement in FU-07. |
| M4.1 one-hour calibration | [PR #51](https://github.com/utkarshmankad/iot-streaming-platform/pull/51) | Completed the one-hour laptop measurement and both queue probes after the implementation passed the required CI gate. Selected 10 one-hertz streams per type per tenant for the pilot. Measurements and storage projections remain in the local calibration report. |
| M4.2 outage test duration | This revision | Set the M4.2 fault workload to one continuous day of backlog and replay with live traffic. Kept the steady 24-hour window, separate saturation and isolated restore drills, and the seven-day production sizing assumption. |
| M4.2 steady-pilot fixes | This revision | The steady run committed 0.975 GB and reconciled both tenants. The late trend benchmark exceeded 500 ms and returned HTTP 503. Bound the raw trend scans and corrected stopped SQLite snapshot reconciliation. The remaining fault and restore drills keep M4.2 open. |
| M4.2 gateway storage alarms | This revision | Added warning and critical coverage for the spool filesystem after the bounded disk drill exhausted it while the alarm receiver's filesystem still had space. Recorded the diagnostic follow-up in FU-08. |
| M4.2 active outage time | This revision | Approved extending the current outage across laptop sleep to accumulate 24 active hours without restarting. Record the sleep gap and verify replay and reconciliation against the readings actually generated. |
| M4.3 passive laptop soak · 2026-11-25 | This revision | Replaced the 15-active-day soak with a background run capped at 72 elapsed hours. Added sleep and automatic resume, fixed-deadline expiry, and reporting based on achieved active time. (M4.3) |
| M4.2 Google Drive restore drill · 2026-11-27 | This revision | Approved using a private encrypted Google Drive copy for M4.2 while preserving the local archive alarm, integrity checks, isolated tenant restore and RPO evidence. (M4.2) |
| M4.2 pilot and fault drills complete · 2026-11-27 | [PR #62](https://github.com/utkarshmankad/iot-streaming-platform/pull/62) | Verified the steady pilot and performance retest, 24 active hours of gateway isolation, recovery and tenant reconciliation, quota and disk faults, sleep watchdog and isolated point-in-time recovery from the encrypted Drive download. The backup alarms fired and resolved, and all 921 recovered queue identities were confirmed. (M4.2) |
| FU-02 Gradle build reuse | [PR #64](https://github.com/utkarshmankad/iot-streaming-platform/pull/64) | Verified one Gradle download and one shared compilation on a cold Compose build. The warm build performed neither. Editing one service source file reused the download, and offline recreation started the cached images successfully. (FU-02) |
| FU-05 database ingestion mutation coverage | [PR #66](https://github.com/utkarshmankad/iot-streaming-platform/pull/66) | Verified the pinned TimescaleDB fixture exercises 76 ingestion and receipt-store mutations, up from three. The [Nightly run](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/45999752283) published the reports. (FU-05) |
| FU-06 scheduled Nightly trigger | [PR #68](https://github.com/utkarshmankad/iot-streaming-platform/pull/68) | Verified seven successful scheduled runs on protected main and the four-module [mutation report](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/45935810441/artifacts/15170577059). GitHub created the latest verified run at 09:13 IST for the configured 03:00 IST trigger. (FU-06) |
| FU-07 ingest latency buckets | [PR #70](https://github.com/utkarshmankad/iot-streaming-platform/pull/70) | Verified the 12 ingest histogram bounds against TimescaleDB integration and a 250 ms p95 estimate against a known Prometheus distribution. The existing three-second SLO alert and CI check still use the three-second count and total. (FU-07) |
| Simulator outbox SQLite diagnostics | This revision | Recorded FU-09 after reviewing the simulator's use of the same JDBC transaction cleanup sequence as the gateway. |
| FU-08 spool write diagnostics | [PR #72](https://github.com/utkarshmankad/iot-streaming-platform/pull/72) | Confirmed the original write error survives SQLite rollback and cleanup. On the isolated 16 MiB gateway mount, both tenants logged primary code 13 and cleanup code 1. Replayed and reconciled 210 readings with zero losses, drops or duplicate rows. (FU-08) |
| FU-09 simulator outbox diagnostics | [PR #74](https://github.com/utkarshmankad/iot-streaming-platform/pull/74) | On a full 16 MiB simulator outbox mount, logged primary SQLite code 13 and cleanup code 1. Preserved 36 pending readings and all 12 stream checkpoints. Resumed without a restart and reconciled 114 durable readings with zero losses or duplicates. Recorded 18 missed sampling slots separately. (FU-09) |
| FU-03 and FU-04 scope · 2026-11-28 | This revision | Approved local simulation of the field/cloud topology and surviving devices. Chose the encrypted private link over the internet for production and its Docker simulation for both follow-ups. |
| FU-03 private-link simulation | [PR #76](https://github.com/utkarshmankad/iot-streaming-platform/pull/76) | Verified native ARM64 Docker, mutually authenticated TLS, route allowlisting and mount preflight. Recreated the gateway during a simulated WAN cut and confirmed replay of 48 sampled durable identities across both tenants. (FU-03) |
| FU-04 surviving field recovery | [PR #78](https://github.com/utkarshmankad/iot-streaming-platform/pull/78) | Restored a verified cloud database backup while the simulated field stayed running. Confirmed the surviving pause at version 2, a held recovery floor of 3, and a fresh enable at version 4. A stale command had no effect and a delayed acknowledgment left the old command Expired. (FU-04) |
| M5 Rust migration · 2026-12-01 | This revision | Approved parallel development of the Rust cloud backend and ARM64 gateway on an integration branch during M4.3 and M4.4. Release validation and local cutover follow the completed Java baseline. (M5.1–M5.5) |
| M5.1.2 Rust Protobuf contracts · 2026-12-01 | [PR #87](https://github.com/utkarshmankad/iot-streaming-platform/pull/87) | Generated shared Rust wire types and verified explicit zero readings and pause commands. The browser OpenAPI contract remains shared. [Required CI](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/46598323108). |
| M5.1 Rust scaffolds and Java fixtures · 2026-12-01 | [PR #88](https://github.com/utkarshmankad/iot-streaming-platform/pull/88) | Verified native AMD64 and ARM64 Rust builds, readiness and image scans. Captured Java behavior and populated TimescaleDB and SQLite fixtures for both tenants. [Required CI and fixture evidence](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/46601261622). (M5.1.1, M5.1.3) |
| M5.2.1 Rust registry and ingestion · 2026-12-01 | [PR #91](https://github.com/utkarshmankad/iot-streaming-platform/pull/91) | Verified identical registry bytes and projections, tenant-scoped heartbeats, schema validation and replay across Java and Rust using the existing receipt ledger. [Required CI and parity evidence](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/46610147504). |
| M5.2.2 Rust browser and controls · 2026-12-01 | [PR #92](https://github.com/utkarshmankad/iot-streaming-platform/pull/92) | Verified sessions, four trend resolutions, shared command state and expiry, restore hold, and live pause and resume through the Java gateway and React dashboard on the original database schema. [Required CI and parity evidence](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/46648644109). |
