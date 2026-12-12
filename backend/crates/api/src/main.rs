//! Public + partner API.
//!
//! Public (used by the website):
//!   GET  /v1/stats                     national counters
//!   GET  /v1/sections/{id}             one road section: stats, live speed, hourly profile
//!   GET  /v1/discovered/{id}           one discovered road
//!   GET  /v1/live?bbox=w,s,e,n         live speeds in a viewport
//!   GET  /v1/live/ws                   websocket; send {"bbox":[w,s,e,n]}, receive live updates
//!   GET  /v1/search?q=...&near=lon,lat streets, towns and places by name
//!   GET  /v1/streets/{id}              one street: geometry, speeds and condition along it
//!   GET  /v1/reverse?at=lon,lat        nearest named street and area, to label a picked point
//!   GET  /v1/directions?from=lon,lat&to=lon,lat&vehicle=car|motorbike[&hour=8]
//!                                      routes timed with live and learned speeds
//!   POST /v1/routes/compare            time given routes with learned speeds
//!
//! Partner (X-API-Key header):
//!   GET  /v1/partner/roads?bbox=w,s,e,n&min_trips=1    GeoJSON road sections with stats + live
//!   GET  /v1/partner/discovered?bbox=w,s,e,n          GeoJSON discovered roads

use anyhow::Result;
use axum::{
    extract::{
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
        Path, Query, Request, State,
    },
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use futures::{SinkExt, StreamExt};
use redis::aio::ConnectionManager;
use rp_common::{env_or, LiveUpdate, BUSY_DRIVERS_7D, MIN_LIVE_DRIVERS, MIN_PUBLIC_TRIPS, SUBJECT_LIVE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::{collections::HashSet, sync::Arc};
use tokio::sync::broadcast;
use tower_http::{compression::CompressionLayer, cors::CorsLayer};
use tracing::{info, warn};

mod directions;
mod search;

struct AppState {
    pool: PgPool,
    valkey: ConnectionManager,
    live_tx: broadcast::Sender<Arc<Vec<LiveUpdate>>>,
    partner_keys: HashSet<String>,
    http: reqwest::Client,
    valhalla: String,
}

type St = State<Arc<AppState>>;

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl<E: std::fmt::Display> From<E> for ApiError {
    fn from(e: E) -> Self {
        warn!(error = %e, "request failed");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    }
}

type ApiResult<T> = Result<T, ApiError>;

/// Round to one decimal for clean JSON (f32 -> f64 otherwise prints 15.300000190734863).
fn r1(v: f32) -> f64 {
    (v as f64 * 10.0).round() / 10.0
}

fn r1o(v: Option<f32>) -> Option<f64> {
    v.map(r1)
}

fn parse_bbox(s: &str) -> ApiResult<[f64; 4]> {
    let v: Vec<f64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    if v.len() != 4 || v[0] >= v[2] || v[1] >= v[3] {
        return Err(ApiError(StatusCode::BAD_REQUEST, "bbox must be west,south,east,north".into()));
    }
    if (v[2] - v[0]) * (v[3] - v[1]) > 40.0 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "bbox too large".into()));
    }
    Ok([v[0], v[1], v[2], v[3]])
}

/// A section's live state: median speed of the trips in the last 15 minutes (cars, tricycles
/// and trucks when 2+ of them are there), how many trips, when, and motorbikes on their own.
#[derive(Serialize, Clone, Copy)]
struct Live {
    kmh: f64,
    n: u32,
    ts: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    moto_kmh: Option<f64>,
    moto_n: u32,
}

impl Live {
    /// The live speed to trust on a road that usually runs at `usual`, or None. A single trip
    /// can show a road clear but not slow: one slow reading may be a stop or someone on foot,
    /// so slow traffic needs a second trip to agree.
    fn trusted(&self, usual: f64, motorbike: bool) -> Option<f64> {
        let (kmh, n) = if motorbike { (self.moto_kmh?, self.moto_n) } else { (self.kmh, self.n) };
        match n {
            0 => None,
            1 if kmh < usual => None,
            _ => Some(kmh),
        }
    }
}

/// A trusted live speed and how many trips it comes from.
struct LiveKmh {
    kmh: f64,
    n: u32,
}

/// "kmh,n,ts,moto_kmh,moto_n,drivers" from the processor. Quiet-road protection: a stretch
/// with fewer than MIN_LIVE_DRIVERS different drivers on it right now has no public live
/// reading, so nobody can use the map to see when one person drives past. Readings from
/// older processors carry no driver count and are hidden too; they expire within minutes.
fn parse_live(s: &str) -> Option<Live> {
    let mut p = s.split(',');
    let (kmh, n, ts) = (p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?);
    let moto_kmh: Option<f64> = p.next().and_then(|v| v.parse().ok());
    let moto_n: u32 = p.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let drivers: u32 = p.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    if drivers < MIN_LIVE_DRIVERS {
        return None;
    }
    Some(Live { kmh, n, ts, moto_kmh: moto_kmh.filter(|_| moto_n > 0), moto_n })
}

/// A trip count as the public sees it: hidden (None) below MIN_PUBLIC_TRIPS, so a count
/// ticking from 0 to 1 can't tell anyone that a particular person just drove by.
fn public_count(n: Option<i32>) -> Option<i32> {
    n.filter(|&n| n >= MIN_PUBLIC_TRIPS)
}

/// The day a road was last driven, given only on busy roads (BUSY_DRIVERS_7D different drivers
/// in the past week), never the time. On a quiet road "last driven 3 minutes ago" points at a person.
fn last_driven_day(last_seen: Option<chrono::DateTime<chrono::Utc>>, busy: bool) -> Option<String> {
    if !busy {
        return None;
    }
    // Ghana keeps UTC all year, so the UTC date is the local date.
    last_seen.map(|t| t.date_naive().to_string())
}

async fn stats(State(st): St) -> ApiResult<Json<Value>> {
    let row = sqlx::query(
        "SELECT
            (SELECT count(*) FROM section_public WHERE trips_30d > 0)                        AS sections_30d,
            (SELECT coalesce(sum(r.length_m), 0) / 1000 FROM section_public s JOIN road_sections r ON r.id = s.section_id
              WHERE s.trips_30d > 0)                                                          AS km_covered_30d,
            (SELECT coalesce(sum(length_m), 0) / 1000 FROM road_sections)                     AS km_network,
            (SELECT count(*) FROM discovered_roads WHERE status = 'confirmed')                AS discovered_confirmed,
            (SELECT count(*) FROM discovered_roads WHERE status = 'candidate')                AS discovered_candidate,
            (SELECT coalesce(sum(length_m), 0) / 1000 FROM discovered_roads WHERE status = 'confirmed') AS discovered_km,
            (SELECT trips FROM daily_activity WHERE day = current_date)                       AS trips_today,
            (SELECT km_driven FROM daily_activity WHERE day = current_date)                   AS km_today,
            (SELECT devices FROM daily_activity WHERE day = current_date)                     AS contributors_today",
    )
    .fetch_one(&st.pool)
    .await?;
    let mut con = st.valkey.clone();
    // Only stretches whose live reading is public (enough drivers on them).
    let vals: Vec<String> = redis::cmd("HVALS").arg("live:cur").query_async(&mut con).await.unwrap_or_default();
    let live_sections = vals.iter().filter(|v| parse_live(v).is_some()).count() as i64;
    Ok(Json(json!({
        "sections_with_data_30d": row.get::<i64, _>("sections_30d"),
        "km_covered_30d": row.get::<f64, _>("km_covered_30d").round(),
        "km_road_network": row.get::<f64, _>("km_network").round(),
        "discovered_roads": {
            "confirmed": row.get::<i64, _>("discovered_confirmed"),
            "candidates": row.get::<i64, _>("discovered_candidate"),
            "confirmed_km": (row.get::<f64, _>("discovered_km") * 10.0).round() / 10.0,
        },
        "today": {
            "trips": row.get::<Option<i32>, _>("trips_today").unwrap_or(0),
            "km_driven": row.get::<Option<f32>, _>("km_today").unwrap_or(0.0).round(),
            "contributors": row.get::<Option<i32>, _>("contributors_today").unwrap_or(0),
        },
        "live_sections": live_sections,
    })))
}

async fn section(State(st): St, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let Some(r) = sqlx::query(
        "SELECT r.id, r.way_id, r.highway, r.name, r.surface, r.oneway, r.length_m, r.expected_kmh,
                ST_AsGeoJSON(r.geom)::json AS geometry,
                s.trips_24h, s.trips_7d, s.trips_30d, s.typical_kmh, s.freeflow_kmh, s.offpeak_kmh,
                s.roughness, s.condition, s.slow_cause, s.last_seen, coalesce(s.busy, false) AS busy
         FROM road_sections r LEFT JOIN section_public s ON s.section_id = r.id
         WHERE r.id = $1",
    )
    .bind(id)
    .fetch_optional(&st.pool)
    .await?
    else {
        return Err(ApiError(StatusCode::NOT_FOUND, "section not found".into()));
    };

    // Speed profile through the day, for today's weekday. Hours with fewer than
    // MIN_PUBLIC_TRIPS trips are left out: "one trip most Tuesdays at 7" is a person's habit.
    let profile: Vec<Value> = sqlx::query(
        "SELECT hour, avg_kmh, trips FROM section_profile_public
         WHERE section_id = $1 AND dow = extract(dow FROM now() AT TIME ZONE 'UTC') AND trips >= $2 ORDER BY hour",
    )
    .bind(id)
    .bind(MIN_PUBLIC_TRIPS)
    .fetch_all(&st.pool)
    .await?
    .iter()
    .map(|p| json!({ "hour": p.get::<i16, _>("hour"), "avg_kmh": r1(p.get::<f32, _>("avg_kmh")), "trips": p.get::<i32, _>("trips") }))
    .collect();

    // Last 24 hours, hour by hour, straight from the readings: busy roads only.
    let busy: bool = r.get("busy");
    let recent: Vec<Value> = if !busy { Vec::new() } else { sqlx::query(
        "SELECT date_trunc('hour', time) AS bucket, avg(speed_kmh)::real AS avg_kmh, count(*)::int AS trips
         FROM section_obs
         WHERE section_id = $1 AND time > now() - INTERVAL '24 hours' AND trusted
         GROUP BY 1 HAVING count(*) >= $2 ORDER BY 1",
    )
    .bind(id)
    .bind(MIN_PUBLIC_TRIPS as i64)
    .fetch_all(&st.pool)
    .await?
    .iter()
    .map(|p| {
        json!({
            "hour": p.get::<chrono::DateTime<chrono::Utc>, _>("bucket").to_rfc3339(),
            "avg_kmh": r1(p.get::<f32, _>("avg_kmh")),
            "trips": p.get::<i32, _>("trips"),
        })
    })
    .collect() };

    let mut con = st.valkey.clone();
    let live: Option<String> = redis::cmd("HGET").arg("live:cur").arg(id).query_async(&mut con).await.unwrap_or(None);

    Ok(Json(json!({
        "id": r.get::<i64, _>("id"),
        "osm_way_id": r.get::<i64, _>("way_id"),
        "name": r.get::<Option<String>, _>("name"),
        "highway": r.get::<String, _>("highway"),
        "surface": r.get::<Option<String>, _>("surface"),
        "oneway": r.get::<bool, _>("oneway"),
        "length_m": r.get::<f32, _>("length_m").round(),
        "expected_kmh": r.get::<f32, _>("expected_kmh"),
        "geometry": r.get::<Value, _>("geometry"),
        "stats": {
            // null = fewer than MIN_PUBLIC_TRIPS
            "trips_24h": public_count(r.get::<Option<i32>, _>("trips_24h")),
            "trips_7d": r.get::<Option<i32>, _>("trips_7d").unwrap_or(0),
            "trips_30d": r.get::<Option<i32>, _>("trips_30d").unwrap_or(0),
            "typical_kmh": r1o(r.get::<Option<f32>, _>("typical_kmh")),
            "freeflow_kmh": r1o(r.get::<Option<f32>, _>("freeflow_kmh")),
            "offpeak_kmh": r1o(r.get::<Option<f32>, _>("offpeak_kmh")),
            "roughness": r1o(r.get::<Option<f32>, _>("roughness")),
            "condition": r.get::<Option<String>, _>("condition").unwrap_or_else(|| "unknown".into()),
            "slow_cause": r.get::<Option<String>, _>("slow_cause"),
            "last_driven_day": last_driven_day(r.get("last_seen"), busy),
            // Quiet roads' figures are updated once a day, busy roads' every minute.
            "updated_daily": !busy,
        },
        "live": live.as_deref().and_then(parse_live),
        "profile_today": profile,
        "last_24h": recent,
    })))
}

async fn discovered(State(st): St, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let Some(r) = sqlx::query(
        "SELECT id, status, contributors, trips, avg_kmh, roughness, length_m, first_seen, last_seen,
                access, car_contributors, small_contributors, promoted_at IS NOT NULL AS routable,
                ST_AsGeoJSON(geom)::json AS geometry
         FROM discovered_roads WHERE id = $1 AND status = 'confirmed'",
    )
    .bind(id)
    .fetch_optional(&st.pool)
    .await?
    else {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    };
    Ok(Json(json!({
        "id": r.get::<i64, _>("id"),
        "status": r.get::<String, _>("status"),
        "contributors": r.get::<i32, _>("contributors"),
        "trips": r.get::<i32, _>("trips"),
        "avg_kmh": r1o(r.get::<Option<f32>, _>("avg_kmh")),
        "roughness": r1o(r.get::<Option<f32>, _>("roughness")),
        "length_m": r.get::<f32, _>("length_m").round(),
        "first_seen_day": r.get::<chrono::DateTime<chrono::Utc>, _>("first_seen").date_naive().to_string(),
        "last_driven_day": discovered_last_day(&r),
        // "motorbike": so far only motorbikes and tricycles used it; not offered to cars.
        "access": r.get::<String, _>("access"),
        "car_drivers": r.get::<i32, _>("car_contributors"),
        "bike_drivers": r.get::<i32, _>("small_contributors"),
        "routable": r.get::<bool, _>("routable"),
        "geometry": r.get::<Value, _>("geometry"),
    })))
}

/// Day-level only, and only once BUSY_DRIVERS_7D different drivers have used the new road.
fn discovered_last_day(r: &sqlx::postgres::PgRow) -> Option<String> {
    let drivers = r.get::<i32, _>("contributors") as i64;
    (drivers >= BUSY_DRIVERS_7D).then(|| r.get::<chrono::DateTime<chrono::Utc>, _>("last_seen").date_naive().to_string())
}

/// Live speeds for every section in a viewport: GEOSEARCH on midpoints + one HMGET.
async fn live_in_bbox(st: &AppState, b: [f64; 4]) -> ApiResult<Vec<(i64, Live)>> {
    let mut con = st.valkey.clone();
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let w_km = rp_common::geo::haversine(cy, b[0], cy, b[2]) / 1000.0;
    let h_km = rp_common::geo::haversine(b[1], cx, b[3], cx) / 1000.0;
    let ids: Vec<String> = redis::cmd("GEOSEARCH")
        .arg("live:geo").arg("FROMLONLAT").arg(cx).arg(cy)
        .arg("BYBOX").arg(w_km.max(0.1)).arg(h_km.max(0.1)).arg("km")
        .arg("COUNT").arg(50_000)
        .query_async(&mut con)
        .await?;
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let vals: Vec<Option<String>> = redis::cmd("HMGET").arg("live:cur").arg(&ids).query_async(&mut con).await?;
    Ok(ids
        .iter()
        .zip(vals)
        .filter_map(|(id, v)| Some((id.parse().ok()?, parse_live(v.as_deref()?)?)))
        .collect())
}

#[derive(Deserialize)]
struct BboxQuery {
    bbox: String,
    min_trips: Option<i32>,
}

async fn live(State(st): St, Query(q): Query<BboxQuery>) -> ApiResult<Json<Value>> {
    let b = parse_bbox(&q.bbox)?;
    let items: Vec<Value> = live_in_bbox(&st, b)
        .await?
        .into_iter()
        .map(|(id, l)| json!({ "id": id, "kmh": l.kmh, "n": l.n, "ts": l.ts }))
        .collect();
    Ok(Json(json!({ "sections": items })))
}

async fn live_ws(State(st): St, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| live_socket(st, socket))
}

#[derive(Deserialize)]
struct WsSub {
    bbox: [f64; 4],
}

async fn live_socket(st: Arc<AppState>, socket: WebSocket) {
    let (mut tx, mut rx) = socket.split();
    let mut updates = st.live_tx.subscribe();
    let mut bbox: Option<[f64; 4]> = None;
    loop {
        tokio::select! {
            msg = rx.next() => {
                match msg {
                    Some(Ok(WsMessage::Text(t))) => {
                        if let Ok(sub) = serde_json::from_str::<WsSub>(&t) {
                            bbox = Some(sub.bbox);
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            up = updates.recv() => {
                let batch = match up {
                    Ok(b) => b,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                let Some(b) = bbox else { continue };
                let inside: Vec<Value> = batch.iter()
                    .filter(|u| u.drivers >= MIN_LIVE_DRIVERS)
                    .filter(|u| (u.lon as f64) >= b[0] && (u.lon as f64) <= b[2] && (u.lat as f64) >= b[1] && (u.lat as f64) <= b[3])
                    .map(|u| json!({ "id": u.id, "kmh": r1(u.kmh), "n": u.n, "ts": u.ts }))
                    .collect();
                if !inside.is_empty() && tx.send(WsMessage::Text(Value::Array(inside).to_string().into())).await.is_err() {
                    break;
                }
            }
        }
    }
}

async fn require_partner_key(State(st): St, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|k| st.partner_keys.contains(k));
    if !ok {
        return ApiError(StatusCode::UNAUTHORIZED, "missing or invalid X-API-Key".into()).into_response();
    }
    next.run(req).await
}

async fn partner_roads(State(st): St, Query(q): Query<BboxQuery>) -> ApiResult<Json<Value>> {
    let b = parse_bbox(&q.bbox)?;
    let rows = sqlx::query(
        "SELECT r.id, r.name, r.highway, r.length_m, r.expected_kmh, ST_AsGeoJSON(r.geom, 6)::json AS geometry,
                s.trips_7d, s.trips_30d, s.typical_kmh, s.freeflow_kmh, s.condition, s.slow_cause, s.roughness, s.last_seen, s.busy
         FROM road_sections r JOIN section_public s ON s.section_id = r.id
         WHERE r.geom && ST_MakeEnvelope($1, $2, $3, $4, 4326) AND s.trips_30d >= $5
         LIMIT 100000",
    )
    .bind(b[0]).bind(b[1]).bind(b[2]).bind(b[3])
    .bind(q.min_trips.unwrap_or(1))
    .fetch_all(&st.pool)
    .await?;
    let live: std::collections::HashMap<i64, Live> = live_in_bbox(&st, b).await?.into_iter().collect();
    let features: Vec<Value> = rows
        .iter()
        .map(|r| {
            let id: i64 = r.get("id");
            let usual = r.get::<Option<f32>, _>("typical_kmh").unwrap_or(r.get::<f32, _>("expected_kmh")) as f64;
            // A lone slow reading isn't passed on as live traffic until a second trip agrees.
            let live = live.get(&id).filter(|l| l.trusted(usual, false).is_some());
            json!({
                "type": "Feature",
                "id": id,
                "geometry": r.get::<Value, _>("geometry"),
                "properties": {
                    "name": r.get::<Option<String>, _>("name"),
                    "highway": r.get::<String, _>("highway"),
                    "length_m": r.get::<f32, _>("length_m").round(),
                    "expected_kmh": r.get::<f32, _>("expected_kmh"),
                    "trips_7d": r.get::<i32, _>("trips_7d"),
                    "trips_30d": r.get::<i32, _>("trips_30d"),
                    "typical_kmh": r1o(r.get::<Option<f32>, _>("typical_kmh")),
                    "freeflow_kmh": r1o(r.get::<Option<f32>, _>("freeflow_kmh")),
                    "condition": r.get::<String, _>("condition"),
                    "slow_cause": r.get::<Option<String>, _>("slow_cause"),
                    "roughness": r1o(r.get::<Option<f32>, _>("roughness")),
                    "last_driven_day": last_driven_day(r.get("last_seen"), r.get("busy")),
                    "live": live,
                }
            })
        })
        .collect();
    Ok(Json(json!({ "type": "FeatureCollection", "features": features })))
}

async fn partner_discovered(State(st): St, Query(q): Query<BboxQuery>) -> ApiResult<Json<Value>> {
    let b = parse_bbox(&q.bbox)?;
    let rows = sqlx::query(
        "SELECT id, status, contributors, trips, avg_kmh, roughness, length_m, first_seen, last_seen,
                ST_AsGeoJSON(geom, 6)::json AS geometry
         FROM discovered_roads WHERE geom && ST_MakeEnvelope($1, $2, $3, $4, 4326) AND status = 'confirmed' LIMIT 50000",
    )
    .bind(b[0]).bind(b[1]).bind(b[2]).bind(b[3])
    .fetch_all(&st.pool)
    .await?;
    let features: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "type": "Feature",
                "id": r.get::<i64, _>("id"),
                "geometry": r.get::<Value, _>("geometry"),
                "properties": {
                    "status": r.get::<String, _>("status"),
                    "contributors": r.get::<i32, _>("contributors"),
                    "trips": r.get::<i32, _>("trips"),
                    "avg_kmh": r1o(r.get::<Option<f32>, _>("avg_kmh")),
                    "roughness": r1o(r.get::<Option<f32>, _>("roughness")),
                    "length_m": r.get::<f32, _>("length_m").round(),
                    "first_seen_day": r.get::<chrono::DateTime<chrono::Utc>, _>("first_seen").date_naive().to_string(),
                    "last_driven_day": discovered_last_day(r),
                }
            })
        })
        .collect();
    Ok(Json(json!({ "type": "FeatureCollection", "features": features })))
}

#[derive(Deserialize)]
struct CompareReq {
    routes: Vec<RouteIn>,
    /// proto Vehicle enum: 0 = all, 1 car, 2 motorbike, 3 tricycle, 4 van/truck
    #[serde(default)]
    vehicle: i16,
    /// local hour (Ghana = UTC) for the ETA; default now
    hour: Option<i32>,
    /// history window in days; default 30
    days: Option<i32>,
}

#[derive(Deserialize)]
struct RouteIn {
    name: String,
    /// [[lon, lat], ...]
    coordinates: Vec<[f64; 2]>,
}

const VEHICLES: [&str; 5] = ["unknown", "car", "motorbike", "tricycle", "van_truck"];

/// Compare candidate routes using what contributors actually drove:
/// ETA from learned speeds (for the vehicle type and hour), and how many trips took each route.
async fn compare_routes(State(st): St, Json(req): Json<CompareReq>) -> ApiResult<Json<Value>> {
    if req.routes.is_empty() || req.routes.len() > 5 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "give 1 to 5 routes".into()));
    }
    let hour = req.hour.unwrap_or_else(|| chrono::Timelike::hour(&chrono::Utc::now()) as i32).clamp(0, 23);
    let days = req.days.unwrap_or(30).clamp(1, 365);
    let mut out = Vec::new();
    for r in &req.routes {
        if r.coordinates.len() < 2 || r.coordinates.len() > 5000 {
            return Err(ApiError(StatusCode::BAD_REQUEST, "each route needs 2 to 5000 points".into()));
        }
        let length_m = directions::line_length_m(&r.coordinates);
        let rows = directions::route_sections(&st.pool, &r.coordinates, days, req.vehicle, hour).await?;
        let secs_len: f64 = rows.iter().map(|s| s.length_m).sum();
        let data_len: f64 = rows.iter().filter(|s| s.learned_kmh().is_some()).map(|s| s.length_m).sum();
        let ids: Vec<i64> = rows.iter().map(|s| s.id).collect();
        // The first and last 300 m of every trip are dropped for privacy, so a trip "took this route"
        // if it covered 60% of the route's middle (or of the whole route, if it is short).
        // Very short sections (junction stubs) rarely get a reading of their own.
        let middle: Vec<i64> = rows
            .iter()
            .filter(|s| {
                let at = s.pos * length_m;
                s.length_m >= 50.0 && (length_m < 1200.0 || (at > 300.0 && at < length_m - 300.0))
            })
            .map(|s| s.id)
            .collect();
        let eta_s = directions::eta_s(length_m, &rows, |s| s.learned_kmh().unwrap_or(s.expected_kmh));

        let trips = sqlx::query(
            "WITH t AS (
                SELECT o.trip_key, max(o.vehicle) AS vehicle, count(DISTINCT o.section_id) AS hit
                FROM section_obs o
                -- Quiet roads: only trips from before their last daily update (see section_public).
                JOIN section_public sp ON sp.section_id = o.section_id
                WHERE o.section_id = ANY($1) AND o.time > now() - make_interval(days => $2) AND o.trusted
                  AND (sp.busy OR o.time < sp.updated_at)
                GROUP BY o.trip_key)
             SELECT vehicle, count(*)::int AS n FROM t WHERE hit >= greatest(1, ceil(0.6 * $3)) GROUP BY vehicle",
        )
        .bind(&middle)
        .bind(days)
        .bind(middle.len() as i32)
        .fetch_all(&st.pool)
        .await?;
        let mut by_vehicle = serde_json::Map::new();
        let mut total = 0;
        for t in &trips {
            let v = t.get::<i16, _>("vehicle").clamp(0, 4) as usize;
            let n = t.get::<i32, _>("n");
            total += n;
            // Fewer than 3 of a kind are left out: "one motorbike" can point at one person.
            if public_count(Some(n)).is_some() {
                by_vehicle.insert(VEHICLES[v].into(), json!(n));
            }
        }

        out.push(json!({
            "name": r.name,
            "length_m": length_m.round(),
            "eta_min": (eta_s / 60.0 * 10.0).round() / 10.0,
            "avg_kmh": ((length_m / eta_s) * 3.6 * 10.0).round() / 10.0,
            "sections": ids.len(),
            "data_coverage": if secs_len > 0.0 { ((data_len / secs_len) * 100.0).round() } else { 0.0 },
            "trips": { "total": public_count(Some(total)), "by_vehicle": by_vehicle },
        }));
    }
    Ok(Json(json!({ "hour": hour, "days": days, "vehicle": VEHICLES[req.vehicle.clamp(0, 4) as usize], "routes": out })))
}

#[tokio::main]
async fn main() -> Result<()> {
    rp_common::init_tracing();
    // JIT compilation adds ~0.8 s to spatial queries the planner thinks are costly; they run in
    // tens of milliseconds without it.
    let db_opts: sqlx::postgres::PgConnectOptions =
        env_or("DATABASE_URL", "postgres://roadpulse:roadpulse@localhost:5433/roadpulse").parse()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(32)
        .connect_with(db_opts.options([("jit", "off")]))
        .await?;
    let valkey = ConnectionManager::new(redis::Client::open(env_or("VALKEY_URL", "redis://localhost:6379"))?).await?;
    let nc = async_nats::ConnectOptions::new()
        .retry_on_initial_connect()
        .connect(env_or("NATS_URL", "nats://localhost:4222"))
        .await?;
    let partner_keys: HashSet<String> = env_or("PARTNER_API_KEYS", "")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    // One NATS subscription fans out to every websocket.
    let (live_tx, _) = broadcast::channel::<Arc<Vec<LiveUpdate>>>(1024);
    let fan = live_tx.clone();
    let mut sub = nc.subscribe(SUBJECT_LIVE).await?;
    tokio::spawn(async move {
        while let Some(m) = sub.next().await {
            if let Ok(v) = serde_json::from_slice::<Vec<LiveUpdate>>(&m.payload) {
                let _ = fan.send(Arc::new(v));
            }
        }
    });

    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(20)).build()?;
    let valhalla = env_or("VALHALLA_URL", "http://localhost:8002").trim_end_matches('/').to_string();
    let state = Arc::new(AppState { pool, valkey, live_tx, partner_keys, http, valhalla });
    let partner = Router::new()
        .route("/roads", get(partner_roads))
        .route("/discovered", get(partner_discovered))
        .layer(middleware::from_fn_with_state(state.clone(), require_partner_key));
    let app = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/v1/stats", get(stats))
        .route("/v1/sections/{id}", get(section))
        .route("/v1/discovered/{id}", get(discovered))
        .route("/v1/live", get(live))
        .route("/v1/live/ws", get(live_ws))
        .route("/v1/routes/compare", axum::routing::post(compare_routes))
        .route("/v1/search", get(search::search))
        .route("/v1/streets/{id}", get(search::street))
        .route("/v1/reverse", get(search::reverse))
        .route("/v1/directions", get(directions::directions))
        .nest("/v1/partner", partner)
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .with_state(state);

    let bind = env_or("BIND", "0.0.0.0:8081");
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    info!(%bind, "api listening");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn live_hidden_until_three_drivers() {
        assert!(parse_live("42.0,2,1700000000,0.0,0,2").is_none());
        assert!(parse_live("42.0,1,1700000000,0.0,0,1").is_none());
        let l = parse_live("42.0,3,1700000000,30.5,1,3").unwrap();
        assert_eq!((l.kmh, l.n, l.ts, l.moto_kmh, l.moto_n), (42.0, 3, 1700000000, Some(30.5), 1));
        // Older processors wrote no driver count: hidden.
        assert!(parse_live("42.0,5,1700000000,0.0,0").is_none());
        assert!(parse_live("42.0,5,1700000000").is_none());
    }

    #[test]
    fn small_counts_hidden() {
        assert_eq!(public_count(None), None);
        assert_eq!(public_count(Some(0)), None);
        assert_eq!(public_count(Some(2)), None);
        assert_eq!(public_count(Some(3)), Some(3));
    }

    #[test]
    fn last_driven_only_a_day_and_only_on_busy_roads() {
        let t = Some(chrono::Utc.with_ymd_and_hms(2026, 3, 4, 17, 45, 0).unwrap());
        assert_eq!(last_driven_day(t, false), None);
        assert_eq!(last_driven_day(t, true).as_deref(), Some("2026-03-04"));
        assert_eq!(last_driven_day(None, true), None);
    }
}
