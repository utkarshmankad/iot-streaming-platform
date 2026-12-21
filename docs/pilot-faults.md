# Pilot fault drills

For the short fault checks used by CI, see the [test and evidence guide](ci.md). For the encrypted field/cloud simulation and a cloud-only restore with a surviving device, use the [private-link runbook](private-link.md).

Run FT-01G through FT-01J against a fresh synthetic Compose project on the laptop. Use the pilot profile to get two tenants, 11 one-hertz streams per sensor type and tenant by default, and a durable simulator identity journal. It uses the same service images, rule thresholds and network paths as the local stack. Allow disk space for the journal and reconciliation exports in addition to the OPS-04 queue budget. Keep pilot data and evidence outside Git.

## Start and record a case

The pilot uses the disposable `iot-platform-ci` project so the existing `test` monitoring and recovery commands can inspect it. From the repository root, check `docker compose ls --all` and `docker volume ls --filter label=com.docker.compose.project=iot-platform-ci` for any previous test or pilot state. Start with fresh volumes and choose a unique evidence directory. The normal laptop deployment lives in `iot-platform-local`. For the steady pilot and FT-01G, use the M4.1 calibrated setting of 10 streams per type per tenant and seed `20260301`.

```sh
IOT_STACK_SIM_STREAMS_PER_TYPE=10 IOT_STACK_SIM_SEED=20260301 ./scripts/stack.sh pilot up
./scripts/stack.sh pilot status
```

Use `pilot up-built` to start from existing test images. To change the generated stream count or queue budget for a case, set `IOT_STACK_SIM_STREAMS_PER_TYPE`, `IOT_STACK_GATEWAY_MAX_BYTES_PER_TENANT` or `IOT_STACK_SIM_MAX_BYTES_PER_TENANT` before starting its fresh project. Read the dashboard at `http://127.0.0.1:18080` unless `IOT_HTTP_PORT` was set.

For each case, record the source revision, seed, per-tenant rate and payload size, queue budgets, fault start, first warning and critical notification, restoration and drain time in UTC. Capture each phase in a separate directory under `run-artifacts/<run-id>/fault-tests/<case-id>/`. Preserve a baseline before injection and a final sample after the queues drain. Use the two operator sessions to check trend data and command state and export the relevant sensor and bucket values. [Local deployment and observability](local-deployment.md)

```sh
run_id=pilot-01
case_id=FT-01G
phase=before
evidence="run-artifacts/$run_id/fault-tests/$case_id/$phase"
mkdir -p "$evidence"
date -u +%Y-%m-%dT%H:%M:%SZ >"$evidence/time.txt"
python3 scripts/observe.py test rules >"$evidence/rules.json"
python3 scripts/observe.py test alerts >"$evidence/alerts.json"
python3 scripts/observe.py test history >"$evidence/alarms.ndjson"
python3 scripts/observe.py test export "$run_id-$case_id-$phase"

pilot_compose() {
    IOT_STACK_IMAGE_TAG=test docker compose --env-file .env.test --profile test \
        --project-name iot-platform-ci -f compose.yaml -f compose.pilot-fault.yaml "$@"
}
pilot_compose logs --no-color --since 15m >"$evidence/compose.log"
```

The rules and metrics exports show queue depth and age, scrape status and alert timestamps. When a service is unreachable, record which evidence could be collected and retrieve the persisted alarm events after recovery.

## Outages and recovery

**FT-01G · WAN and gateway-to-backend partition.** With images cached, disconnect Internet access while keeping local Docker networking available. Confirm that both tenants still ingest data, show fresh trends and complete a pause/resume command. Restore Internet access. To isolate backend delivery while preserving MQTT, run the following against the pilot project:

```sh
gateway=$(pilot_compose ps -q gateway)
test -n "$gateway"
docker network disconnect iot-platform-ci_gateway-api "$gateway"
# After 24 active hours of generation, capture peak backlog, age and alerts before reconnecting.
docker network connect --alias gateway iot-platform-ci_gateway-api "$gateway"
```

Run this partition separately from the 24-hour steady measurement. Accumulate 24 hours with the calibrated sensor fleet generating readings and MQTT delivering them to the gateway. Capture the link cut and restoration in UTC. Sample queue depth, bytes, oldest age and available disk during active time. Size each tested queue from the measured 24-hour on-disk growth plus 30% margin and confirm that replay and the simulator journal also fit. At 120 one-hertz streams, 24 active hours is approximately 10.37 million readings or 0.975 GB of original payloads. Compare distinct counts and payload bytes by tenant with observations. After reconnect, keep live traffic running, measure commit and drain rates and elapsed drain time by tenant, and check that affected historical buckets repair. Reconcile accepted and committed events, record any gaps and check that backlog alerts resolve. [FT-01G architecture](../architecture.md#9-fault-injection-test-plan)

Keep the partition and Docker volumes in place during travel sleep. Record the actual sleep and wake timestamps from the Mac power log (`pmset -g log`) and check the gateway network membership and queue after wake. Reconnect after the full active window, with the sleep interval excluded. Record elapsed and active durations separately and compare the active time against the sample timeline and per-tenant generated counts. Investigate gaps outside the documented sleep interval before accepting the run. Preserve the original runner summary and attach the active-time assessment if its continuous-window check flags sleep.

**FT-01H · Tenant quota and storage limit.** Start a fresh profile with one stream per metric and tenant. Set a small gateway byte quota and a smaller simulator queue budget. Pause five tenant B streams using its operator account before disconnecting the gateway/backend network. Keep the sixth B stream enabled. At a measured payload size near 90 bytes, a 1,000,000-byte limit gives tenant A's six one-hertz streams enough time to reach 70% for five minutes before the queue is full. Adjust the quota against the measured rate. Record A's warning, critical and full events, its producer drop count if the outbox is exhausted, and B's remaining capacity and receipts. Repeat with a separately bounded scratch filesystem for gateway storage if available. Compare storage errors, spool survival and backpressure with the per-tenant quota case. Reconnect, confirm alarms resolve and reconcile intentional drops against the journal.

For the scratch-volume case, verify that the mount is disposable and exhausted before attributing the failure to storage. In the gateway's Compose logs, look for primary SQLite code `13` (`SQLITE_FULL`) and separately recorded cleanup codes. Confirm that the simulator retains retryable events for both tenants and that previously acknowledged spool rows survive. Remove the test filler before reconnecting and reconcile both tenants against the readings and receipt ledger after the queues drain.

Test the simulator's physical storage limit separately. Place its outbox on a bounded disposable mount, disconnect its broker link and let both tenants accumulate pending readings. Exhaust the mount and check the simulator logs for SQLite code `13` and any separate cleanup codes. Verify that previously persisted readings and checkpoints survived by comparing read-only SQLite snapshots from before and during the fault. Free space, verify generation resumes without a container restart, and reconnect MQTT. Pause generation, drain both queues, and take a SQLite online backup for reconciliation while the scratch mount is still attached. Compare both tenants against the readings and receipt ledger. Report failed sampling intervals separately from readings that had already been queued.

**FT-01I · Backup and archive failure.** Configure the `test` recovery tooling against an independently mounted encrypted pilot target. Recreate the pilot with `./scripts/stack.sh pilot up-built` and take a verified backup. Temporarily disconnect the pilot target or interrupt its archival and confirm that pending WAL triggers the critical `WalArchiveOverdue` alarm. To exercise an overdue backup during a shorter pilot, publish a timestamp 27 hours old with `python3 scripts/observe.py test backup-status --verified-epoch "$(( $(date -u +%s) - 97200 ))"` and label the simulated age in the evidence. Test checksum rejection on a disposable copy. Reconnect the target, take a fresh verified backup to clear the signal and restore to a new project. Validate tenant boundaries and the command hold, then resume replay. Record actual backend and queue RPO separately, time to reach a queryable dashboard and time until the replay backlog clears. [Backup and restore commands](recovery.md)

**FT-01I Google Drive option.** Use a separate synthetic test project and a private, Docker-accessible local staging directory. Keep the staging directory outside Google Drive sync. Configure the test profile there, take a verified backup, and retain every completed WAL segment required to reach the chosen recovery point. Interrupt local archival and verify firing and recovery of the overdue alarms on that test project. On a disposable copy, confirm that a checksum failure prevents restore.

Package the verified backup directory, its manifest and the required WAL with their original paths. Encrypt the bundle locally. Keep the decryption key separately and upload only the encrypted image to a restricted Drive folder. Download a fresh copy, compare its SHA-256 with the original encrypted image, and unpack into a new private staging directory. Configure the downloaded archive in a separate restore checkout or after the source backup checks finish. Verify the manifest, then restore to fresh volumes. Record Drive transfer time and availability separately from queryable restore time, replay time and RPO. The local WAL alarm tracks local archival. Recovery from the cloud copy requires internet access.

**FT-01J · Monitoring loss and sleep.** Stop the pilot alarm receiver or a monitored service and capture the last good scrape or watchdog delivery. Restore it and check firing and resolved history. Record the sleep and wake times during one laptop sleep interval and confirm the receiver reports the watchdog gap after evaluation resumes. Compare the recorded interval with the pilot timeline. The sleep during FT-01G can satisfy this check when the power log and watchdog evidence agree.

## Rust migration outage drill

For a repeat drill, use a dedicated checkout of the tested Rust migration revision and start after the Java soak stops. The drill creates a fresh Compose project, mounts a separate gateway spool, and configures the same private-link simulation with Rust on both sides. It uses 60 one-hertz streams per tenant and runs with cached images. Check free space for the two queues, TimescaleDB and WAL, the simulator identity journal, and the two reconciliation exports. Use the measured pilot growth and the existing 30% queue-storage margin when planning headroom. [Calibration and storage estimates](calibration.md)

Stage the images while online. The Java backend image still supplies the one-time registry migration job. The running backend and gateway use the two separately built Rust images.

```sh
run_id="$(date -u +%Y%m%d-%H%M%S)"
image_tag="m5-outage-$(git rev-parse --short=12 HEAD)"
evidence="$PWD/run-artifacts/m5-outage-$run_id"

stage_compose() {
    IOT_STACK_IMAGE_TAG="$image_tag" \
        IOT_STACK_DB_PASSWORD="$(openssl rand -hex 24)" \
        IOT_STACK_MQTT_HEALTH_PASSWORD="$(openssl rand -hex 24)" \
        docker compose -f compose.yaml --profile test "$@"
}

stage_compose build backend simulator frontend alarm-receiver
docker build --platform linux/arm64 --target rust-backend \
    -t "iot-platform-rust-backend:$image_tag" .
docker build --platform linux/arm64 --target rust-gateway \
    -t "iot-platform-rust-gateway:$image_tag" .
stage_compose pull timescaledb mosquitto prometheus alertmanager

python3 -B scripts/migration-outage.py start "$evidence" \
    --run-id "$run_id" --image-tag "$image_tag"
```

Check the running drill with `python3 -B scripts/migration-outage.py status "$evidence"`. If the runner exits, use `python3 -B scripts/migration-outage.py resume "$evidence"` from the same checkout and preserve its Docker project, images, and spool. The runner credits time from the durable simulator and gateway counters, records sampling gaps, and restarts the gateway halfway through the active window with the link still cut. Compare long gaps with the Mac's sleep and wake records. After 24 active hours it reconnects the link, records live replay, and stops generating once the queues are nearly drained so it can reconcile the complete identity sets.

For the duration-based runner above, verify at least 86,400 active seconds in `report.json` and `timeline.ndjson`. For the accelerated method accepted for M5.4.2, verify the measured queue has at least 5,184,000 readings per tenant, calculated as 60 one-hertz streams × 86,400 seconds. Record the actual active and elapsed time and the replay traffic settings. For either method, verify the spool survives a gateway restart, both tenants’ delivery alarms fire and resolve, replayed 15-minute trends match TimescaleDB, and both tenants reconcile with zero unexplained losses or duplicate rows. Keep the run evidence with the isolated storage state and keep credentials, identity exports, and private-link keys outside Git. The [storage and restore check](https://github.com/utkarshmankad/iot-streaming-platform/pull/102) and [short restart rehearsal](https://github.com/utkarshmankad/iot-streaming-platform/pull/106) cover the separate recovery checks.

### Accelerated Rust drill · Uneven MQTT publishing

**Situation.** The 4 December 2026 ARM64 volume drill offered 1,200 readings per second across two tenants. Its three-active-hour buffering window targeted 5,184,000 queued readings per tenant. The gateway had a CPU quota of 3.6 cores on a four-vCPU VM. The Mac had RAM available, and the gateway used about 2–3% of the four-core budget during the slowdown. Both tenants were generating about 600 readings per second, but their durable gateway admission rates diverged to about 12 and 600 per second. The simulator outbox grew while gateway rejections, storage backpressure and MQTT inbox overflows stayed at zero.

**Task.** Restore durable delivery for both tenants while the cloud link stays down. Preserve the original event IDs, the simulator outbox and the gateway spool. Judge progress by each tenant's queue growth toward its target. An aggregate readings-per-second figure can hide a stalled tenant.

**Action.** Compare counter changes for each tenant over several samples. Inspect the simulator's `iot_simulator_generated_events_total`, `iot_simulator_pending_events` and `iot_simulator_accepted_events_total` alongside the gateway's `iot_gateway_accepted_events_total`, `iot_gateway_backpressure_events_total` and `iot_gateway_mqtt_inbox_overflow_events_total`. Check CPU load and disk headroom at the same time. When generation continues and one publisher falls behind with no matching gateway errors, capture the checkpoint and reconnect the simulator's MQTT sessions by gracefully restarting only the isolated simulator.

Set `evidence` to the accelerated run's evidence directory and `docker_context` to its dedicated Docker engine. The commands require the run to be partitioned and confirm the uplink is still stopped after the restart.

```sh
(
    set -eu
    umask 077
    checkpoint="$evidence/status.json"
    test "$(jq -er .phase "$checkpoint")" = partitioned
    project="iot-m5-outage-$(jq -er .run_id "$checkpoint")"
    simulator="$project-simulator-1"
    uplink="$project-cloud-uplink-1"
    dc() { docker --context "$docker_context" "$@"; }

    test "$(dc inspect --format '{{.State.Status}}' "$uplink")" = exited
    test "$(dc inspect --format '{{index .Config.Labels "com.docker.compose.project"}}' "$simulator")" = "$project"
    stamp=$(date -u +%Y%m%dT%H%M%SZ)
    cp "$checkpoint" "$evidence/before-publisher-reconnect-$stamp.json"
    dc restart --timeout 30 "$simulator"
    test "$(dc inspect --format '{{.State.Status}}' "$uplink")" = exited
)
```

Check `timeline.ndjson` over several subsequent samples. Confirm both tenants are admitting new readings, there are zero drops, and the restart kept the queued data. Continued imbalance after a reconnect calls for investigating the publisher's MQTT session and in-flight sends.

**Result.** After the reconnect, gateway admission recovered to about 562 and 568 readings per second across the two tenants. Four consecutive samples recorded roughly 1,105–1,135 admissions per second combined. The run remained partitioned with zero drops through the observed recovery window. The session-level cause remained unconfirmed. Exact event reconciliation comes after replay. This run uses the 24-hour backlog volume as its acceptance target.

### Accelerated Rust drill · Throughput collapse at high offered load

**Situation.** On 4 December 2026 at 16:01:25 IST, the live dashboard showed 228 durable gateway admissions per second. That figure was an eight-sample rolling average. During subsequent 20-second samples, the combined rate fell to about 65 per second even while the two tenants' simulator streams generated about 1,965 readings per second. The slowdown continued across normally spaced checkpoints after a sampling gap. The outbox had about 1.5 million pending readings. Both gateway MQTT sessions reported connected, gateway storage backpressure and rejections stayed at zero, and the combined MQTT inbox overflow counter had reached about 75,800. Simulator drops stayed at zero. MQTT inbox overflows count frames requiring redelivery, while simulator drops count readings discarded at the source.

**Task.** Restore sustained, balanced admission for both tenants without cutting short the simulated outage or losing queued event identities. Keep the same isolated Docker project, simulator outbox, gateway spool, and 3.6-core gateway limit.

**Action.** Capture the last checkpoint, per-tenant simulator and gateway metrics, and the cloud uplink's stopped state before changing the running case. Gracefully reconnect the simulator using the restart procedure above. For this incident, switch only the synthetic simulator to a paced image. Use a 900 ms sampling interval at 600 streams per tenant, a token bucket capped at 680 MQTT publishes per second per tenant, and a burst allowance of 32. Keep the batched receipt commits and SQLite `synchronous=FULL`. Confirm the same mounted outbox and the stopped uplink after recreating the simulator. Monitor the per-tenant admission rate, outbox slope, and change in overflow counters over consecutive samples.

The local accelerated runner also checks for a sustained publisher stall. After at least 60 seconds of continuous samples, it records a recovery and restarts only the simulator if a tenant's durable admission is below 200 readings per second while generation continues at or above 300 per second and the pending queue is growing above 10,000 readings. A sampling gap resets the observation window, and the guard waits at least 120 seconds between recovery attempts. The local test controller holds these settings. Retain the checkpoint before each recovery and compare both tenants after it. The combined target can be reached while one tenant is still short. Start replay when each tenant has at least 5,184,000 queued readings or when the active-time cap is reached, and record which condition ended buffering.

**Result.** The manual reconnect restored individual sample intervals of roughly 1,280–1,370 durable admissions per second. The paced run still needed seven automatic publisher recoveries, all triggered by tenant A. It then met the separate volume target for both tenants at 18:27 IST after 2 h 46 min of active buffering. Tenant A held 5,187,538 readings and tenant B held 5,755,031, for 10,942,569 queued readings with zero recorded simulator drops. Both delivery alarms fired, and the cloud link reopened for replay. The exact session-level cause remained unconfirmed. The full replay and reconciliation result appears in the diagnosis below.

### Accelerated Rust drill · Sleep gaps, admission dips, and replay tuning

**Situation.** On 4 December 2026 the accelerated run buffered 10,942,569 readings after 2 h 46 min of credited active outage time across 4 h 35 min of wall time. Both tenants met the per-tenant target and the gateway restarted during isolation with its spool intact. The admission chart showed brief valleys affecting both tenants and a separate recurring slowdown affecting tenant A while the Mac was awake. Replay began at 18:27 IST.

**Task.** Attribute the dips to the correct stage of the pipeline, measure replay across awake and sleep periods, and verify all generated identities once the gateway and simulator queues are empty. Preserve data and avoid changing durability settings during diagnosis.

**Action.** Join the simulator, gateway, backend, and controller checkpoints to the Mac sleep log using timestamps. Keep the event exports and raw Mac log in the private run folder. For a 20-second sampling cadence, flag intervals over 40 seconds and check the actual sleep overlap. Report observed rates from contiguous awake samples and wall throughput over the full interval. A gap breaks the chart line because the interval contains unobserved time.

```sh
pmset -g log |
    awk '$4 ~ /^(Sleep|Wake|DarkWake)$/ && /Entering Sleep state|Wake from/' > "$evidence/power-transitions.log"
```

| Signal | Finding in this run | Recovery or next check |
| --- | --- | --- |
| Both tenants slow across a long checkpoint gap | All 21 long buffering gaps and all 44 long replay and drain gaps in the reviewed timeline overlapped Mac sleep. A replay gap from 22:14 to 22:36 IST contained about 21 min 39 sec of recorded sleep. The laptop also entered maintenance sleep between short DarkWake intervals on battery. | Check the phase, confirm the same Docker project and volumes, and let the runner sample again after wake. Verify the intended isolation or replay link state. When uninterrupted wall time is required, keep the laptop on AC, confirm charging and the active keep-awake assertion, and verify a fresh checkpoint after wake. The runner's `caffeinate -s` assertion applies on AC power. |
| A tenant's admissions dip while generation continues and outbox grows | Seven bounded publisher recoveries during buffering affected tenant A. Across individual recovery windows, tenant A's median was about 24–237 readings/sec before a reconnect and 537–658 afterward. By the 16:02 diagnosis, the gateway had counted about 75,800 MQTT inbox overflows while storage backpressure and gateway rejections were zero. The exact MQTT session trigger remains unconfirmed. | Inspect per-tenant generated, durable accepted, and pending deltas. Keep the publish pace below the observed stable rate. Capture per-session MQTT in-flight counts, publish errors, and application receipt age before a targeted simulator reconnect. Keep the cloud link and durable spool as they are for the current phase. |
| Uplink is open and delivery is slow even when awake | The local batched SQLite confirmation change coincided with an awake replay median drop from 2,506 to 1,018 readings/sec in the comparison windows. Sampled awake gateway CPU peaked at 17.5% of four cores, below its 90% limit. A fixture using the same bundled SQLite 3.54.1 and spool schema reproduced the slow plan. `DELETE ... WHERE tenant=? AND id IN (...) RETURNING ...` used `spool_received (tenant=?)`, while the prior single-ID statement used the integer primary key. | Check `EXPLAIN QUERY PLAN` with the production batch size, indexes, and statistics on disposable data before deploying a spool query change. Require row-ID lookups and compare matched awake backlog windows. A `NOT INDEXED` batch forced row-ID lookups and beat both existing variants in the fixture. It needs a representative replay and reconciliation before adoption. Prefer reverting a confirmation tune if a matched run regresses. Preserve `synchronous=FULL`. |
| Sender recovery repeats without a sustained rate gain | The replay sender guard restarted the simulator 23 times. Twenty restarts came at roughly 127–128-second intervals, aligned with the cooldown. In those awake windows, median gateway delivery was about 1,036 readings/sec before and 1,040 after. | Require a meaningful sustained gain from a reconnect before repeating it. If the next window shows little change, stop cycling the sender and profile gateway SQLite, durable receipt handling, and backend commit latency. Treat the cooldown as a limit on restart frequency and verify the durable queue counters independently. |
| Gateway queue is almost empty while simulator receipts are still pending | The runner entered its final drain threshold at 23:24 IST with only 266 gateway rows and about 155,000 pending simulator readings. Gateway delivery counters can exceed the distinct backend total because an event can be admitted again after an application receipt is lost and the first copy has left the spool. | Keep generation paused and the simulator, broker, and gateway running. Check both tenants' simulator and gateway queues reach zero. Use the stopped simulator journal and the backend readings and receipt ledger for exact reconciliation. |

**Result.** Both queues reached zero at 23:45 IST. Replay and final drain took 5 h 18 min of wall time, including 2 h 41 min of sleep recorded in the power log. Both delivery alarms resolved, and the replayed 15-minute trend buckets matched raw TimescaleDB counts, minima, maxima, and means. The simulator journal, TimescaleDB readings, and receipt ledger matched all 13,687,850 generated readings. Tenant A had 6,844,101 and tenant B had 6,843,749. Reconciliation found zero unexplained losses and zero duplicate rows, with zero simulator drops or rejections. The owner accepted this run as the M5.4.2 outage simulation on 11 December 2026. New generation was paused during accelerated replay. The run measured a day’s backlog volume in 2 h 46 min of active buffering.

### CI benchmark · Replay count assertion

**Situation.** The Java/Java runtime benchmark on 11 December 2026 returned HTTP 504 during the simulated partition and failed the aggregate backlog assertion after recovery. The old test required the database row count to increase by at least the sampled queue depth. An event can already have committed when its acknowledgment is lost. Its next delivery is an idempotent retry, which empties the queue without creating another row. Gateway metrics also use cached snapshots that can lag durable SQLite. The original failure artifact lacks event identities, so the precise explanation of that historical failure remains unconfirmed. [Failing CI run](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/48827136060).

**Task.** Verify exact replay integrity with previously committed events and distinguish missing readings, missing receipts, duplicate rows and new gateway rejections.

**Action.** The benchmark now captures all queued tenant, sensor and event identities through the SQLite Online Backup API while the link is cut and the simulator is stopped. It verifies the empty durable spool after replay, compares the captured keys with both TimescaleDB readings and receipts, and counts already-committed identities separately from new receipts. Drain timing includes confirmation of the empty SQLite spool. The lost-upload-response fixture uses the same checker after a deliberately withheld acknowledgment and a Java/Rust gateway switch.

**Result.** The corrected main-branch CI reconciled 3,672 Java/Java, 3,623 Rust-backend and 3,661 Rust-gateway queued readings, with zero missing receipts, missing readings, duplicate committed rows or new gateway rejections. The dropped-response fixture reconciled all 30 already-committed identities in each direction of the Java/Rust handoff, with zero missing IDs and duplicate rows. [Replay fix PR #130](https://github.com/utkarshmankad/iot-streaming-platform/pull/130) · [Passing main CI and artifacts](https://github.com/utkarshmankad/iot-streaming-platform/actions/runs/50739171142).

## Reconcile a drained pilot

After measuring recovery under live load, pause new readings and leave the simulator running to receive durable receipts. Check both tenants' `iot_simulator_pending_events` and `iot_gateway_spool_events` counters until they reach zero and retain the metrics that show both queues drained. Stop the simulator and gateway, then copy the closed simulator database and export the two PostgreSQL identity sets in order. Run these commands while still in the pilot project and keep the evidence with its case.

```sh
pilot_compose exec -T simulator touch /var/lib/iot/fault-silence
# Wait for both queues to reach zero before stopping either container.
pilot_compose stop -t 30 simulator gateway
pilot_compose cp simulator:/var/lib/iot/simulator.sqlite "$evidence/simulator.sqlite"
pilot_compose exec -T timescaledb psql -XqAt -U iot -d iot -v ON_ERROR_STOP=1 \
    -c 'COPY (SELECT tenant_id,sensor_id,event_id,(extract(epoch FROM observed_at)*1000)::bigint FROM telemetry.readings ORDER BY tenant_id,sensor_id,event_id) TO STDOUT WITH CSV' \
    >"$evidence/readings.csv"
pilot_compose exec -T timescaledb psql -XqAt -U iot -d iot -v ON_ERROR_STOP=1 \
    -c 'COPY (SELECT tenant_id,sensor_id,event_id FROM telemetry.event_receipts ORDER BY tenant_id,sensor_id,event_id) TO STDOUT WITH CSV' \
    >"$evidence/receipts.csv"
python3 scripts/pilot-reconcile.py "$evidence/simulator.sqlite" \
    "$evidence/readings.csv" "$evidence/receipts.csv" >"$evidence/reconciliation.json"
```

The comparison streams identities in order and fails on any difference in identity, observation time, receipt ledger or simulator outcomes. If the stopped simulator still has a `simulator.sqlite-wal` file, copy it next to the database before running the comparison. Reconcile only the stopped snapshot and keep it and its copied WAL fixed while the command runs. A nonempty WAL requires temporary writable space for a copy of the database and WAL. The original evidence remains read-only. Record expected producer drops and rejections by tenant, with their injection interval and expected reason. Keep evidence before using `./scripts/stack.sh pilot down`. Only reset verified disposable volumes when the evidence has been captured and reviewed.
