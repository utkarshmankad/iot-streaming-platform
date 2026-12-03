# Recover the final snapshot of an expired laptop soak

Use this runbook when the soak has reached its fixed deadline, the simulator and gateway have stopped, and the supervisor still reports `running` with `Compose/Docker query failed: exit 1`. For M4.3 on 3 December 2026, the underlying error was SQLite's `unable to open database file` on the stopped simulator's read-only volume. The database had no remaining WAL file. Opening the checkpointed database as immutable let the original supervisor finish the handoff without restarting generation.

## Confirm the cutoff and identify the queue state

The commands below use the M4.3 Colima project and the local supervisor checkout created for that run. Keep the existing environment file, supervisor lock, images, and named volumes together. The environment file contains credentials.

```sh
soak_root="$HOME/Codes/.iot-m43-soak"
docker --context colima ps -a \
    --filter label=com.docker.compose.project=iot-m43-soak \
    --format '{{.Names}} {{.Status}}'
python3 -B - "$soak_root" <<'PY'
from pathlib import Path
import json, sys, time
state = json.loads((Path(sys.argv[1]) / 'state.json').read_text())
assert state['project'] == 'iot-m43-soak'
assert time.time() >= state['deadline'], 'The 72-hour deadline has not passed'
print(state['deadline_utc'], state['phase'], state.get('last_error'))
PY
docker --context colima volume inspect --format '{{.Name}}' iot-m43-soak_simulator-outbox
docker --context colima run --rm --pull never --network none --read-only \
    --mount type=volume,source=iot-m43-soak_simulator-outbox,target=/queue,readonly \
    --entrypoint python iot-platform-alarm-receiver:m43-soak -c \
    'from pathlib import Path; print([(p.name,p.stat().st_size) for p in sorted(Path("/queue").glob("simulator.sqlite*"))])'
```

Confirm that both `simulator-1` and `gateway-1` are exited before reading the stopped files. A database in WAL mode can require a shared-memory index even for a `mode=ro` connection. A read-only mount prevents creating that index. Choose the recovery path based on the observed WAL file state. [SQLite read-only WAL databases](https://www.sqlite.org/wal.html#read_only_databases)

- **WAL absent or zero bytes.** Use `mode=ro&immutable=1` for a frozen, checkpointed database. SQLite can read the main file without creating a shared-memory index. [SQLite immutable URI option](https://www.sqlite.org/uri.html#uriimmutable)
- **Nonempty WAL.** Copy the stopped database and its `simulator.sqlite-wal` sidecar into a private writable directory. Keep the original volume read-only. Use `open_snapshot` in the existing reconciliation script to make a writable scratch copy and let SQLite build the shared-memory index there. Confirm the counters and pending identity set before using that copy as evidence. The one-off command below leaves finalization pending if it finds a nonempty WAL. [Snapshot and reconciliation procedure](pilot-faults.md#reconcile-a-drained-pilot)

For a nonempty WAL, capture both files from the stopped container under the same base name. Allow disk space for the copied database and WAL and a second scratch copy for verification.

```sh
queue_snapshot=$(mktemp -d "${TMPDIR:-/tmp}/iot-soak-queue.XXXXXXXX")
docker --context colima cp iot-m43-soak-simulator-1:/var/lib/iot/simulator.sqlite \
    "$queue_snapshot/simulator.sqlite"
docker --context colima cp iot-m43-soak-simulator-1:/var/lib/iot/simulator.sqlite-wal \
    "$queue_snapshot/simulator.sqlite-wal"
python3 -B - "$soak_root" "$queue_snapshot/simulator.sqlite" <<'PY'
import sys
from pathlib import Path
from runpy import run_path
opener = run_path(str(Path(sys.argv[1]) / 'repo/scripts/pilot-reconcile.py'))['open_snapshot']
with opener(Path(sys.argv[2])) as db:
    print(db.execute('SELECT tenant, generated, accepted, dropped, rejected, pending_events FROM stats').fetchall())
    print(db.execute('SELECT tenant, count(*) FROM pending GROUP BY tenant').fetchall())
PY
```

Keep both files together. Use the checked copy for the manual handoff and identity reconciliation when an outstanding WAL prevents using the one-off command. Leave the supervisor's completion state pending until the final database, queue, alarm, and trend evidence has been captured.

## Retry finalization for a checkpointed database

This command uses the supervisor from the pinned soak checkout. It changes the queue read in memory and enters the supervisor's normal lock and finalization path. Keep the stopped containers and the original volumes available for the evidence checks.

```sh
python3 -B - "$soak_root" <<'PY'
import json
import subprocess
import sys
import time
from pathlib import Path

root = Path(sys.argv[1]).resolve(strict=True)
state = json.loads((root / 'state.json').read_text())
assert state['project'] == 'iot-m43-soak' and time.time() >= state['deadline']
containers = [f"{state['project']}-{service}-1" for service in ('simulator', 'gateway')]
running = subprocess.check_output(
    ['docker', '--context', 'colima', 'inspect', '--format', '{{.State.Running}}', *containers], text=True
)
assert running.split() == ['false', 'false'], 'Keep both producer containers stopped'
source = root / 'repo' / 'scripts' / 'soak.py'
code = source.read_text()
original = "    db = sqlite3.connect(p.as_uri() + '?mode=ro', uri=True)"
replacement = """    wal = p.with_name(p.name + '-wal')
    if wal.exists() and wal.stat().st_size:
        raise RuntimeError('Nonempty SQLite WAL requires a writable snapshot copy')
    db = sqlite3.connect(p.as_uri() + '?mode=ro&immutable=1', uri=True)"""
assert code.count(original) == 1, 'Inspect the pinned supervisor read path before adapting this command'
sys.path.insert(0, str(source.parent))
exec(compile(code.replace(original, replacement), str(source), 'exec'),
     {'__name__': '__main__', '__file__': str(source)})
PY
```

Verify `phase=expired` in `state.json` and confirm `final/handoff.json`, `final/measurements.json`, `final/alarms.ndjson`, and `final/trends.csv` are present. A concurrent LaunchAgent tick can hold the lock. Recheck the state and retry once the existing tick exits if the command produced no handoff. Record the original deadline and the actual recovery time separately. A trend or alarm captured during recovery is a post-cutoff observation.

## Verify the M4.4 handoff

Read the pending simulator and gateway counts before deciding whether a drain is needed. If both queues are empty, reconcile directly while both containers stay stopped. For a pending queue, verify the stopped simulator's `IOT_SIM_STOP_AT_MS` still matches the expired deadline before any drain. Reuse the existing containers and volumes so the simulator can resend queued packets with generation disabled. Stop both containers again once the queues empty and compare the terminal identities with `telemetry.readings` and `telemetry.event_receipts`.

Retain the sealed snapshots and reconciliation evidence locally. Publish aggregate results with the report. [Pilot reconciliation](pilot-faults.md#reconcile-a-drained-pilot)
