//! Simulates contributing drivers across Ghana, for testing the whole pipeline
//! before real drivers exist. Drivers follow real roads (routed by Valhalla),
//! slow down in rush hour around congestion hotspots, crawl over rough roads,
//! stop for passengers, and some take unmapped shortcuts.
//!
//!   simulator live     [--drivers 150]               real-time uploads, as the app would
//!   simulator backfill [--drivers 150] [--days 14]   history with past timestamps, as fast as possible
//!   simulator scenario <file.json> [--days 14] [--skip-recent 0]   one route test (see scenario.rs)
//!
//! Env: INGEST_URL, VALHALLA_URL, DATABASE_URL (to place shortcuts away from mapped roads), SIM_SEED.

use anyhow::{Context, Result};
use chrono::{Datelike, TimeZone, Timelike, Utc};
use flate2::{write::GzEncoder, Compression};
use futures::{stream, StreamExt};
use prost::Message;
use rand::{rngs::StdRng, Rng, SeedableRng};
use rand_distr::{Distribution, Normal};
use rp_common::{env_or, env_parse, geo::haversine};
use rp_proto::{AbsFix, TelemetryBatch};
use serde_json::{json, Value};
use std::{io::Write, sync::Arc, time::Duration};
use tracing::{info, warn};

mod scenario;

struct City {
    name: &'static str,
    lat: f64,
    lon: f64,
    radius_km: f64,
    weight: f64,
}

const CITIES: &[City] = &[
    City { name: "Accra", lat: 5.6037, lon: -0.1870, radius_km: 11.0, weight: 30.0 },
    City { name: "Kumasi", lat: 6.6885, lon: -1.6244, radius_km: 9.0, weight: 18.0 },
    City { name: "Takoradi", lat: 4.9016, lon: -1.7600, radius_km: 6.0, weight: 9.0 },
    City { name: "Tamale", lat: 9.4008, lon: -0.8393, radius_km: 6.0, weight: 7.0 },
    City { name: "Tema", lat: 5.6698, lon: -0.0166, radius_km: 6.0, weight: 6.0 },
    City { name: "Kasoa", lat: 5.5340, lon: -0.4240, radius_km: 5.0, weight: 5.0 },
    City { name: "Cape Coast", lat: 5.1053, lon: -1.2466, radius_km: 5.0, weight: 5.0 },
    City { name: "Ho", lat: 6.6008, lon: 0.4713, radius_km: 4.0, weight: 3.0 },
    City { name: "Koforidua", lat: 6.0940, lon: -0.2591, radius_km: 4.0, weight: 3.0 },
    City { name: "Sunyani", lat: 7.3349, lon: -2.3123, radius_km: 4.0, weight: 3.0 },
    City { name: "Techiman", lat: 7.5909, lon: -1.9395, radius_km: 3.5, weight: 2.0 },
    City { name: "Obuasi", lat: 6.2027, lon: -1.6633, radius_km: 3.0, weight: 2.0 },
    City { name: "Bolgatanga", lat: 10.7856, lon: -0.8514, radius_km: 3.0, weight: 2.0 },
    City { name: "Wa", lat: 10.0601, lon: -2.5099, radius_km: 3.0, weight: 2.0 },
];

/// Place where traffic builds up in rush hour (market, junction, lorry station).
pub(crate) struct Hotspot {
    lat: f64,
    lon: f64,
    radius_m: f64,
    /// speed multiplier at the worst moment of rush hour
    severity: f64,
}

/// Stretch of bad road: always slow and bumpy.
pub(crate) struct RoughZone {
    lat: f64,
    lon: f64,
    radius_m: f64,
    roughness: f64,
    factor: f64,
}

/// Drivable path that is not on the map.
pub(crate) struct Shortcut {
    coords: Vec<(f64, f64)>, // lon, lat
}

pub(crate) struct CityWorld {
    pub(crate) hotspots: Vec<Hotspot>,
    pub(crate) rough: Vec<RoughZone>,
    pub(crate) shortcuts: Vec<Shortcut>,
}

struct World {
    cities: Vec<CityWorld>,
}

fn random_point(rng: &mut impl Rng, c: &City, frac: f64) -> (f64, f64) {
    let r = c.radius_km * 1000.0 * frac * rng.random::<f64>().sqrt();
    let a = rng.random::<f64>() * std::f64::consts::TAU;
    let dlat = r * a.sin() / 111_320.0;
    let dlon = r * a.cos() / (111_320.0 * c.lat.to_radians().cos());
    (c.lat + dlat, c.lon + dlon)
}

fn offset(lat: f64, lon: f64, metres: f64, bearing: f64) -> (f64, f64) {
    (lat + metres * bearing.cos() / 111_320.0, lon + metres * bearing.sin() / (111_320.0 * lat.to_radians().cos()))
}

async fn build_world(rng: &mut StdRng, pool: Option<&sqlx::PgPool>) -> Result<World> {
    let mut cities = Vec::new();
    for c in CITIES {
        let n_hot = (3.0 + c.weight / 3.0) as usize;
        let hotspots = (0..n_hot)
            .map(|_| {
                let (lat, lon) = random_point(rng, c, 0.6);
                Hotspot { lat, lon, radius_m: rng.random_range(300.0..900.0), severity: rng.random_range(0.12..0.45) }
            })
            .collect();
        let n_rough = (2.0 + c.weight / 6.0) as usize;
        let rough = (0..n_rough)
            .map(|_| {
                let (lat, lon) = random_point(rng, c, 1.0);
                RoughZone {
                    lat,
                    lon,
                    radius_m: rng.random_range(400.0..1200.0),
                    roughness: rng.random_range(2.0..3.5),
                    factor: rng.random_range(0.45..0.7),
                }
            })
            .collect();
        let mut shortcuts = Vec::new();
        if let Some(pool) = pool {
            let want = (2.0 + c.weight / 8.0) as usize;
            for _ in 0..200 {
                if shortcuts.len() >= want {
                    break;
                }
                if let Some(s) = try_shortcut(rng, c, pool).await? {
                    shortcuts.push(s);
                }
            }
        }
        info!(city = c.name, shortcuts = shortcuts.len(), "world built");
        cities.push(CityWorld { hotspots, rough, shortcuts });
    }
    Ok(World { cities })
}

/// A wiggly path between two mapped roads whose middle stays well away from any mapped road.
async fn try_shortcut(rng: &mut StdRng, c: &City, pool: &sqlx::PgPool) -> Result<Option<Shortcut>> {
    let (lat, lon) = random_point(rng, c, 1.0);
    let nearest = |lat: f64, lon: f64| {
        sqlx::query_as::<_, (f64, f64)>(
            "SELECT ST_X(p), ST_Y(p) FROM (
               SELECT ST_ClosestPoint(geom, ST_SetSRID(ST_MakePoint($1, $2), 4326)) AS p
               FROM road_sections ORDER BY geom <-> ST_SetSRID(ST_MakePoint($1, $2), 4326) LIMIT 1) q",
        )
        .bind(lon)
        .bind(lat)
        .fetch_one(pool)
    };
    let a = nearest(lat, lon).await?;
    let len = rng.random_range(400.0..1100.0);
    let bearing = rng.random::<f64>() * std::f64::consts::TAU;
    let (blat, blon) = offset(a.1, a.0, len, bearing);
    let b = nearest(blat, blon).await?;
    let d = haversine(a.1, a.0, b.1, b.0);
    if !(300.0..1500.0).contains(&d) {
        return Ok(None);
    }
    // Gentle curve with small wiggles, like a real dirt road.
    let n = (d / 25.0) as usize;
    let bow = rng.random_range(-0.15..0.15) * d;
    let perp = (b.1 - a.1).atan2((b.0 - a.0) * a.1.to_radians().cos()) + std::f64::consts::FRAC_PI_2;
    let coords: Vec<(f64, f64)> = (0..=n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let (lon, lat) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
            let off = bow * (std::f64::consts::PI * t).sin() + if i == 0 || i == n { 0.0 } else { rng.random_range(-4.0..4.0) };
            let (lat, lon) = offset(lat, lon, off, std::f64::consts::FRAC_PI_2 - perp);
            (lon, lat)
        })
        .collect();
    let wkt = format!("LINESTRING({})", coords.iter().map(|(x, y)| format!("{x} {y}")).collect::<Vec<_>>().join(","));
    // The middle (all but 80 m at each end) must be > 50 m from every mapped road.
    let clashes: i64 = sqlx::query_scalar(
        "WITH l AS (SELECT ST_GeomFromText($1, 4326) AS g),
              m AS (SELECT ST_LineSubstring(g, 80 / ST_Length(g::geography), 1 - 80 / ST_Length(g::geography)) AS g FROM l)
         SELECT count(*) FROM road_sections, m WHERE ST_DWithin(road_sections.geom, m.g, 0.0005) AND ST_DWithin(road_sections.geom::geography, m.g::geography, 50)",
    )
    .bind(wkt)
    .fetch_one(pool)
    .await?;
    Ok((clashes == 0).then_some(Shortcut { coords }))
}

/// 0..1: how much rush hour there is right now (Ghana is on GMT, so UTC = local).
pub(crate) fn rush(t_ms: i64) -> f64 {
    let t = Utc.timestamp_millis_opt(t_ms).unwrap();
    let h = t.hour() as f64 + t.minute() as f64 / 60.0;
    let g = |mu: f64, s: f64| (-(h - mu).powi(2) / (2.0 * s * s)).exp();
    let level = g(7.6, 1.0).max(g(17.8, 1.2)).max(0.35 * g(12.5, 1.5));
    let weekday = t.weekday().num_days_from_monday();
    match weekday {
        5 => level * 0.6,
        6 => level * 0.35,
        _ => level,
    }
}

pub(crate) struct Leg {
    pub(crate) coords: Vec<(f64, f64)>, // lon, lat
    pub(crate) speeds: Vec<f64>,        // base m/s for segment i -> i+1
    pub(crate) offroad: bool,
    pub(crate) stops: Vec<usize>,       // vertex indices with traffic lights / junctions
}

pub(crate) fn decode_polyline6(s: &str) -> Vec<(f64, f64)> {
    let (mut lat, mut lon, mut out) = (0i64, 0i64, Vec::new());
    let b = s.as_bytes();
    let mut i = 0;
    let next = |i: &mut usize| -> i64 {
        let (mut res, mut shift) = (0i64, 0);
        loop {
            let c = b[*i] as i64 - 63;
            *i += 1;
            res |= (c & 0x1f) << shift;
            shift += 5;
            if c < 0x20 {
                break;
            }
        }
        if res & 1 != 0 { !(res >> 1) } else { res >> 1 }
    };
    while i < b.len() {
        lat += next(&mut i);
        lon += next(&mut i);
        out.push((lon as f64 / 1e6, lat as f64 / 1e6));
    }
    out
}

pub(crate) async fn route(http: &reqwest::Client, valhalla: &str, from: (f64, f64), to: (f64, f64)) -> Result<Option<Leg>> {
    route_via(http, valhalla, &[from, to]).await
}

/// Route through (lat, lon) points in order; points between the ends are pass-through, not stops.
pub(crate) async fn route_via(http: &reqwest::Client, valhalla: &str, pts: &[(f64, f64)]) -> Result<Option<Leg>> {
    let n = pts.len();
    let locations: Vec<Value> = pts
        .iter()
        .enumerate()
        .map(|(i, p)| json!({"lat": p.0, "lon": p.1, "type": if i == 0 || i == n - 1 { "break" } else { "through" }}))
        .collect();
    let body = json!({
        "locations": locations,
        "costing": "auto",
        "directions_type": "maneuvers",
    });
    let resp = http.post(format!("{valhalla}/route")).json(&body).send().await?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let v: Value = resp.json().await?;
    let leg = &v["trip"]["legs"][0];
    let coords = decode_polyline6(leg["shape"].as_str().unwrap_or(""));
    if coords.len() < 2 {
        return Ok(None);
    }
    let mut speeds = vec![8.0; coords.len() - 1];
    let mut stops = Vec::new();
    for m in leg["maneuvers"].as_array().into_iter().flatten() {
        let (b, e) = (m["begin_shape_index"].as_u64().unwrap_or(0) as usize, m["end_shape_index"].as_u64().unwrap_or(0) as usize);
        let (len_km, time_s) = (m["length"].as_f64().unwrap_or(0.0), m["time"].as_f64().unwrap_or(0.0));
        if time_s > 0.0 && e > b {
            let s = (len_km * 1000.0 / time_s).clamp(3.0, 30.0);
            let end = e.min(speeds.len());
            for v in speeds.iter_mut().take(end).skip(b) {
                *v = s;
            }
        }
        if b > 0 && b < coords.len() - 1 {
            stops.push(b);
        }
    }
    Ok(Some(Leg { coords, speeds, offroad: false, stops }))
}

pub(crate) struct Driver {
    pub(crate) device_id: String,
    pub(crate) token: String,
    /// proto Vehicle enum value (0 = unknown)
    pub(crate) vehicle: i32,
    pub(crate) city: usize,
    /// some drivers know shortcuts
    pub(crate) uses_shortcuts: bool,
    /// sends fake trips (to test device reputation): every trip slowed down 4x, a made-up jam
    pub(crate) liar: bool,
}

/// What a phone faking jams would send: the real path, but 4 times slower.
fn fake_jam(fixes: &mut [AbsFix]) {
    let Some(t0) = fixes.first().map(|f| f.t_ms) else { return };
    for f in fixes.iter_mut() {
        f.t_ms = t0 + (f.t_ms - t0) * 4;
        f.speed = f.speed.map(|v| v / 4.0);
    }
}

/// Simulate one trip, returning fixes every `interval_s` starting at `t0_ms`.
pub(crate) fn drive(rng: &mut StdRng, legs: &[Leg], cw: &CityWorld, t0_ms: i64, interval_s: f64) -> Vec<AbsFix> {
    let noise = Normal::new(0.0, 1.0).unwrap();
    let mut fixes = Vec::new();
    let mut t = t0_ms as f64;
    let mut next_fix = t;
    let driver_pace = rng.random_range(0.85..1.1);
    // Passenger pickup somewhere mid-trip for some trips.
    let pickup_leg = rng.random_bool(0.25).then(|| rng.random_range(0..legs.len()));
    for (li, leg) in legs.iter().enumerate() {
        let pickup_at = pickup_leg.filter(|&p| p == li).map(|_| rng.random_range(1..leg.coords.len()));
        for i in 0..leg.coords.len() - 1 {
            let (a, b) = (leg.coords[i], leg.coords[i + 1]);
            let seg = haversine(a.1, a.0, b.1, b.0);
            if seg < 0.01 {
                continue;
            }
            let heading = (((b.0 - a.0) * a.1.to_radians().cos()).atan2(b.1 - a.1).to_degrees().rem_euclid(360.0)) as u16;
            // Stop at junctions sometimes (traffic lights, police, pedestrians).
            let mut stop_s = 0.0;
            if leg.stops.contains(&i) && rng.random_bool(0.3) {
                stop_s += rng.random_range(5.0..45.0) * (1.0 + 2.0 * rush(t as i64));
            }
            if pickup_at == Some(i) {
                stop_s += rng.random_range(100.0..300.0); // waiting for a passenger
            }
            while stop_s > 0.0 {
                if t >= next_fix {
                    fixes.push(fix(rng, &noise, a, t as i64, 0.0, heading, 0.3));
                    next_fix += interval_s * 1000.0;
                }
                let step = (next_fix - t).max(1.0).min(stop_s * 1000.0);
                t += step;
                stop_s -= step / 1000.0;
            }
            let mut done = 0.0;
            while done < seg {
                let frac = done / seg;
                let (lon, lat) = (a.0 + (b.0 - a.0) * frac, a.1 + (b.1 - a.1) * frac);
                let (mut speed, mut rough) = if leg.offroad { (rng.random_range(4.0..7.0), 2.4) } else { (leg.speeds[i], 0.55) };
                speed *= driver_pace;
                let r = rush(t as i64);
                speed *= 1.0 - 0.25 * r; // general city traffic
                for h in &cw.hotspots {
                    let d = haversine(lat, lon, h.lat, h.lon);
                    if d < h.radius_m {
                        let w = 1.0 - d / h.radius_m;
                        speed *= 1.0 - (1.0 - h.severity) * r * w.sqrt();
                    }
                }
                for z in &cw.rough {
                    if haversine(lat, lon, z.lat, z.lon) < z.radius_m {
                        speed *= z.factor;
                        rough = z.roughness;
                    }
                }
                speed = (speed * (1.0 + 0.08 * noise.sample(rng))).max(0.5);
                let dt = 1.0;
                if t >= next_fix {
                    fixes.push(fix(rng, &noise, (lon, lat), t as i64, speed, heading, rough));
                    next_fix += interval_s * 1000.0;
                }
                done += speed * dt;
                t += dt * 1000.0;
            }
        }
    }
    fixes
}

fn fix(rng: &mut StdRng, noise: &Normal<f64>, p: (f64, f64), t_ms: i64, speed: f64, heading: u16, rough: f64) -> AbsFix {
    let acc = rng.random_range(3.0..8.0);
    let (lat, lon) = offset(p.1, p.0, noise.sample(rng) * acc * 0.6, rng.random::<f64>() * std::f64::consts::TAU);
    AbsFix {
        t_ms,
        lat,
        lon,
        speed: Some((speed + 0.3 * noise.sample(rng)).max(0.0) as f32).filter(|s| *s > 0.05),
        heading,
        accuracy: acc as f32,
        roughness: Some((rough * (1.0 + 0.15 * noise.sample(rng))).max(0.05) as f32),
        steps: None,
    }
}

async fn plan_trip(rng: &mut StdRng, http: &reqwest::Client, valhalla: &str, world: &World, d: &Driver) -> Result<Option<Vec<Leg>>> {
    let c = &CITIES[d.city];
    let cw = &world.cities[d.city];
    let from = random_point(rng, c, 1.0);
    let to = random_point(rng, c, 1.0);
    if d.uses_shortcuts && !cw.shortcuts.is_empty() && rng.random_bool(0.6) {
        let s = &cw.shortcuts[rng.random_range(0..cw.shortcuts.len())];
        let mut coords = s.coords.clone();
        if rng.random_bool(0.5) {
            coords.reverse();
        }
        let (s0, s1) = (coords[0], coords[coords.len() - 1]);
        let Some(l1) = route(http, valhalla, from, (s0.1, s0.0)).await? else { return Ok(None) };
        let Some(l3) = route(http, valhalla, (s1.1, s1.0), to).await? else { return Ok(None) };
        let n = coords.len() - 1;
        return Ok(Some(vec![l1, Leg { coords, speeds: vec![5.0; n], offroad: true, stops: vec![] }, l3]));
    }
    if haversine(from.0, from.1, to.0, to.1) < 1500.0 {
        return Ok(None);
    }
    Ok(route(http, valhalla, from, to).await?.map(|l| vec![l]))
}

pub(crate) async fn upload(http: &reqwest::Client, ingest: &str, d: &Driver, batch: &TelemetryBatch) -> Result<()> {
    let mut batch = batch.clone();
    batch.vehicle = d.vehicle;
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&batch.encode_to_vec())?;
    let body = gz.finish()?;
    for attempt in 0..5 {
        let r = http
            .post(format!("{ingest}/v1/telemetry"))
            .header("content-type", "application/x-protobuf")
            .header("content-encoding", "gzip")
            .bearer_auth(&d.token)
            .body(body.clone())
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) if r.status().is_client_error() => {
                anyhow::bail!("upload rejected: {} {}", r.status(), r.text().await.unwrap_or_default())
            }
            _ => tokio::time::sleep(Duration::from_millis(200 << attempt)).await,
        }
    }
    anyhow::bail!("upload failed after retries")
}

pub(crate) async fn register(http: &reqwest::Client, ingest: &str, device_id: &str) -> Result<String> {
    let v: Value = http
        .post(format!("{ingest}/v1/devices/register"))
        .json(&json!({ "device_id": device_id }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    v["token"].as_str().map(String::from).context("no token")
}

fn pick_city(rng: &mut StdRng) -> usize {
    let total: f64 = CITIES.iter().map(|c| c.weight).sum();
    let mut x = rng.random::<f64>() * total;
    for (i, c) in CITIES.iter().enumerate() {
        x -= c.weight;
        if x <= 0.0 {
            return i;
        }
    }
    0
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[tokio::main]
async fn main() -> Result<()> {
    rp_common::init_tracing();
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).cloned().unwrap_or_else(|| "live".into());
    let n_drivers: usize = arg(&args, "--drivers").and_then(|v| v.parse().ok()).unwrap_or(150);
    let days: i64 = arg(&args, "--days").and_then(|v| v.parse().ok()).unwrap_or(14);
    // The first N drivers send fake jams (tests device reputation).
    let liars: usize = arg(&args, "--liars").and_then(|v| v.parse().ok()).unwrap_or(0);
    let ingest = env_or("INGEST_URL", "http://localhost:8080");
    let valhalla = env_or("VALHALLA_URL", "http://localhost:8002");
    let seed: u64 = env_parse("SIM_SEED", 7);

    let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
    if mode == "scenario" {
        let file = args.get(2).context("usage: simulator scenario <file.json> [--days N]")?;
        let skip: i64 = arg(&args, "--skip-recent").and_then(|v| v.parse().ok()).unwrap_or(0);
        return scenario::run(&http, &ingest, &valhalla, file, days, skip, seed).await;
    }
    let pool = match std::env::var("DATABASE_URL") {
        Ok(url) => Some(sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await?),
        Err(_) => {
            warn!("DATABASE_URL not set: no unmapped shortcuts will be simulated");
            None
        }
    };
    // Same seed = same world (hotspots, rough roads, shortcuts) in live and backfill.
    let mut rng = StdRng::seed_from_u64(seed);
    let world = Arc::new(build_world(&mut rng, pool.as_ref()).await?);

    let mut drivers = Vec::new();
    for i in 0..n_drivers {
        let device_id = format!("sim-{seed}-{i:05}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let token = register(&http, &ingest, &device_id).await?;
        drivers.push(Arc::new(Driver { device_id, token, vehicle: 1, city: pick_city(&mut rng), uses_shortcuts: rng.random_bool(0.35), liar: i < liars }));
    }
    info!(drivers = drivers.len(), liars, mode, "drivers registered");

    match mode.as_str() {
        "backfill" => backfill(http, ingest, valhalla, world, drivers, days, seed).await,
        _ => live(http, ingest, valhalla, world, drivers, seed).await,
    }
}

async fn backfill(
    http: reqwest::Client,
    ingest: String,
    valhalla: String,
    world: Arc<World>,
    drivers: Vec<Arc<Driver>>,
    days: i64,
    seed: u64,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    // One job per (driver, day): ~6 trips at random daytime hours.
    let jobs: Vec<(Arc<Driver>, i64, u64)> = drivers
        .iter()
        .enumerate()
        .flat_map(|(i, d)| (1..=days).map(move |day| (d.clone(), day, seed ^ ((i as u64) << 20) ^ day as u64)))
        .collect();
    let total = jobs.len();
    let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    stream::iter(jobs)
        .for_each_concurrent(48, |(d, day, s)| {
            let (http, ingest, valhalla, world, done) = (http.clone(), ingest.clone(), valhalla.clone(), world.clone(), done.clone());
            async move {
                let mut rng = StdRng::seed_from_u64(s);
                let day_start = (now - day * 86_400_000) / 86_400_000 * 86_400_000;
                let trips = rng.random_range(4..9);
                for _ in 0..trips {
                    // Driving hours 05:00-22:00, busier around the rush hours.
                    let hour = loop {
                        let h = rng.random_range(5.0..22.0);
                        if rng.random::<f64>() < 0.4 + 0.6 * rush(day_start + (h * 3_600_000.0) as i64) {
                            break h;
                        }
                    };
                    let t0 = day_start + (hour * 3_600_000.0) as i64;
                    if t0 > now - 3_600_000 {
                        continue;
                    }
                    let Ok(Some(legs)) = plan_trip(&mut rng, &http, &valhalla, &world, &d).await else { continue };
                    let mut fixes = drive(&mut rng, &legs, &world.cities[d.city], t0, 3.0);
                    if d.liar {
                        fake_jam(&mut fixes);
                    }
                    let trip_id = uuid::Uuid::new_v4().simple().to_string();
                    let chunks: Vec<_> = fixes.chunks(60).collect();
                    for (seq, c) in chunks.iter().enumerate() {
                        let b = TelemetryBatch::from_abs(&d.device_id, &trip_id, seq as u32, seq == chunks.len() - 1, c);
                        if let Err(e) = upload(&http, &ingest, &d, &b).await {
                            warn!(error = %e, "upload failed");
                            break;
                        }
                    }
                }
                let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n % 50 == 0 || n == total {
                    info!(done = n, total, "backfill progress (driver-days)");
                }
            }
        })
        .await;
    Ok(())
}

async fn live(
    http: reqwest::Client,
    ingest: String,
    valhalla: String,
    world: Arc<World>,
    drivers: Vec<Arc<Driver>>,
    seed: u64,
) -> Result<()> {
    let mut handles = Vec::new();
    for (i, d) in drivers.into_iter().enumerate() {
        let (http, ingest, valhalla, world) = (http.clone(), ingest.clone(), valhalla.clone(), world.clone());
        handles.push(tokio::spawn(async move {
            let mut rng = StdRng::seed_from_u64(seed ^ 0xabcdef ^ i as u64 ^ Utc::now().timestamp() as u64);
            // Stagger start so uploads are spread out.
            tokio::time::sleep(Duration::from_millis(rng.random_range(0..20_000))).await;
            loop {
                let Ok(Some(legs)) = plan_trip(&mut rng, &http, &valhalla, &world, &d).await else {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                };
                let t0 = Utc::now().timestamp_millis();
                let mut fixes = drive(&mut rng, &legs, &world.cities[d.city], t0, 3.0);
                if d.liar {
                    fake_jam(&mut fixes);
                }
                let trip_id = uuid::Uuid::new_v4().simple().to_string();
                // Upload every ~30 s, the way the app does.
                let chunks: Vec<_> = fixes.chunks(10).collect();
                for (seq, c) in chunks.iter().enumerate() {
                    let wait = c.last().unwrap().t_ms - Utc::now().timestamp_millis();
                    if wait > 0 {
                        tokio::time::sleep(Duration::from_millis(wait as u64)).await;
                    }
                    let b = TelemetryBatch::from_abs(&d.device_id, &trip_id, seq as u32, seq == chunks.len() - 1, c);
                    if let Err(e) = upload(&http, &ingest, &d, &b).await {
                        warn!(error = %e, "upload failed");
                        break;
                    }
                }
                // Break between trips.
                tokio::time::sleep(Duration::from_secs(rng.random_range(20..180))).await;
            }
        }));
    }
    futures::future::join_all(handles).await;
    Ok(())
}
