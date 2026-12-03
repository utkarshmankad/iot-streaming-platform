CREATE TABLE IF NOT EXISTS spool (
    id INTEGER PRIMARY KEY, tenant TEXT NOT NULL, device TEXT NOT NULL,
    sensor TEXT NOT NULL, event TEXT NOT NULL, payload BLOB NOT NULL,
    fingerprint BLOB NOT NULL, received_ms INTEGER NOT NULL,
    retry_ms INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0,
    UNIQUE (tenant, sensor, event)
);

CREATE TABLE IF NOT EXISTS command_acks (
    tenant TEXT NOT NULL, command TEXT NOT NULL, payload BLOB NOT NULL,
    PRIMARY KEY (tenant, command)
);

CREATE INDEX IF NOT EXISTS spool_received ON spool (tenant, received_ms);
CREATE INDEX IF NOT EXISTS spool_new ON spool (tenant, received_ms, id) WHERE attempts=0;
CREATE INDEX IF NOT EXISTS spool_retry ON spool (tenant, retry_ms, id) WHERE attempts>0;

CREATE TABLE IF NOT EXISTS spool_totals (
    tenant TEXT PRIMARY KEY, events INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0, accepted INTEGER NOT NULL DEFAULT 0,
    accepted_bytes INTEGER NOT NULL DEFAULT 0, duplicates INTEGER NOT NULL DEFAULT 0,
    delivered INTEGER NOT NULL DEFAULT 0, backpressure INTEGER NOT NULL DEFAULT 0,
    rejected INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS rejection_totals (
    tenant TEXT NOT NULL, stage TEXT NOT NULL, reason TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (tenant, stage, reason)
);
