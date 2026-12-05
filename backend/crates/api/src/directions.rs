//! Directions: Valhalla proposes up to three routes on the road network (including roads
//! learned from contributors); RoadPulse re-times each one with what drivers measured
//! (live speeds now, else usual speeds for that hour and vehicle) and orders them by that.

use crate::{parse_live, ApiError, ApiResult, AppState, Live, St};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::collections::HashMap;

/// Ways added by the learned-network tool have ids from here up.
const LEARNED_WAY_BASE: i64 = 4_000_000_000;
/// Live readings older than this are ignored.
const LIVE_MAX_AGE_S: i64 = 15 * 60;

/// A road section the route runs along, with what drivers measured on it.
pub struct RouteSec {
    pub id: i64,
    pub way_id: i64,
    pub length_m: f64,
    pub expected_kmh: f64,
    /// position of the section's middle along the route, 0..1
    pub pos: f64,
    /// average speed at this hour (+-1 h) for the vehicle type
    pub hour_kmh: Option<f64>,
    /// average speed at any hour for the vehicle type
    pub any_kmh: Option<f64>,
    /// clear-road speed: learned when there are enough trips, else the road class
    pub ref_kmh: f64,
    pub geometry: Option<Value>,
}

impl RouteSec {
    pub fn learned_kmh(&self) -> Option<f64> {
        self.hour_kmh.or(self.any_kmh)
    }
}

/// Sections a route runs along (most of the section within 12 m of the route), in route order.
pub async fn route_sections(
    pool: &PgPool,
    coords: &[[f64; 2]],
    days: i32,
    vehicle: i16,
    hour: i32,
    with_geometry: bool,
) -> Result<Vec<RouteSec>, sqlx::Error> {
    let geojson = json!({ "type": "LineString", "coordinates": coords }).to_string();
    let rows = sqlx::query(
        "WITH r AS (
            -- 12 m corridor. Ghana lies between 4.5 and 11.2 N, where a degree of longitude is
            -- 98-99.7% of a degree of latitude, so a buffer in degrees is close enough and far
            -- cheaper than a geography buffer.
            SELECT g, ST_Buffer(g, 0.000108, 'quad_segs=2') AS buf
            FROM (SELECT ST_SetSRID(ST_GeomFromGeoJSON($1), 4326) AS g) x
         ),
         -- Small pieces of the 12 m corridor keep index lookups tight on long routes.
         pieces AS (SELECT ST_Subdivide(buf, 48) AS p FROM r),
         -- A section counts if 2 of 3 points along it (20%, 50%, 80%) are inside the corridor.
         cand AS (
            SELECT s.id, s.way_id, s.length_m, s.expected_kmh, s.geom,
                   sum(ST_Intersects(ST_LineInterpolatePoint(s.geom, 0.2), pieces.p)::int
                     + ST_Intersects(ST_LineInterpolatePoint(s.geom, 0.5), pieces.p)::int
                     + ST_Intersects(ST_LineInterpolatePoint(s.geom, 0.8), pieces.p)::int) AS hits
            FROM pieces JOIN road_sections s ON s.geom && pieces.p
            GROUP BY s.id
         ),
         secs AS (
            SELECT cand.id, cand.way_id, cand.length_m, cand.expected_kmh, cand.geom,
                   ST_LineLocatePoint(r.g, ST_LineInterpolatePoint(cand.geom, 0.5)) AS pos
            FROM cand, r WHERE cand.hits >= 2
         ),
         obs AS (
            SELECT o.section_id, o.speed_kmh, extract(hour FROM o.time)::int AS h
            FROM section_obs o JOIN secs ON secs.id = o.section_id
            WHERE o.time > now() - make_interval(days => $2) AND ($3 = 0 OR o.vehicle = $3)
         ),
         agg AS (
            SELECT section_id,
                   avg(speed_kmh) FILTER (WHERE least(abs(h - $4), 24 - abs(h - $4)) <= 1)::float8 AS hour_kmh,
                   avg(speed_kmh)::float8 AS any_kmh
            FROM obs GROUP BY section_id
         )
         SELECT secs.id, secs.way_id, secs.length_m, secs.expected_kmh, secs.pos, agg.hour_kmh, agg.any_kmh,
                coalesce(CASE WHEN t.trips_30d >= 5 THEN t.freeflow_kmh END, secs.expected_kmh)::float8 AS ref_kmh,
                CASE WHEN $5 THEN ST_AsGeoJSON(secs.geom, 6)::json END AS geometry
         FROM secs
         LEFT JOIN agg ON agg.section_id = secs.id
         LEFT JOIN section_stats t ON t.section_id = secs.id
         ORDER BY secs.pos",
    )
    .bind(&geojson)
    .bind(days)
    .bind(vehicle)
    .bind(hour)
    .bind(with_geometry)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| RouteSec {
            id: r.get("id"),
            way_id: r.get("way_id"),
            length_m: r.get::<f32, _>("length_m") as f64,
            expected_kmh: r.get::<f32, _>("expected_kmh") as f64,
            pos: r.get("pos"),
            hour_kmh: r.get("hour_kmh"),
            any_kmh: r.get("any_kmh"),
            ref_kmh: r.get::<f64, _>("ref_kmh").max(5.0),
            geometry: r.get("geometry"),
        })
        .collect())
}

pub fn line_length_m(coords: &[[f64; 2]]) -> f64 {
    let pts: Vec<(f64, f64)> = coords.iter().map(|c| (c[0], c[1])).collect();
    rp_common::geo::line_length(&pts)
}

/// Travel time for a route: each section at its speed, parts with no section (car parks,
/// private roads) at the route's average speed.
pub fn eta_s(route_len: f64, secs: &[RouteSec], speed: impl Fn(&RouteSec) -> f64) -> f64 {
    let (mut t, mut len) = (0.0, 0.0);
    for s in secs {
        t += s.length_m / (speed(s).max(3.0) / 3.6);
        len += s.length_m;
    }
    let avg_ms = if t > 0.0 { len / t } else { 30.0 / 3.6 };
    t + (route_len - len).max(0.0) / avg_ms
}

#[derive(Deserialize)]
pub struct DirQ {
    /// "lon,lat"
    from: String,
    to: String,
    /// car (default) | motorbike
    vehicle: Option<String>,
    /// leave at this hour (0-23, Ghana time). Default: now, using live traffic.
    hour: Option<i32>,
}

fn parse_point(s: &str) -> ApiResult<[f64; 2]> {
    let v: Vec<f64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    // Ghana and a margin around it.
    if v.len() != 2 || !(-6.0..=4.0).contains(&v[0]) || !(3.0..=13.0).contains(&v[1]) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "points must be lon,lat in Ghana".into(),
        ));
    }
    Ok([v[0], v[1]])
}

/// Google-style encoded polyline with 6 decimal places (Valhalla's shape format).
fn decode_polyline6(s: &str) -> Vec<[f64; 2]> {
    let (mut out, mut lat, mut lon) = (Vec::new(), 0i64, 0i64);
    let b = s.as_bytes();
    let mut i = 0;
    let next = |i: &mut usize| -> Option<i64> {
        let (mut shift, mut result) = (0, 0i64);
        loop {
            let c = (*b.get(*i)? as i64) - 63;
            *i += 1;
            result |= (c & 0x1f) << shift;
            shift += 5;
            if c < 0x20 {
                break;
            }
        }
        Some(if result & 1 != 0 {
            !(result >> 1)
        } else {
            result >> 1
        })
    };
    while i < b.len() {
        let (Some(dlat), Some(dlon)) = (next(&mut i), next(&mut i)) else {
            break;
        };
        lat += dlat;
        lon += dlon;
        out.push([lon as f64 / 1e6, lat as f64 / 1e6]);
    }
    out
}

fn level(ratio: f64) -> &'static str {
    if ratio >= 0.75 {
        "flowing"
    } else if ratio >= 0.5 {
        "slow"
    } else if ratio >= 0.25 {
        "heavy"
    } else {
        "standstill"
    }
}

/// GET /v1/directions?from=lon,lat&to=lon,lat&vehicle=car|motorbike&hour=8
pub async fn directions(State(st): St, Query(q): Query<DirQ>) -> ApiResult<Json<Value>> {
    let (from, to) = (parse_point(&q.from)?, parse_point(&q.to)?);
    let (vehicle, costing, vname) = match q.vehicle.as_deref() {
        Some("motorbike") | Some("motorcycle") => (2i16, "motorcycle", "motorbike"),
        _ => (1i16, "auto", "car"),
    };
    let now_hour = chrono::Timelike::hour(&chrono::Utc::now()) as i32;
    let use_live = q.hour.is_none();
    let hour = q.hour.unwrap_or(now_hour).clamp(0, 23);

    let body = json!({
        "locations": [{ "lon": from[0], "lat": from[1] }, { "lon": to[0], "lat": to[1] }],
        "costing": costing,
        "alternates": 2,
        "directions_options": { "units": "kilometers" },
    });
    let resp = st
        .http
        .post(format!("{}/route", st.valhalla))
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let v: Value = resp.json().await?;
    if !status.is_success() {
        let msg = v["error"].as_str().unwrap_or("no route");
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("No route found: {msg}"),
        ));
    }
    let mut trips = vec![v["trip"].clone()];
    if let Some(alts) = v["alternates"].as_array() {
        trips.extend(alts.iter().map(|a| a["trip"].clone()));
    }

    let evals = futures::future::join_all(
        trips
            .iter()
            .map(|t| evaluate(&st, t, vehicle, hour, use_live)),
    )
    .await;
    let mut routes = Vec::new();
    for r in evals {
        if let Some(v) = r? {
            routes.push(v);
        }
    }
    if routes.is_empty() {
        return Err(ApiError(StatusCode::NOT_FOUND, "No route found".into()));
    }
    routes.sort_by(|a, b| {
        a["eta_min"]
            .as_f64()
            .unwrap_or(f64::MAX)
            .total_cmp(&b["eta_min"].as_f64().unwrap_or(f64::MAX))
    });
    Ok(Json(
        json!({ "vehicle": vname, "hour": hour, "live": use_live, "routes": routes }),
    ))
}

/// Time one Valhalla route with what drivers measured.
async fn evaluate(
    st: &AppState,
    trip: &Value,
    vehicle: i16,
    hour: i32,
    use_live: bool,
) -> ApiResult<Option<Value>> {
    let Some(leg) = trip["legs"].get(0) else {
        return Ok(None);
    };
    let coords = decode_polyline6(leg["shape"].as_str().unwrap_or(""));
    if coords.len() < 2 {
        return Ok(None);
    }
    let now = chrono::Utc::now().timestamp();
    let mut con = st.valkey.clone();
    let len = line_length_m(&coords);
    let secs = route_sections(&st.pool, &coords, 30, vehicle, hour, true).await?;

    // Live speeds for these sections.
    let mut live: HashMap<i64, Live> = HashMap::new();
    if use_live && !secs.is_empty() {
        let ids: Vec<i64> = secs.iter().map(|s| s.id).collect();
        let vals: Vec<Option<String>> = redis::cmd("HMGET")
            .arg("live:cur")
            .arg(&ids)
            .query_async(&mut con)
            .await
            .unwrap_or_default();
        for (id, v) in ids.iter().zip(vals) {
            if let Some(l) = v
                .as_deref()
                .and_then(parse_live)
                .filter(|l| now - l.ts <= LIVE_MAX_AGE_S)
            {
                live.insert(*id, l);
            }
        }
    }
    let usual = |s: &RouteSec| s.learned_kmh().unwrap_or(s.expected_kmh);
    let current = |s: &RouteSec| live.get(&s.id).map(|l| l.kmh).unwrap_or_else(|| usual(s));
    let eta = eta_s(len, &secs, current);
    let eta_usual = eta_s(len, &secs, usual);

    // Traffic-coloured pieces: one MultiLineString per level.
    let mut pieces: HashMap<&str, Vec<Value>> = HashMap::new();
    let (mut measured_m, mut learned_road_m, mut live_m, mut secs_m) = (0.0, 0.0, 0.0, 0.0);
    for s in &secs {
        secs_m += s.length_m;
        let has_live = live.contains_key(&s.id);
        let has_data = has_live || s.learned_kmh().is_some();
        if has_data {
            measured_m += s.length_m;
        }
        if has_live {
            live_m += s.length_m;
        }
        if s.way_id >= LEARNED_WAY_BASE {
            learned_road_m += s.length_m;
        }
        let lv = if has_data {
            level(current(s) / s.ref_kmh)
        } else {
            "unknown"
        };
        if let Some(g) = &s.geometry {
            pieces.entry(lv).or_default().push(g["coordinates"].clone());
        }
    }

    let maneuvers = leg["maneuvers"].as_array().cloned().unwrap_or_default();
    let steps: Vec<Value> = maneuvers
        .iter()
        .map(|m| {
            let at = m["begin_shape_index"]
                .as_u64()
                .and_then(|i| coords.get(i as usize))
                .copied();
            json!({
                "text": m["instruction"],
                "length_m": (m["length"].as_f64().unwrap_or(0.0) * 1000.0).round(),
                "type": m["type"],
                "at": at,
            })
        })
        .collect();
    // "Via": the street names the route spends most distance on.
    let mut by_name: HashMap<String, f64> = HashMap::new();
    for m in &maneuvers {
        if let Some(n) = m["street_names"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|n| n.as_str())
        {
            *by_name.entry(n.to_string()).or_default() += m["length"].as_f64().unwrap_or(0.0);
        }
    }
    let mut via: Vec<(String, f64)> = by_name.into_iter().collect();
    via.sort_by(|a, b| b.1.total_cmp(&a.1));

    Ok(Some(json!({
        "eta_min": (eta / 60.0 * 10.0).round() / 10.0,
        "usual_min": (eta_usual / 60.0 * 10.0).round() / 10.0,
        "map_estimate_min": (trip["summary"]["time"].as_f64().unwrap_or(0.0) / 60.0 * 10.0).round() / 10.0,
        "length_m": len.round(),
        "via": via.iter().take(2).map(|v| &v.0).collect::<Vec<_>>(),
        "data_coverage": if secs_m > 0.0 { (measured_m / secs_m * 100.0).round() } else { 0.0 },
        "live_coverage": if secs_m > 0.0 { (live_m / secs_m * 100.0).round() } else { 0.0 },
        "learned_road_m": learned_road_m.round(),
        "geometry": { "type": "LineString", "coordinates": coords },
        "traffic": pieces.into_iter().map(|(lv, lines)| json!({ "level": lv, "lines": lines })).collect::<Vec<_>>(),
        "steps": steps,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_polyline6() {
        // Two points: (lat 5.3, lon -2.0) and (lat 5.3001, lon -1.9999), encoded with precision 6.
        fn enc(v: i64, out: &mut String) {
            let mut v = if v < 0 { !(v << 1) } else { v << 1 };
            while v >= 0x20 {
                out.push(((0x20 | (v & 0x1f)) + 63) as u8 as char);
                v >>= 5;
            }
            out.push((v + 63) as u8 as char);
        }
        let mut s = String::new();
        for d in [5_300_000, -2_000_000, 100, 100] {
            enc(d, &mut s);
        }
        let pts = decode_polyline6(&s);
        assert_eq!(pts.len(), 2);
        assert!((pts[0][0] + 2.0).abs() < 1e-9 && (pts[0][1] - 5.3).abs() < 1e-9);
        assert!((pts[1][0] + 1.9999).abs() < 1e-9 && (pts[1][1] - 5.3001).abs() < 1e-9);
    }

    #[test]
    fn eta_fills_gaps_at_average_speed() {
        let s = RouteSec {
            id: 1,
            way_id: 1,
            length_m: 1000.0,
            expected_kmh: 36.0,
            pos: 0.5,
            hour_kmh: None,
            any_kmh: None,
            ref_kmh: 36.0,
            geometry: None,
        };
        // 1 km at 36 km/h = 100 s, plus 1 km with no section at the same average speed.
        assert!((eta_s(2000.0, &[s], |s| s.expected_kmh) - 200.0).abs() < 1e-6);
    }
}
