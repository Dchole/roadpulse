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
    /// median speed at this hour (+-1 h) for the vehicle type
    pub hour_kmh: Option<f64>,
    /// median speed at any hour for the vehicle type
    pub any_kmh: Option<f64>,
    /// clear-road speed: learned when there are enough trips, else the road class
    pub ref_kmh: f64,
    /// where the section starts and ends along the route, 0..1 (fraction of the route's length in degrees)
    pub a: f64,
    pub b: f64,
}

impl RouteSec {
    pub fn learned_kmh(&self) -> Option<f64> {
        self.hour_kmh.or(self.any_kmh)
    }
}

/// Sections a route runs along (most of the section within 12 m of the route and running the
/// same way), in route order.
pub async fn route_sections(
    pool: &PgPool,
    coords: &[[f64; 2]],
    days: i32,
    vehicle: i16,
    hour: i32,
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
            SELECT id, way_id, length_m, expected_kmh,
                   ST_X(ST_StartPoint(geom)) AS x0, ST_Y(ST_StartPoint(geom)) AS y0,
                   ST_X(ST_EndPoint(geom)) AS x1, ST_Y(ST_EndPoint(geom)) AS y1
            FROM cand WHERE hits >= 2
         ),
         obs AS (
            SELECT o.section_id, o.speed_kmh, extract(hour FROM o.time)::int AS h
            FROM section_obs o JOIN secs ON secs.id = o.section_id
            -- What the public may see: on quiet roads only readings from before their last daily
            -- update, so a route's times can't show that someone just drove one.
            JOIN section_public sp ON sp.section_id = o.section_id
            WHERE o.time > now() - make_interval(days => $2) AND o.trusted
              AND (sp.busy OR o.time < sp.updated_at) AND ($3 = 0 OR o.vehicle = $3)
         ),
         agg AS (
            SELECT section_id,
                   -- Medians: one odd trip can't drag them down.
                   (percentile_cont(0.5) WITHIN GROUP (ORDER BY speed_kmh)
                        FILTER (WHERE least(abs(h - $4), 24 - abs(h - $4)) <= 1))::float8 AS hour_kmh,
                   (percentile_cont(0.5) WITHIN GROUP (ORDER BY speed_kmh))::float8 AS any_kmh
            FROM obs GROUP BY section_id
         )
         SELECT secs.*, agg.hour_kmh, agg.any_kmh,
                coalesce(CASE WHEN t.trips_30d >= 5 THEN t.freeflow_kmh END, secs.expected_kmh)::float8 AS ref_kmh
         FROM secs
         LEFT JOIN agg ON agg.section_id = secs.id
         LEFT JOIN section_public t ON t.section_id = secs.id",
    )
    .bind(&geojson)
    .bind(days)
    .bind(vehicle)
    .bind(hour)
    .fetch_all(pool)
    .await?;
    // Where each section's ends fall along the route. It must run along the route: a short side
    // street crossing it fits inside the corridor too, but its ends land at almost the same place.
    let geom = RouteGeom::new(coords);
    let route_m = line_length_m(coords);
    let mut out: Vec<RouteSec> = rows
        .iter()
        .filter_map(|r| {
            let length_m = r.get::<f32, _>("length_m") as f64;
            let p0 = geom.locate([r.get("x0"), r.get("y0")]);
            let p1 = geom.locate([r.get("x1"), r.get("y1")]);
            if (p1 - p0).abs() * route_m < 0.5 * length_m {
                return None;
            }
            Some(RouteSec {
                id: r.get("id"),
                way_id: r.get("way_id"),
                length_m,
                expected_kmh: r.get::<f32, _>("expected_kmh") as f64,
                pos: (p0 + p1) / 2.0,
                hour_kmh: r.get("hour_kmh"),
                any_kmh: r.get("any_kmh"),
                ref_kmh: r.get::<f64, _>("ref_kmh").max(5.0),
                a: p0.min(p1),
                b: p0.max(p1),
            })
        })
        .collect();
    out.sort_by(|x, y| x.pos.total_cmp(&y.pos));
    Ok(out)
}

pub fn line_length_m(coords: &[[f64; 2]]) -> f64 {
    let pts: Vec<(f64, f64)> = coords.iter().map(|c| (c[0], c[1])).collect();
    rp_common::geo::line_length(&pts)
}

/// A route's shape for fast lookups: where a point falls along it (as a fraction of its length,
/// planar in degrees) and the piece between two fractions. Segments are indexed in a grid of
/// ~110 m cells, so both are cheap even on a 300 km route.
pub struct RouteGeom<'a> {
    coords: &'a [[f64; 2]],
    cum: Vec<f64>,
    grid: HashMap<(i32, i32), Vec<usize>>,
}

const CELL: f64 = 0.001;

fn cell(p: [f64; 2]) -> (i32, i32) {
    ((p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32)
}

impl<'a> RouteGeom<'a> {
    pub fn new(coords: &'a [[f64; 2]]) -> Self {
        let mut cum = Vec::with_capacity(coords.len());
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        let mut d = 0.0;
        for (i, c) in coords.iter().enumerate() {
            if i > 0 {
                let p = coords[i - 1];
                d += ((c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2)).sqrt();
                // segment i-1 .. i, in every cell its bounding box touches
                let (a, b) = (cell(p), cell(*c));
                for x in a.0.min(b.0)..=a.0.max(b.0) {
                    for y in a.1.min(b.1)..=a.1.max(b.1) {
                        grid.entry((x, y)).or_default().push(i - 1);
                    }
                }
            }
            cum.push(d);
        }
        Self { coords, cum, grid }
    }

    fn total(&self) -> f64 {
        *self.cum.last().unwrap_or(&0.0)
    }

    /// Closest point on segment i to p: (squared distance, distance along the route).
    fn project(&self, i: usize, p: [f64; 2]) -> (f64, f64) {
        let (a, b) = (self.coords[i], self.coords[i + 1]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l2 = dx * dx + dy * dy;
        let t = if l2 > 0.0 {
            (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (qx, qy) = (a[0] + dx * t, a[1] + dy * t);
        (
            (p[0] - qx).powi(2) + (p[1] - qy).powi(2),
            self.cum[i] + t * l2.sqrt(),
        )
    }

    /// Fraction of the route's length at the point closest to p.
    pub fn locate(&self, p: [f64; 2]) -> f64 {
        let total = self.total();
        if self.coords.len() < 2 || total <= 0.0 {
            return 0.0;
        }
        let c = cell(p);
        let mut best: Option<(f64, f64)> = None;
        // Look in widening rings of cells; the nearest segment is found once a ring has a hit
        // and the next ring is checked too (a segment in it can still be closer).
        let mut found_at = None;
        for r in 0..=20 {
            for x in c.0 - r..=c.0 + r {
                for y in c.1 - r..=c.1 + r {
                    if (x - c.0).abs() != r && (y - c.1).abs() != r {
                        continue;
                    }
                    for &i in self.grid.get(&(x, y)).into_iter().flatten() {
                        let pr = self.project(i, p);
                        if best.map_or(true, |b| pr.0 < b.0) {
                            best = Some(pr);
                        }
                    }
                }
            }
            match (best, found_at) {
                (Some(_), None) => found_at = Some(r),
                (Some(_), Some(f)) if r > f => break,
                _ => {}
            }
        }
        let best = best.unwrap_or_else(|| {
            (0..self.coords.len() - 1)
                .map(|i| self.project(i, p))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap()
        });
        best.1 / total
    }

    fn point_at(&self, dist: f64) -> (usize, [f64; 2]) {
        let i = self
            .cum
            .partition_point(|&c| c < dist)
            .clamp(1, self.coords.len() - 1);
        let (d0, d1) = (self.cum[i - 1], self.cum[i]);
        let t = if d1 > d0 {
            ((dist - d0) / (d1 - d0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (p, q) = (self.coords[i - 1], self.coords[i]);
        (i, [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t])
    }

    /// The part of the route between fractions `a` and `b` (a <= b).
    pub fn piece(&self, a: f64, b: f64) -> Vec<[f64; 2]> {
        let total = self.total();
        if self.coords.len() < 2 || total <= 0.0 {
            return vec![];
        }
        let (ia, pa) = self.point_at(a.clamp(0.0, 1.0) * total);
        let (ib, pb) = self.point_at(b.clamp(0.0, 1.0) * total);
        let mut out = vec![pa];
        out.extend_from_slice(&self.coords[ia..ib]);
        out.push(pb);
        out.iter()
            .map(|c| [(c[0] * 1e6).round() / 1e6, (c[1] * 1e6).round() / 1e6])
            .collect()
    }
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
    let secs = route_sections(&st.pool, &coords, 30, vehicle, hour).await?;
    let cutter = RouteGeom::new(&coords);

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
    let motorbike = vehicle == 2;
    let live_kmh = |s: &RouteSec| live.get(&s.id).and_then(|l| l.trusted(usual(s), motorbike));
    let current = |s: &RouteSec| live_kmh(s).unwrap_or_else(|| usual(s));
    let eta = eta_s(len, &secs, current);
    let eta_usual = eta_s(len, &secs, usual);

    // Traffic-coloured pieces: one MultiLineString per level.
    let mut pieces: HashMap<&str, Vec<Value>> = HashMap::new();
    let mut runs: Vec<(&str, f64, f64)> = Vec::new();
    let (mut measured_m, mut learned_road_m, mut live_m, mut secs_m) = (0.0, 0.0, 0.0, 0.0);
    for s in &secs {
        secs_m += s.length_m;
        let has_live = live_kmh(s).is_some();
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
        // Neighbouring sections at the same level become one piece.
        match runs.last_mut() {
            Some(run) if run.0 == lv && s.a <= run.2 + 1e-4 => run.2 = run.2.max(s.b),
            _ => runs.push((lv, s.a, s.b)),
        }
    }
    for (lv, a, b) in runs {
        let piece = cutter.piece(a, b);
        if piece.len() >= 2 {
            pieces.entry(lv).or_default().push(json!(piece));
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
            a: 0.0,
            b: 1.0,
        };
        // 1 km at 36 km/h = 100 s, plus 1 km with no section at the same average speed.
        assert!((eta_s(2000.0, &[s], |s| s.expected_kmh) - 200.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod cutter_tests {
    use super::RouteGeom;

    #[test]
    fn cuts_between_fractions() {
        let line = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
        let c = RouteGeom::new(&line);
        // Halfway along the first leg to halfway up the second.
        assert_eq!(
            c.piece(0.25, 0.75),
            vec![[0.5, 0.0], [1.0, 0.0], [1.0, 0.5]]
        );
        assert_eq!(c.piece(0.0, 0.25), vec![[0.0, 0.0], [0.5, 0.0]]);
    }

    #[test]
    fn locates_points_along_the_route() {
        let line = [[0.0, 0.0], [0.01, 0.0], [0.01, 0.01]];
        let g = RouteGeom::new(&line);
        assert!((g.locate([0.005, 0.0001]) - 0.25).abs() < 1e-9);
        assert!((g.locate([0.0102, 0.0075]) - 0.875).abs() < 1e-9);
        // Far away (beyond the grid search): still the nearest end.
        assert!((g.locate([0.5, 0.5]) - 1.0).abs() < 1e-9);
    }
}
