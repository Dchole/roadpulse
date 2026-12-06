//! Scenario mode: simulate drivers on one origin–destination pair, choosing between
//! named routes with given shares, per vehicle type. Used to test whether the
//! platform learns which route people really use.
//!
//!   simulator scenario scenarios/umat-shooters.json --days 14
//!   simulator scenario scenarios/umat-shooters.json --days 14 --skip-recent 7   (only days 14..8 ago)

use crate::{drive, register, route_via, rush, upload, CityWorld, Driver, Leg};
use anyhow::{Context, Result};
use chrono::Utc;
use rand::{rngs::StdRng, Rng, SeedableRng};
use rp_proto::TelemetryBatch;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Deserialize)]
struct Scenario {
    name: String,
    a: (f64, f64),
    b: (f64, f64),
    /// Optional extra trip origins / destinations (lat, lon). Trips start at a random origin and
    /// end at a random destination, so the part being tested is not lost to privacy trimming.
    #[serde(default)]
    origins: Vec<(f64, f64)>,
    #[serde(default)]
    destinations: Vec<(f64, f64)>,
    routes: HashMap<String, RouteSpec>,
    mix: Vec<Mix>,
    drivers: usize,
    trips_per_day: usize,
}

#[derive(Deserialize)]
struct RouteSpec {
    #[serde(default)]
    via: Vec<(f64, f64)>,
    /// Fixed (lat, lon) path driven as-is after `via`, for roads the router does not know.
    #[serde(default)]
    path: Vec<(f64, f64)>,
    #[serde(default = "default_path_kmh")]
    path_kmh: f64,
    /// Origins for this route only (e.g. drivers who follow Google start from one place).
    #[serde(default)]
    origins: Vec<(f64, f64)>,
}

fn default_path_kmh() -> f64 {
    20.0
}

/// Legs for origin -> via -> path -> destination (lat, lon throughout).
async fn build_legs(http: &reqwest::Client, valhalla: &str, o: (f64, f64), d: (f64, f64), spec: &RouteSpec) -> Result<Option<Vec<Leg>>> {
    let mut first = vec![o];
    first.extend(spec.via.iter().copied());
    if spec.path.is_empty() {
        first.push(d);
        return Ok(route_via(http, valhalla, &first).await?.map(|l| vec![l]));
    }
    first.push(spec.path[0]);
    let near = |p: (f64, f64), q: (f64, f64)| rp_common::geo::haversine(p.0, p.1, q.0, q.1) < 30.0;
    let mut legs = Vec::new();
    if !(first.len() == 2 && near(first[0], first[1])) {
        let Some(a) = route_via(http, valhalla, &first).await? else { return Ok(None) };
        legs.push(a);
    }
    let coords: Vec<(f64, f64)> = spec.path.iter().map(|p| (p.1, p.0)).collect();
    legs.push(Leg { speeds: vec![spec.path_kmh / 3.6; coords.len() - 1], coords, offroad: false, stops: vec![] });
    let end = spec.path[spec.path.len() - 1];
    if !near(end, d) {
        let Some(c) = route_via(http, valhalla, &[end, d]).await? else { return Ok(None) };
        legs.push(c);
    }
    Ok(Some(legs))
}

fn reversed(spec: &RouteSpec) -> RouteSpec {
    RouteSpec {
        via: spec.via.iter().rev().copied().collect(),
        path: spec.path.iter().rev().copied().collect(),
        path_kmh: spec.path_kmh,
        origins: vec![],
    }
}

#[derive(Deserialize)]
struct Mix {
    vehicle: String,
    share: f64,
    routes: HashMap<String, f64>,
}

fn vehicle_code(v: &str) -> i32 {
    match v {
        "car" => 1,
        "motorbike" => 2,
        "tricycle" => 3,
        "van_truck" => 4,
        _ => 0,
    }
}

fn pick<'a, T>(rng: &mut StdRng, items: impl Iterator<Item = (&'a T, f64)>) -> &'a T {
    let items: Vec<_> = items.collect();
    let total: f64 = items.iter().map(|i| i.1).sum();
    let mut x = rng.random::<f64>() * total;
    for (t, w) in &items {
        x -= w;
        if x <= 0.0 {
            return t;
        }
    }
    items.last().unwrap().0
}

pub async fn run(http: &reqwest::Client, ingest: &str, valhalla: &str, file: &str, days: i64, skip_recent: i64, seed: u64) -> Result<()> {
    let sc: Scenario = serde_json::from_str(&std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?)?;
    let mut rng = StdRng::seed_from_u64(seed);

    let origins = if sc.origins.is_empty() { vec![sc.a] } else { sc.origins.clone() };
    let dests = if sc.destinations.is_empty() { vec![sc.b] } else { sc.destinations.clone() };

    // Each named route, for each origin/destination pair, in both directions.
    let mut legs: HashMap<(String, usize, usize, bool), Vec<Leg>> = HashMap::new();
    for (name, spec) in &sc.routes {
        let back = reversed(spec);
        let origins = if spec.origins.is_empty() { &origins } else { &spec.origins };
        for (oi, &o) in origins.iter().enumerate() {
            for (di, &d) in dests.iter().enumerate() {
                for reverse in [false, true] {
                    let built = if reverse {
                        build_legs(http, valhalla, d, o, &back).await?
                    } else {
                        build_legs(http, valhalla, o, d, spec).await?
                    };
                    let leg = built.with_context(|| format!("no route for {name}"))?;
                    let metres: f64 = leg.iter().map(|l| rp_common::geo::line_length(&l.coords)).sum();
                    info!(route = %name, oi, di, reverse, metres = metres as i64, "route ready");
                    legs.insert((name.clone(), oi, di, reverse), leg);
                }
            }
        }
    }

    // Drivers, split by vehicle share.
    let mut drivers: HashMap<String, Vec<Arc<Driver>>> = HashMap::new();
    for i in 0..sc.drivers {
        let mix = pick(&mut rng, sc.mix.iter().map(|m| (m, m.share)));
        let device_id = format!("scn-{seed}-{i:04}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let token = register(http, ingest, &device_id).await?;
        drivers.entry(mix.vehicle.clone()).or_default().push(Arc::new(Driver {
            device_id,
            token,
            vehicle: vehicle_code(&mix.vehicle),
            city: 0,
            uses_shortcuts: false,
            liar: false,
        }));
    }
    let empty = CityWorld { hotspots: vec![], rough: vec![], shortcuts: vec![] };

    let now = Utc::now().timestamp_millis();
    let mut sent: HashMap<(String, String), usize> = HashMap::new();
    // Days `days` .. `skip_recent + 1` ago (skip_recent lets a test run in phases).
    for day in (skip_recent + 1..=days).rev() {
        let day_start = (now - day * 86_400_000) / 86_400_000 * 86_400_000;
        for _ in 0..sc.trips_per_day {
            let mix = pick(&mut rng, sc.mix.iter().map(|m| (m, m.share)));
            let Some(pool) = drivers.get(&mix.vehicle) else { continue };
            let d = pool[rng.random_range(0..pool.len())].clone();
            let route = pick(&mut rng, mix.routes.iter().map(|(k, w)| (k, *w))).clone();
            let reverse = rng.random_bool(0.5);
            let hour = loop {
                let h = rng.random_range(5.5..22.0);
                if rng.random::<f64>() < 0.35 + 0.65 * rush(day_start + (h * 3_600_000.0) as i64) {
                    break h;
                }
            };
            let t0 = day_start + (hour * 3_600_000.0) as i64;
            let n_origins = match sc.routes[&route].origins.len() {
                0 => origins.len(),
                n => n,
            };
            let (oi, di) = (rng.random_range(0..n_origins), rng.random_range(0..dests.len()));
            let leg = &legs[&(route.clone(), oi, di, reverse)];
            let fixes = drive(&mut rng, leg, &empty, t0, 3.0);
            let trip_id = uuid::Uuid::new_v4().simple().to_string();
            let chunks: Vec<_> = fixes.chunks(60).collect();
            for (seq, c) in chunks.iter().enumerate() {
                let b = TelemetryBatch::from_abs(&d.device_id, &trip_id, seq as u32, seq == chunks.len() - 1, c);
                if let Err(e) = upload(http, ingest, &d, &b).await {
                    warn!(error = %e, "upload failed");
                    break;
                }
            }
            *sent.entry((mix.vehicle.clone(), route)).or_default() += 1;
        }
    }
    info!(scenario = %sc.name, "done");
    let mut summary: Vec<_> = sent.into_iter().collect();
    summary.sort();
    for ((vehicle, route), n) in summary {
        println!("{vehicle:>10}  {route:<20} {n} trips");
    }
    Ok(())
}
