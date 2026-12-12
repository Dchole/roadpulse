//! Periodic maintenance. Uses a Postgres advisory lock so that with several
//! processor instances only one runs the jobs at a time.

use redis::aio::ConnectionManager;
use rp_common::{drivers_key, BUSY_DRIVERS_7D};
use sqlx::PgPool;
use std::time::Duration;
use tracing::{info, warn};

const LOCK_KEY: i64 = 0x5244_5055_4c53; // "RDPULS"
/// Quiet roads' public figures are copied once a day, from this hour (UTC, which is Ghana time).
const QUIET_PUBLISH_HOUR: u32 = 3;

pub async fn run(pool: PgPool, valkey: ConnectionManager, every: Duration) {
    let mut tick = tokio::time::interval(every);
    let mut runs: u64 = 0;
    loop {
        tick.tick().await;
        let full = runs % 60 == 0; // hourly at the default 60 s interval
        runs += 1;
        if let Err(e) = run_once(&pool, valkey.clone(), full).await {
            warn!(error = %e, "jobs failed");
        }
    }
}

async fn run_once(pool: &PgPool, mut valkey: ConnectionManager, full: bool) -> anyhow::Result<()> {
    let mut con = pool.acquire().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(LOCK_KEY).fetch_one(&mut *con).await?;
    if !locked {
        return Ok(());
    }
    let t0 = std::time::Instant::now();
    let result: anyhow::Result<()> = async {
        let sections: i32 = sqlx::query_scalar("SELECT refresh_section_stats($1)").bind(full).fetch_one(&mut *con).await?;
        let found: i32 = sqlx::query_scalar("SELECT discover_roads()").fetch_one(&mut *con).await?;
        let (published, nightly) = publish(&mut con, &mut valkey).await?;
        if full {
            // Reputations of phones not seen for six months: forget them.
            sqlx::query("DELETE FROM device_trust WHERE updated_at < now() - INTERVAL '180 days'").execute(&mut *con).await?;
        }

        // Distinct contributors per day (HyperLogLog, no device list stored). Keys live 3 days.
        for back in 0..3 {
            let day = (chrono::Utc::now() - chrono::Duration::days(back)).date_naive();
            let devices: i64 = redis::cmd("PFCOUNT").arg(format!("devices:{}", day.format("%Y-%m-%d"))).query_async(&mut valkey).await?;
            if devices > 0 {
                sqlx::query(
                    "INSERT INTO daily_activity (day, devices) VALUES ($1, $2)
                     ON CONFLICT (day) DO UPDATE SET devices = EXCLUDED.devices",
                )
                .bind(day)
                .bind(devices as i32)
                .execute(&mut *con)
                .await?;
            }
        }

        // Drop sections with no live data left in the window.
        let cutoff = chrono::Utc::now().timestamp_millis() - crate::store::LIVE_WINDOW_MS;
        let stale: Vec<String> = redis::cmd("ZRANGEBYSCORE").arg("live:ts").arg("-inf").arg(cutoff).query_async(&mut valkey).await?;
        if !stale.is_empty() {
            let _: () = redis::pipe()
                .cmd("ZREM").arg("live:ts").arg(&stale).ignore()
                .cmd("ZREM").arg("live:geo").arg(&stale).ignore()
                .cmd("HDEL").arg("live:cur").arg(&stale).ignore()
                .query_async(&mut valkey)
                .await?;
        }
        info!(sections, discovered = found, published, nightly, stale_live = stale.len(), full, ms = t0.elapsed().as_millis() as u64, "jobs ran");
        Ok(())
    }
    .await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK_KEY).execute(&mut *con).await;
    result
}

/// Copies road stats to what the public sees (section_public): busy roads every run, quiet roads
/// only in the nightly run, so a quiet road's figures can't show when someone just drove it.
/// Returns how many sections were copied and whether this was the nightly run.
async fn publish(con: &mut sqlx::PgConnection, valkey: &mut ConnectionManager) -> anyhow::Result<(usize, bool)> {
    let now = chrono::Utc::now();
    let nightly: bool = sqlx::query_scalar(
        "SELECT now() >= date_trunc('day', now()) + make_interval(hours => $1)
            AND coalesce((SELECT last_run FROM job_state WHERE job = 'publish_quiet'), '-infinity')
                < date_trunc('day', now()) + make_interval(hours => $1)",
    )
    .bind(QUIET_PUBLISH_HOUR as i32)
    .fetch_one(&mut *con)
    .await?;

    // Changed since last copied. Outside the nightly run only roads that could be busy matter
    // (fewer trips than BUSY_DRIVERS_7D can't come from that many drivers); at night, also
    // every road that was busy, in case it has gone quiet.
    let pending: Vec<i64> = sqlx::query_scalar(
        "SELECT s.section_id FROM section_stats s LEFT JOIN section_public p USING (section_id)
         WHERE (p.section_id IS NULL OR s.updated_at > p.updated_at OR ($1 AND p.busy))
           AND ($1 OR s.trips_7d >= $2)",
    )
    .bind(nightly)
    .bind(BUSY_DRIVERS_7D as i32)
    .fetch_all(&mut *con)
    .await?;

    let days: Vec<String> = (0..7).map(|b| (now - chrono::Duration::days(b)).format("%Y-%m-%d").to_string()).collect();
    let mut busy = Vec::with_capacity(pending.len());
    for chunk in pending.chunks(2000) {
        let mut pipe = redis::pipe();
        for id in chunk {
            pipe.cmd("PFCOUNT").arg(days.iter().map(|d| drivers_key(d, *id)).collect::<Vec<_>>());
        }
        let counts: Vec<i64> = pipe.query_async(valkey).await?;
        busy.extend(counts.into_iter().map(|c| c >= BUSY_DRIVERS_7D));
    }

    let (ids, flags): (Vec<i64>, Vec<bool>) = pending.into_iter().zip(busy).filter(|(_, b)| nightly || *b).unzip();
    if !ids.is_empty() {
        sqlx::query("SELECT publish_sections($1, $2)").bind(&ids).bind(&flags).execute(&mut *con).await?;
    }
    if nightly {
        sqlx::query(
            "INSERT INTO job_state (job, last_run) VALUES ('publish_quiet', now())
             ON CONFLICT (job) DO UPDATE SET last_run = EXCLUDED.last_run",
        )
        .execute(&mut *con)
        .await?;
    }
    Ok((ids.len(), nightly))
}
