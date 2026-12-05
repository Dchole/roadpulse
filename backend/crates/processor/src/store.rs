//! Writes processing results: observations and discovered fragments to Postgres,
//! live section state to Valkey, and live updates to NATS for the websockets.

use crate::index::SectionIndex;
use crate::trip::Outputs;
use anyhow::Result;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use redis::aio::ConnectionManager;
use rp_common::{LiveUpdate, SUBJECT_LIVE};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Live speeds average every trip over this window.
pub const LIVE_WINDOW_MS: i64 = 15 * 60 * 1000;

/// Adds one trip's speed to a section's live window and returns the new average.
/// Keys: live:s:<id> (zset of "trip:kmh" scored by time), live:cur (hash id -> "kmh,n,ts"),
/// live:ts (zset id -> time), live:geo (geo set of section midpoints).
const LIVE_LUA: &str = r#"
local now = tonumber(ARGV[1])
local win = tonumber(ARGV[2])
redis.call('ZADD', KEYS[1], now, ARGV[3])
redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now - win)
redis.call('PEXPIRE', KEYS[1], win + 60000)
local m = redis.call('ZRANGE', KEYS[1], 0, -1)
local sum, n = 0, 0
for _, v in ipairs(m) do
  local sp = tonumber(string.match(v, ':([%d%.]+)$'))
  if sp then sum = sum + sp; n = n + 1 end
end
if n == 0 then return {'0', 0} end
local avg = sum / n
redis.call('HSET', 'live:cur', ARGV[4], string.format('%.1f,%d,%d', avg, n, math.floor(now / 1000)))
redis.call('ZADD', 'live:ts', now, ARGV[4])
redis.call('GEOADD', 'live:geo', ARGV[5], ARGV[6], ARGV[4])
return {string.format('%.1f', avg), n}
"#;

pub struct Store {
    pub pool: PgPool,
    pub valkey: ConnectionManager,
    pub nats: async_nats::Client,
    pub index: Arc<SectionIndex>,
    script: redis::Script,
    activity: Mutex<HashMap<NaiveDate, (i32, f64)>>,
}

fn ts(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms).single().unwrap_or_else(Utc::now)
}

impl Store {
    pub fn new(pool: PgPool, valkey: ConnectionManager, nats: async_nats::Client, index: Arc<SectionIndex>) -> Self {
        Self { pool, valkey, nats, index, script: redis::Script::new(LIVE_LUA), activity: Mutex::new(HashMap::new()) }
    }

    pub async fn write(&self, device_key: i64, trip_key: i64, new_trip: bool, day_ms: i64, out: &Outputs) -> Result<()> {
        if out.obs.is_empty() && out.fragments.is_empty() && out.metres == 0.0 && !new_trip {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;

        if !out.obs.is_empty() {
            let times: Vec<DateTime<Utc>> = out.obs.iter().map(|o| ts(o.t_ms)).collect();
            let ids: Vec<i64> = out.obs.iter().map(|o| o.section_id).collect();
            let speeds: Vec<f32> = out.obs.iter().map(|o| o.speed_kmh).collect();
            let rough: Vec<Option<f32>> = out.obs.iter().map(|o| o.roughness).collect();
            let stopped: Vec<f32> = out.obs.iter().map(|o| o.stopped_s).collect();
            sqlx::query(
                "INSERT INTO section_obs (time, section_id, trip_key, speed_kmh, roughness, stopped_s, vehicle)
                 SELECT t, s, $3, v, r, st, $7 FROM UNNEST($1::timestamptz[], $2::bigint[], $4::real[], $5::real[], $6::real[]) AS u(t, s, v, r, st)",
            )
            .bind(&times)
            .bind(&ids)
            .bind(trip_key)
            .bind(&speeds)
            .bind(&rough)
            .bind(&stopped)
            .bind(out.vehicle)
            .execute(&mut *tx)
            .await?;

            // Make new sections visible on the map right away; full stats follow in the next job run.
            let mut latest: HashMap<i64, (DateTime<Utc>, f32)> = HashMap::new();
            for o in &out.obs {
                let e = latest.entry(o.section_id).or_insert((ts(o.t_ms), o.speed_kmh));
                if ts(o.t_ms) > e.0 {
                    *e = (ts(o.t_ms), o.speed_kmh);
                }
            }
            // Sorted so concurrent workers lock rows in the same order (no deadlocks).
            let mut latest: Vec<_> = latest.into_iter().collect();
            latest.sort_unstable_by_key(|(id, _)| *id);
            let (sids, rest): (Vec<i64>, Vec<(DateTime<Utc>, f32)>) = latest.into_iter().unzip();
            let (seen, sp): (Vec<DateTime<Utc>>, Vec<f32>) = rest.into_iter().unzip();
            sqlx::query(
                "INSERT INTO section_stats (section_id, typical_kmh, freeflow_kmh, last_seen, trips_24h, trips_7d, trips_30d, touched_at)
                 SELECT s, v, v, t, 1, 1, 1, now() FROM UNNEST($1::bigint[], $2::real[], $3::timestamptz[]) AS u(s, v, t)
                 ON CONFLICT (section_id) DO UPDATE SET
                    last_seen = greatest(section_stats.last_seen, EXCLUDED.last_seen),
                    touched_at = now()",
            )
            .bind(&sids)
            .bind(&sp)
            .bind(&seen)
            .execute(&mut *tx)
            .await?;
        }

        for f in &out.fragments {
            let wkt = format!(
                "LINESTRING({})",
                f.coords.iter().map(|(x, y)| format!("{x:.7} {y:.7}")).collect::<Vec<_>>().join(",")
            );
            sqlx::query(
                "INSERT INTO offroad_fragments (trip_key, device_key, observed_at, avg_kmh, roughness, length_m, geom, vehicle)
                 VALUES ($1, $2, $3, $4, $5, $6, ST_GeomFromText($7, 4326), $8)",
            )
            .bind(trip_key)
            .bind(device_key)
            .bind(ts(f.t_ms))
            .bind(f.avg_kmh)
            .bind(f.roughness)
            .bind(f.length_m as f32)
            .bind(wkt)
            .bind(out.vehicle)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        // National counters: one hot row per day, so add up in memory and flush every few seconds.
        {
            let mut a = self.activity.lock().unwrap();
            let e = a.entry(ts(day_ms).date_naive()).or_default();
            e.0 += new_trip as i32;
            e.1 += out.metres / 1000.0;
        }

        let mut con = self.valkey.clone();
        if new_trip {
            let day = ts(day_ms).format("%Y-%m-%d").to_string();
            let key = format!("devices:{day}");
            let _: () = redis::pipe()
                .cmd("PFADD").arg(&key).arg(device_key).ignore()
                .cmd("EXPIRE").arg(&key).arg(3 * 86400).ignore()
                .query_async(&mut con)
                .await?;
        }

        // Live state, only for recent data (not backfills).
        let now = Utc::now().timestamp_millis();
        let mut updates = Vec::new();
        for o in out.obs.iter().filter(|o| o.t_ms > now - LIVE_WINDOW_MS) {
            let Some((lon, lat)) = self.index_midpoint(o.section_id) else { continue };
            let (kmh, n): (String, u32) = self
                .script
                .key(format!("live:s:{}", o.section_id))
                .arg(o.t_ms)
                .arg(LIVE_WINDOW_MS)
                .arg(format!("{trip_key}:{:.1}", o.speed_kmh))
                .arg(o.section_id)
                .arg(lon)
                .arg(lat)
                .invoke_async(&mut con)
                .await?;
            updates.push(LiveUpdate {
                id: o.section_id,
                kmh: kmh.parse().unwrap_or(o.speed_kmh),
                n,
                lon: lon as f32,
                lat: lat as f32,
                ts: o.t_ms / 1000,
            });
        }
        if !updates.is_empty() {
            self.nats.publish(SUBJECT_LIVE, serde_json::to_vec(&updates)?.into()).await?;
        }
        Ok(())
    }

    /// Write accumulated trip / distance counters to daily_activity.
    pub async fn flush_activity(&self) -> Result<()> {
        let pending: Vec<(NaiveDate, (i32, f64))> = self.activity.lock().unwrap().drain().collect();
        for (day, (trips, km)) in pending {
            sqlx::query(
                "INSERT INTO daily_activity (day, trips, km_driven) VALUES ($1, $2, $3)
                 ON CONFLICT (day) DO UPDATE SET trips = daily_activity.trips + EXCLUDED.trips,
                                                 km_driven = daily_activity.km_driven + EXCLUDED.km_driven",
            )
            .bind(day)
            .bind(trips)
            .bind(km as f32)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    fn index_midpoint(&self, section_id: i64) -> Option<(f64, f64)> {
        let way = section_id / 1000;
        self.index
            .sections_of(way)
            .iter()
            .find(|s| s.id == section_id)
            .map(SectionIndex::midpoint)
    }
}
