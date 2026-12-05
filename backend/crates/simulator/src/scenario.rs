//! Scenario mode: simulate drivers on one origin–destination pair, choosing between
//! named routes with given shares, per vehicle type. Used to test whether the
//! platform learns which route people really use.
//!
//!   simulator scenario scenarios/umat-shooters.json --days 14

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
    routes: HashMap<String, RouteSpec>,
    mix: Vec<Mix>,
    drivers: usize,
    trips_per_day: usize,
}

#[derive(Deserialize)]
struct RouteSpec {
    #[serde(default)]
    via: Vec<(f64, f64)>,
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

pub async fn run(http: &reqwest::Client, ingest: &str, valhalla: &str, file: &str, days: i64, seed: u64) -> Result<()> {
    let sc: Scenario = serde_json::from_str(&std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?)?;
    let mut rng = StdRng::seed_from_u64(seed);

    // Each named route in both directions.
    let mut legs: HashMap<(String, bool), Leg> = HashMap::new();
    for (name, spec) in &sc.routes {
        for reverse in [false, true] {
            let mut pts = vec![sc.a];
            pts.extend(spec.via.iter().copied());
            pts.push(sc.b);
            if reverse {
                pts.reverse();
            }
            let leg = route_via(http, valhalla, &pts).await?.with_context(|| format!("no route for {name}"))?;
            info!(route = %name, reverse, metres = rp_common::geo::line_length(&leg.coords) as i64, "route ready");
            legs.insert((name.clone(), reverse), leg);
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
        }));
    }
    let empty = CityWorld { hotspots: vec![], rough: vec![], shortcuts: vec![] };

    let now = Utc::now().timestamp_millis();
    let mut sent: HashMap<(String, String), usize> = HashMap::new();
    for day in (1..=days).rev() {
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
            let leg = &legs[&(route.clone(), reverse)];
            let fixes = drive(&mut rng, std::slice::from_ref(leg), &empty, t0, 3.0);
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
