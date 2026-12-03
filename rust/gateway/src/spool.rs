use iot_contracts::telemetry::telemetry_receipt::Outcome;
use sqlx::{
    Connection, FromRow, Sqlite, SqliteConnection, Transaction,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous},
};
use std::{fs, io, path::Path, time::Duration};

const LIVE_WINDOW_MS: i64 = 5_000;

pub struct Spool {
    db: SqliteConnection,
    capacity: i64,
}

pub struct Reading {
    pub device: String,
    pub sensor: String,
    pub event: String,
    pub payload: Vec<u8>,
    pub fingerprint: Vec<u8>,
    pub received_ms: i64,
}

pub struct Admission {
    pub outcome: Outcome,
    pub reason: &'static str,
}

#[derive(FromRow)]
pub struct Queued {
    pub id: i64,
    pub device: String,
    pub sensor: String,
    pub payload: Vec<u8>,
    pub received_ms: i64,
    pub attempts: i32,
}

pub struct Delivery<'a> {
    pub id: i64,
    pub rejection: Option<&'a str>,
}

#[derive(Debug, Default, PartialEq, Eq, FromRow)]
pub struct Stats {
    pub events: i64,
    pub bytes: i64,
    pub accepted: i64,
    pub accepted_bytes: i64,
    pub duplicates: i64,
    pub delivered: i64,
    pub backpressure: i64,
    pub rejected: i64,
    pub oldest_ms: i64,
}

#[derive(FromRow)]
pub struct CommandAck {
    pub command: String,
    pub payload: Vec<u8>,
}

impl Spool {
    pub async fn open(path: &Path, capacity: i64) -> sqlx::Result<Self> {
        if capacity <= 0 {
            let error = io::Error::new(
                io::ErrorKind::InvalidInput,
                "spool capacity must be positive",
            );
            return Err(sqlx::Error::Configuration(Box::new(error)));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let mut db = SqliteConnection::connect_with(&options).await?;
        sqlx::raw_sql(include_str!("spool.sql"))
            .execute(&mut db)
            .await?;
        Ok(Self { db, capacity })
    }

    pub fn capacity(&self) -> i64 {
        self.capacity
    }

    pub async fn admit(
        &mut self,
        tenant: &str,
        readings: &[Reading],
    ) -> sqlx::Result<Vec<Admission>> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let used: Option<i64> = sqlx::query_scalar("SELECT bytes FROM spool_totals WHERE tenant=?")
            .bind(tenant)
            .fetch_optional(&mut *tx)
            .await?;
        let mut available = self.capacity - used.unwrap_or(0);
        let mut delta = Stats::default();
        let mut results = Vec::with_capacity(readings.len());
        for reading in readings {
            let existing: Option<Vec<u8>> = sqlx::query_scalar(
                "SELECT fingerprint FROM spool WHERE tenant=? AND sensor=? AND event=?",
            )
            .bind(tenant)
            .bind(&reading.sensor)
            .bind(&reading.event)
            .fetch_optional(&mut *tx)
            .await?;
            let size = reading.payload.len() as i64;
            let (outcome, reason) = match existing {
                Some(fingerprint) if fingerprint == reading.fingerprint => {
                    delta.duplicates += 1;
                    (Outcome::Duplicate, "")
                }
                Some(_) => {
                    delta.rejected += 1;
                    (Outcome::Rejected, "event-conflict")
                }
                None if size > available => {
                    delta.backpressure += 1;
                    (Outcome::Retryable, "spool-full")
                }
                None => {
                    sqlx::query(
                        "INSERT INTO spool (tenant,device,sensor,event,payload,fingerprint,received_ms)
                         VALUES (?,?,?,?,?,?,?)",
                    )
                    .bind(tenant)
                    .bind(&reading.device)
                    .bind(&reading.sensor)
                    .bind(&reading.event)
                    .bind(&reading.payload)
                    .bind(&reading.fingerprint)
                    .bind(reading.received_ms)
                    .execute(&mut *tx)
                    .await?;
                    available -= size;
                    delta.accepted += 1;
                    delta.accepted_bytes += size;
                    (Outcome::Accepted, "")
                }
            };
            results.push(Admission { outcome, reason });
        }
        delta.events = delta.accepted;
        delta.bytes = delta.accepted_bytes;
        add_totals(&mut tx, tenant, &delta).await?;
        if delta.rejected > 0 {
            record_rejection(&mut tx, tenant, "mqtt", "event-conflict", delta.rejected).await?;
        }
        tx.commit().await?;
        Ok(results)
    }

    pub async fn invalid(&mut self, tenant: &str, reason: &str) -> sqlx::Result<()> {
        let mut tx = self.db.begin().await?;
        add_totals(
            &mut tx,
            tenant,
            &Stats {
                rejected: 1,
                ..Stats::default()
            },
        )
        .await?;
        record_rejection(&mut tx, tenant, "mqtt", reason, 1).await?;
        tx.commit().await
    }

    pub async fn next(
        &mut self,
        tenant: &str,
        now: i64,
        limit: i64,
        prefer_replay: bool,
    ) -> sqlx::Result<Vec<Queued>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let threshold = now.saturating_sub(LIVE_WINDOW_MS);
        let mut live = self.live(tenant, threshold, (limit / 2).max(1), 0).await?;
        let live_count = live.len() as i64;
        let remaining = (limit - live_count).max(1);
        let mut replay: Vec<Queued> = sqlx::query_as(
            "SELECT id,device,sensor,payload,received_ms,attempts FROM spool
             WHERE tenant=? AND attempts=0 AND received_ms<?
             ORDER BY received_ms,id LIMIT ?",
        )
        .bind(tenant)
        .bind(threshold)
        .bind(remaining)
        .fetch_all(&mut self.db)
        .await?;
        let retry = sqlx::query_as(
            "SELECT id,device,sensor,payload,received_ms,attempts FROM spool
             WHERE tenant=? AND attempts>0 AND retry_ms<=?
             ORDER BY retry_ms,id LIMIT ?",
        )
        .bind(tenant)
        .bind(now)
        .bind(remaining)
        .fetch_all(&mut self.db)
        .await?;
        replay.extend(retry);
        replay.sort_unstable_by_key(|row| (row.received_ms, row.id));
        replay.truncate(remaining as usize);
        if limit == 1 && !live.is_empty() && !replay.is_empty() {
            return Ok(if prefer_replay { replay } else { live });
        }
        live.extend(replay);
        let fill = limit - live.len() as i64;
        if fill > 0 {
            live.extend(self.live(tenant, threshold, fill, live_count).await?);
        }
        Ok(live)
    }

    async fn live(
        &mut self,
        tenant: &str,
        threshold: i64,
        count: i64,
        offset: i64,
    ) -> sqlx::Result<Vec<Queued>> {
        sqlx::query_as(
            "SELECT id,device,sensor,payload,received_ms,attempts FROM spool
             WHERE tenant=? AND attempts=0 AND received_ms>=?
             ORDER BY received_ms,id LIMIT ? OFFSET ?",
        )
        .bind(tenant)
        .bind(threshold)
        .bind(count)
        .bind(offset)
        .fetch_all(&mut self.db)
        .await
    }

    pub async fn retry(&mut self, tenant: &str, events: &[Queued], now: i64) -> sqlx::Result<()> {
        let mut tx = self.db.begin().await?;
        for event in events {
            let delay = (1_000_i64 << event.attempts.clamp(0, 6)).min(60_000);
            let eligible = now.saturating_add(delay + event.id.rem_euclid(251));
            sqlx::query("UPDATE spool SET retry_ms=?,attempts=attempts+1 WHERE tenant=? AND id=?")
                .bind(eligible)
                .bind(tenant)
                .bind(event.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }

    pub async fn finish(&mut self, tenant: &str, deliveries: &[Delivery<'_>]) -> sqlx::Result<()> {
        let mut tx = self.db.begin().await?;
        let mut delta = Stats::default();
        for delivery in deliveries {
            let size: Option<i64> = sqlx::query_scalar(
                "DELETE FROM spool WHERE tenant=? AND id=? RETURNING length(payload)",
            )
            .bind(tenant)
            .bind(delivery.id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(size) = size {
                delta.events -= 1;
                delta.bytes -= size;
                if let Some(reason) = delivery.rejection {
                    delta.rejected += 1;
                    record_rejection(&mut tx, tenant, "backend", reason, 1).await?;
                } else {
                    delta.delivered += 1;
                }
            }
        }
        add_totals(&mut tx, tenant, &delta).await?;
        tx.commit().await
    }

    pub async fn stats(&mut self, tenant: &str) -> sqlx::Result<Stats> {
        let row = sqlx::query_as(
            "SELECT events,bytes,accepted,accepted_bytes,duplicates,delivered,backpressure,rejected,
                    coalesce((SELECT min(received_ms) FROM spool WHERE tenant=?),0) AS oldest_ms
             FROM spool_totals WHERE tenant=?",
        )
        .bind(tenant)
        .bind(tenant)
        .fetch_optional(&mut self.db)
        .await?;
        Ok(row.unwrap_or_default())
    }

    pub async fn queue_ack(
        &mut self,
        tenant: &str,
        command: &str,
        payload: &[u8],
    ) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO command_acks(tenant,command,payload)
             SELECT ?,?,? WHERE (SELECT count(*) FROM command_acks WHERE tenant=?) < 2048
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(command)
        .bind(payload)
        .bind(tenant)
        .execute(&mut self.db)
        .await?;
        Ok(())
    }

    pub async fn next_ack(&mut self, tenant: &str) -> sqlx::Result<Option<CommandAck>> {
        sqlx::query_as(
            "SELECT command,payload FROM command_acks WHERE tenant=? ORDER BY rowid LIMIT 1",
        )
        .bind(tenant)
        .fetch_optional(&mut self.db)
        .await
    }

    pub async fn finish_ack(&mut self, tenant: &str, command: &str) -> sqlx::Result<()> {
        sqlx::query("DELETE FROM command_acks WHERE tenant=? AND command=?")
            .bind(tenant)
            .bind(command)
            .execute(&mut self.db)
            .await?;
        Ok(())
    }
}

async fn add_totals(
    tx: &mut Transaction<'_, Sqlite>,
    tenant: &str,
    delta: &Stats,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO spool_totals (tenant,events,bytes,accepted,accepted_bytes,duplicates,delivered,backpressure,rejected)
         VALUES (?,?,?,?,?,?,?,?,?)
         ON CONFLICT (tenant) DO UPDATE SET events=events+excluded.events,
         bytes=bytes+excluded.bytes, accepted=accepted+excluded.accepted,
         accepted_bytes=accepted_bytes+excluded.accepted_bytes, duplicates=duplicates+excluded.duplicates,
         delivered=delivered+excluded.delivered, backpressure=backpressure+excluded.backpressure,
         rejected=rejected+excluded.rejected",
    )
    .bind(tenant)
    .bind(delta.events)
    .bind(delta.bytes)
    .bind(delta.accepted)
    .bind(delta.accepted_bytes)
    .bind(delta.duplicates)
    .bind(delta.delivered)
    .bind(delta.backpressure)
    .bind(delta.rejected)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn record_rejection(
    tx: &mut Transaction<'_, Sqlite>,
    tenant: &str,
    stage: &str,
    reason: &str,
    count: i64,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO rejection_totals (tenant,stage,reason,count) VALUES (?,?,?,?)
         ON CONFLICT (tenant,stage,reason) DO UPDATE SET count=count+excluded.count",
    )
    .bind(tenant)
    .bind(stage)
    .bind(reason)
    .bind(count)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const B: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    const NOW: i64 = 1_800_000_000_000;

    fn reading(event: &str, payload: &[u8], received_ms: i64) -> Reading {
        Reading {
            device: "device".to_owned(),
            sensor: "sensor".to_owned(),
            event: event.to_owned(),
            payload: payload.to_vec(),
            fingerprint: payload.to_vec(),
            received_ms,
        }
    }

    #[tokio::test]
    async fn admission_is_durable_and_scoped_to_each_tenant() -> sqlx::Result<()> {
        let dir = tempfile::tempdir().expect("temporary spool");
        let path = dir.path().join("gateway.sqlite");
        let mut spool = Spool::open(&path, 10).await?;
        let admissions = spool
            .admit(
                A,
                &[
                    reading("one", b"original", NOW),
                    reading("one", b"original", NOW),
                    reading("one", b"modified", NOW),
                    reading("two", b"second", NOW),
                ],
            )
            .await?;
        assert_eq!(
            admissions
                .iter()
                .map(|row| (row.outcome, row.reason))
                .collect::<Vec<_>>(),
            [
                (Outcome::Accepted, ""),
                (Outcome::Duplicate, ""),
                (Outcome::Rejected, "event-conflict"),
                (Outcome::Retryable, "spool-full")
            ]
        );
        assert_eq!(
            spool.admit(B, &[reading("one", b"modified", NOW)]).await?[0].outcome,
            Outcome::Accepted
        );
        spool.queue_ack(A, "command", b"pause").await?;
        spool.queue_ack(A, "command", b"duplicate").await?;
        spool.queue_ack(B, "command", b"resume").await?;
        spool.db.close().await?;

        let mut spool = Spool::open(&path, 10).await?;
        assert_eq!(
            spool.stats(A).await?,
            Stats {
                events: 1,
                bytes: 8,
                accepted: 1,
                accepted_bytes: 8,
                duplicates: 1,
                backpressure: 1,
                rejected: 1,
                oldest_ms: NOW,
                ..Stats::default()
            }
        );
        let id = spool.next(A, NOW, 1, false).await?[0].id;
        spool
            .finish(
                B,
                &[Delivery {
                    id,
                    rejection: None,
                }],
            )
            .await?;
        assert_eq!(spool.stats(B).await?.events, 1);
        spool
            .finish(
                A,
                &[Delivery {
                    id,
                    rejection: Some("retention-expired"),
                }],
            )
            .await?;
        let empty = spool.stats(A).await?;
        assert_eq!(
            (empty.events, empty.bytes, empty.rejected, empty.oldest_ms),
            (0, 0, 2, 0)
        );
        assert_eq!(spool.next_ack(A).await?.unwrap().payload, b"pause");
        spool.finish_ack(A, "command").await?;
        assert!(spool.next_ack(A).await?.is_none());
        assert_eq!(spool.next_ack(B).await?.unwrap().payload, b"resume");
        Ok(())
    }

    #[tokio::test]
    async fn selects_live_and_replay_records_and_preserves_retry_schedule() -> sqlx::Result<()> {
        let dir = tempfile::tempdir().expect("temporary spool");
        let path = dir.path().join("gateway.sqlite");
        let mut spool = Spool::open(&path, 1000).await?;
        spool
            .admit(
                A,
                &[
                    reading("one", b"old-a", NOW - 10000),
                    reading("two", b"old-b", NOW - 9000),
                    reading("three", b"live-a", NOW - 10),
                    reading("four", b"live-b", NOW - 9),
                ],
            )
            .await?;
        let mixed = spool.next(A, NOW, 2, false).await?;
        assert_eq!(
            mixed
                .iter()
                .map(|row| row.payload.as_slice())
                .collect::<Vec<_>>(),
            [b"live-a".as_slice(), b"old-a".as_slice()]
        );
        assert_eq!(spool.next(A, NOW, 1, false).await?[0].payload, b"live-a");
        assert_eq!(spool.next(A, NOW, 1, true).await?[0].payload, b"old-a");
        spool.retry(A, &mixed, NOW).await?;
        spool.db.close().await?;

        let mut spool = Spool::open(&path, 1000).await?;
        assert_eq!(spool.next(A, NOW, 250, false).await?.len(), 2);
        assert!(spool.next(B, NOW, 250, false).await?.is_empty());
        let ready = spool.next(A, NOW + 2_000, 250, false).await?;
        assert_eq!(ready.len(), 4);
        assert_eq!(ready.iter().filter(|row| row.attempts == 1).count(), 2);
        let deliveries = ready
            .iter()
            .map(|row| Delivery {
                id: row.id,
                rejection: None,
            })
            .collect::<Vec<_>>();
        spool.finish(A, &deliveries).await?;
        spool.finish(A, &deliveries).await?;
        assert_eq!(spool.stats(A).await?.delivered, 4);
        assert_eq!(spool.stats(A).await?.bytes, 0);
        Ok(())
    }

    #[tokio::test]
    async fn failed_write_preserves_the_primary_error_and_retries() -> sqlx::Result<()> {
        let dir = tempfile::tempdir().expect("temporary spool");
        let mut spool = Spool::open(&dir.path().join("gateway.sqlite"), 1000).await?;
        spool.admit(A, &[reading("saved", b"saved", NOW)]).await?;
        sqlx::query(
            "CREATE TRIGGER reject_write BEFORE INSERT ON spool WHEN length(NEW.payload)=6
             BEGIN SELECT RAISE(ROLLBACK, 'fixture rolled back spool write'); END",
        )
        .execute(&mut spool.db)
        .await?;
        let batch = [
            reading("first", b"first", NOW),
            reading("second", b"second", NOW),
        ];
        let error = spool.admit(A, &batch).await.err().expect("write failure");
        assert_eq!(
            error
                .as_database_error()
                .and_then(|db| db.code())
                .as_deref(),
            Some("1811")
        );
        assert_eq!(spool.stats(A).await?.accepted, 1);
        assert_eq!(spool.next(A, NOW, 250, false).await?.len(), 1);
        sqlx::query("DROP TRIGGER reject_write")
            .execute(&mut spool.db)
            .await?;
        assert!(
            spool
                .admit(A, &batch)
                .await?
                .iter()
                .all(|row| row.outcome == Outcome::Accepted)
        );
        assert_eq!(spool.stats(A).await?.accepted, 3);
        Ok(())
    }
}
