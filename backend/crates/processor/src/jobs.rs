//! Periodic maintenance. Uses a Postgres advisory lock so that with several
//! processor instances only one runs the jobs at a time.

use redis::aio::ConnectionManager;
use sqlx::PgPool;
use std::time::Duration;
use tracing::{info, warn};

const LOCK_KEY: i64 = 0x5244_5055_4c53; // "RDPULS"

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
        info!(sections, discovered = found, stale_live = stale.len(), full, ms = t0.elapsed().as_millis() as u64, "jobs ran");
        Ok(())
    }
    .await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK_KEY).execute(&mut *con).await;
    result
}
