//! Writes processing results: observations and discovered fragments to Postgres,
//! live section state to Valkey, and live updates to NATS for the websockets.

use crate::index::SectionIndex;
use crate::reputation::{Standing, TripEvidence, Trust};
use crate::trip::Outputs;
use anyhow::Result;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use redis::aio::ConnectionManager;
use rp_common::{drivers_key, LiveUpdate, DRIVERS_KEY_DAYS, MIN_LIVE_DRIVERS, SUBJECT_LIVE};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Live speeds cover the trips of this window.
pub const LIVE_WINDOW_MS: i64 = 15 * 60 * 1000;

/// Adds one trip's speed to a section's live window and recomputes the section's live speed.
///
/// Keys: live:s:<id> (zset of "trip:kmh:vehicle:weight" scored by time), live:cur (hash
/// id -> "kmh,n,ts,moto_kmh,moto_n,drivers"), live:ts (zset id -> time), live:geo (section midpoints).
/// `drivers` is how many different trips (any vehicle) are in the window: the API shows a live
/// speed only from MIN_LIVE_DRIVERS of them.
///
/// Each trip counts once (its latest reading). The live speed is the median over the trips of
/// cars, tricycles and trucks, weighted by each phone's reputation, and n is how many there
/// were; motorbikes filter through jams, so they neither hide a jam nor confirm one, and set
/// the live speed only where no other vehicle has been. Motorbikes get their own median for
/// motorbike routing. Phones that haven't earned trust yet count together as one trip until
/// their weights add up to 1, so a couple of new phones can't confirm a jam by themselves
/// (n >= 2 is what confirms slow traffic). Returns the live speed, n, the median and count
/// of the *other* car-like trips (to see whether this trip went through a jam), and drivers.
const LIVE_LUA: &str = r#"
local now = tonumber(ARGV[1])
local win = tonumber(ARGV[2])
redis.call('ZADD', KEYS[1], now, ARGV[3])
redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now - win)
redis.call('PEXPIRE', KEYS[1], win + 60000)
local m = redis.call('ZRANGE', KEYS[1], 0, -1)
local latest, order = {}, {}
for _, v in ipairs(m) do
  local trip, sp, veh, w = string.match(v, '^([^:]+):([%d%.]+):?(%d*):?([%d%.]*)$')
  if trip then
    if not latest[trip] then table.insert(order, trip) end
    latest[trip] = {tonumber(sp), tonumber(veh) or 0, tonumber(w) or 1}
  end
end
-- Weighted median of {speed, weight} pairs, and the total weight.
local function wmedian(t)
  local n = #t
  if n == 0 then return nil, 0 end
  table.sort(t, function(a, b) return a[1] < b[1] end)
  local total = 0
  for _, p in ipairs(t) do total = total + p[2] end
  local acc = 0
  for i, p in ipairs(t) do
    acc = acc + p[2]
    if math.abs(acc - total / 2) < 1e-6 and i < n then return (p[1] + t[i + 1][1]) / 2, total end
    if acc > total / 2 then return p[1], total end
  end
  return t[n][1], total
end
local function median(t)
  local n = #t
  if n == 0 then return nil end
  table.sort(t)
  if n % 2 == 1 then return t[(n + 1) / 2] end
  return (t[n / 2] + t[n / 2 + 1]) / 2
end
local all, car, moto, others = {}, {}, {}, {}
for _, trip in ipairs(order) do
  local r = latest[trip]
  table.insert(all, r[1])
  if r[2] == 2 then
    table.insert(moto, {r[1], r[3]})
  else
    table.insert(car, {r[1], r[3]})
    if trip ~= ARGV[7] then table.insert(others, r[1]) end
  end
end
local nmoto, nothers = #moto, #others
if #all == 0 then return {'0', 0, '0', 0, 0} end
local function confirmed(n, w) if w < 0.999 then return math.min(n, 1) end return n end
local kmh, n, w
if #car > 0 then kmh, w = wmedian(car); n = confirmed(#car, w) else kmh, w = wmedian(moto); n = confirmed(nmoto, w) end
local mk, mw = wmedian(moto)
mk = mk or 0
nmoto = confirmed(nmoto, mw)
local om = median(others) or 0
redis.call('HSET', 'live:cur', ARGV[4], string.format('%.1f,%d,%d,%.1f,%d,%d', kmh, n, math.floor(now / 1000), mk, nmoto, #all))
redis.call('ZADD', 'live:ts', now, ARGV[4])
redis.call('GEOADD', 'live:geo', ARGV[5], ARGV[6], ARGV[4])
return {string.format('%.1f', kmh), n, string.format('%.1f', om), nothers, #all}
"#;

/// Cars crawling slower than this (by other trips' live speeds) count as a jam...
const JAM_KMH: f32 = 15.0;

/// ...and going through it this much faster is what motorbikes filtering through traffic do.
fn filtering_through(own: f32, cars: f32) -> bool {
    own > (2.0 * cars).max(cars + 10.0)
}

/// What one write learned about the trip's vehicle from the traffic around it.
#[derive(Debug, Default, Clone, Copy)]
pub struct JamEvidence {
    pub congested: u32,
    pub filtering: u32,
}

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

    /// `standing`: the phone's reputation. Readings of an ignored phone are stored (they are
    /// compared with others, which is how it recovers) but marked untrusted, and leave no live
    /// speeds or discovered roads.
    pub async fn write(&self, device_key: i64, trip_key: i64, new_trip: bool, day_ms: i64, out: &Outputs, standing: Standing) -> Result<JamEvidence> {
        let mut jam = JamEvidence::default();
        if out.obs.is_empty() && out.fragments.is_empty() && out.metres == 0.0 && !new_trip {
            return Ok(jam);
        }
        let mut tx = self.pool.begin().await?;

        if !out.obs.is_empty() {
            let times: Vec<DateTime<Utc>> = out.obs.iter().map(|o| ts(o.t_ms)).collect();
            let ids: Vec<i64> = out.obs.iter().map(|o| o.section_id).collect();
            let speeds: Vec<f32> = out.obs.iter().map(|o| o.speed_kmh).collect();
            let rough: Vec<Option<f32>> = out.obs.iter().map(|o| o.roughness).collect();
            let stopped: Vec<f32> = out.obs.iter().map(|o| o.stopped_s).collect();
            sqlx::query(
                "INSERT INTO section_obs (time, section_id, trip_key, speed_kmh, roughness, stopped_s, vehicle, trusted)
                 SELECT t, s, $3, v, r, st, $7, $8 FROM UNNEST($1::timestamptz[], $2::bigint[], $4::real[], $5::real[], $6::real[]) AS u(t, s, v, r, st)",
            )
            .bind(&times)
            .bind(&ids)
            .bind(trip_key)
            .bind(&speeds)
            .bind(&rough)
            .bind(&stopped)
            .bind(out.vehicle)
            .bind(standing.trusted)
            .execute(&mut *tx)
            .await?;
        }

        if !out.obs.is_empty() && standing.trusted {
            // Start stats for new sections right away; full stats follow in the next job run. The
            // public copy (section_public) is made by the jobs: within a minute on busy roads,
            // at night on quiet ones.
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

        for f in out.fragments.iter().filter(|_| standing.trusted) {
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

        // Different drivers per section per day, so the jobs can tell busy roads from quiet ones.
        if standing.trusted && !out.obs.is_empty() {
            let mut keys: Vec<String> = out.obs.iter().map(|o| drivers_key(&ts(o.t_ms).format("%Y-%m-%d").to_string(), o.section_id)).collect();
            keys.sort_unstable();
            keys.dedup();
            let mut pipe = redis::pipe();
            for k in &keys {
                pipe.cmd("PFADD").arg(k).arg(device_key).ignore();
                pipe.cmd("EXPIRE").arg(k).arg(DRIVERS_KEY_DAYS * 86400).ignore();
            }
            let _: () = pipe.query_async(&mut con).await?;
        }

        // Live state, only for recent data (not backfills).
        let now = Utc::now().timestamp_millis();
        let mut updates = Vec::new();
        for o in out.obs.iter().filter(|o| standing.trusted && o.t_ms > now - LIVE_WINDOW_MS) {
            let Some((lon, lat)) = self.index_midpoint(o.section_id) else { continue };
            let (kmh, n, cars_kmh, cars_n, drivers): (String, u32, String, u32, u32) = self
                .script
                .key(format!("live:s:{}", o.section_id))
                .arg(o.t_ms)
                .arg(LIVE_WINDOW_MS)
                .arg(format!("{trip_key}:{:.1}:{}:{:.2}", o.speed_kmh, out.vehicle, standing.weight.max(0.01)))
                .arg(o.section_id)
                .arg(lon)
                .arg(lat)
                .arg(trip_key)
                .invoke_async(&mut con)
                .await?;
            let cars_kmh: f32 = cars_kmh.parse().unwrap_or(0.0);
            if cars_n >= 2 && cars_kmh < JAM_KMH {
                jam.congested += 1;
                jam.filtering += filtering_through(o.speed_kmh, cars_kmh) as u32;
            }
            // Only stretches with enough drivers to show are published: an update for a stretch
            // with one car on it would itself say that someone is driving there.
            if drivers < MIN_LIVE_DRIVERS {
                continue;
            }
            updates.push(LiveUpdate {
                id: o.section_id,
                kmh: kmh.parse().unwrap_or(o.speed_kmh),
                n,
                drivers,
                lon: lon as f32,
                lat: lat as f32,
                ts: o.t_ms / 1000,
            });
        }
        if !updates.is_empty() {
            self.nats.publish(SUBJECT_LIVE, serde_json::to_vec(&updates)?.into()).await?;
        }
        Ok(jam)
    }

    /// The trip didn't move like the vehicle it says: keep its readings for overall road
    /// speeds but take them out of the per-vehicle figures (vehicle 0 = unknown), and recount
    /// which vehicles use the discovered roads it drove.
    pub async fn unlabel_trip(&self, trip_key: i64, span: Option<(i64, i64)>) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        if let Some((a, b)) = span {
            sqlx::query("UPDATE section_obs SET vehicle = 0 WHERE trip_key = $1 AND time BETWEEN $2 AND $3")
                .bind(trip_key)
                .bind(ts(a))
                .bind(ts(b))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "WITH f AS (UPDATE offroad_fragments SET vehicle = 0 WHERE trip_key = $1 RETURNING road_id)
             SELECT refresh_road_access(array_agg(DISTINCT road_id)) FROM f WHERE road_id IS NOT NULL",
        )
        .bind(trip_key)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The phone's reputation, for a trip that is starting.
    pub async fn standing(&self, device_key: i64) -> Result<Standing> {
        let row: Option<(f32, bool)> = sqlx::query_as("SELECT weight, blocked FROM device_trust WHERE device_key = $1")
            .bind(device_key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(weight, blocked)| Standing { weight, trusted: !blocked }).unwrap_or_default())
    }

    /// How a finished trip's readings compare with other trips on the same sections: with
    /// trusted trips of the same kind of vehicle within ±10 minutes where there are any
    /// (`vehicle` 0: kind unknown or in doubt, so none), else with the usual speed there at
    /// that hour of the week (or, with too few trips at that hour, the 30-day typical speed). Readings agree within a factor of 1.5 of the others (2 of the
    /// usual speed; motorbikes may be up to 3 times faster than usual, they filter through
    /// jams), or when both are near clear-road speed.
    pub async fn trip_evidence(&self, trip_key: i64, span: (i64, i64), vehicle: i16) -> Result<TripEvidence> {
        let same_kind: Vec<i16> = match vehicle {
            2 => vec![2],
            1 | 3 | 4 => vec![1, 3, 4],
            _ => vec![],
        };
        let usual_up: f32 = if vehicle == 2 { 3.0 } else { 2.0 };
        let r: (i32, i32, i32, i32, i32) = sqlx::query_as(
            "WITH mine AS (
                SELECT section_id, time, speed_kmh FROM section_obs
                WHERE trip_key = $1 AND time BETWEEN $2 AND $3
             ),
             cmp AS (
                SELECT m.speed_kmh AS s,
                       (SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY o.speed_kmh) FROM section_obs o
                        WHERE o.section_id = m.section_id
                          AND o.time BETWEEN m.time - INTERVAL '10 minutes' AND m.time + INTERVAL '10 minutes'
                          AND o.trip_key <> $1 AND o.trusted AND o.vehicle = ANY($4)) AS live,
                       coalesce((SELECT p.avg_kmh FROM section_profile p
                                 WHERE p.section_id = m.section_id AND p.trips >= 5
                                   AND p.dow = extract(dow FROM m.time) AND p.hour = extract(hour FROM m.time)),
                                CASE WHEN t.trips_30d >= 5 THEN t.typical_kmh END) AS usual,
                       coalesce(CASE WHEN t.trips_30d >= 5 THEN t.freeflow_kmh END, r.expected_kmh) AS ref
                FROM mine m
                JOIN road_sections r ON r.id = m.section_id
                LEFT JOIN section_stats t ON t.section_id = m.section_id
             )
             SELECT count(*) FILTER (WHERE live IS NOT NULL)::int,
                    count(*) FILTER (WHERE live IS NOT NULL AND (s BETWEEN live / 1.5 AND live * 1.5
                                                                 OR (s >= 0.8 * ref AND live >= 0.8 * ref)))::int,
                    count(*) FILTER (WHERE live IS NULL AND usual IS NOT NULL)::int,
                    count(*) FILTER (WHERE live IS NULL AND usual IS NOT NULL AND (s BETWEEN usual / 2 AND usual * $5
                                                                 OR (s >= 0.8 * ref AND usual >= 0.8 * ref)))::int,
                    count(*) FILTER (WHERE s > 160)::int
             FROM cmp",
        )
        .bind(trip_key)
        .bind(ts(span.0))
        .bind(ts(span.1))
        .bind(&same_kind)
        .bind(usual_up)
        .fetch_one(&self.pool)
        .await?;
        Ok(TripEvidence {
            live_compared: r.0 as u32,
            live_agreed: r.1 as u32,
            usual_compared: r.2 as u32,
            usual_agreed: r.3 as u32,
            vehicle_mismatch: false,
            impossible_speed: r.4 >= 2,
        })
    }

    /// Add a finished trip to the phone's reputation. When the phone has just become ignored,
    /// its contributions to discovered roads are taken back too. Returns (before, after).
    pub async fn record_trip(&self, device_key: i64, ev: &TripEvidence) -> Result<(Trust, Trust)> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO device_trust (device_key) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(device_key)
            .execute(&mut *tx)
            .await?;
        // Locked, so two trips of one phone ending together don't lose an update.
        let (agree, disagree, trips, compared, flags, blocked): (f32, f32, i32, i32, i32, bool) = sqlx::query_as(
            "SELECT agree, disagree, trips, compared, flags, blocked FROM device_trust WHERE device_key = $1 FOR UPDATE",
        )
        .bind(device_key)
        .fetch_one(&mut *tx)
        .await?;
        let before = Trust { agree, disagree, trips, compared, flags, blocked };
        let after = before.update(ev);
        sqlx::query(
            "UPDATE device_trust SET agree = $2, disagree = $3, trips = $4, compared = $5, flags = $6,
                    blocked = $7, weight = $8, updated_at = now()
             WHERE device_key = $1",
        )
        .bind(device_key)
        .bind(after.agree)
        .bind(after.disagree)
        .bind(after.trips)
        .bind(after.compared)
        .bind(after.flags)
        .bind(after.blocked)
        .bind(after.weight())
        .execute(&mut *tx)
        .await?;
        if after.blocked && !before.blocked {
            sqlx::query("SELECT forget_device_roads($1)").bind(device_key).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok((before, after))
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
