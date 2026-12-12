//! Search (streets, towns, places) and street details.

use crate::{last_driven_day, parse_live, public_count, r1, r1o, ApiError, ApiResult, St};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

#[derive(Deserialize)]
pub struct SearchQ {
    q: String,
    /// "lon,lat": results near this point rank higher (the map centre)
    near: Option<String>,
    limit: Option<i64>,
}

fn parse_point(s: &str) -> Option<(f64, f64)> {
    let mut p = s.split(',').map(|v| v.trim().parse::<f64>());
    let (lon, lat) = (p.next()?.ok()?, p.next()?.ok()?);
    (lon.is_finite() && lat.is_finite() && lon.abs() <= 180.0 && lat.abs() <= 90.0)
        .then_some((lon, lat))
}

/// GET /v1/search?q=oxford st&near=-0.18,5.56
/// Ranks by how well the name matches (whole name, start of name, start of a word, fuzzy),
/// then importance (city > town > ... > street > place) and closeness to `near`.
pub async fn search(State(st): St, Query(q): Query<SearchQ>) -> ApiResult<Json<Value>> {
    let text = q.q.trim();
    if text.chars().count() < 2 || text.len() > 100 {
        return Ok(Json(json!({ "results": [] })));
    }
    let near = q.near.as_deref().and_then(parse_point);
    let limit = q.limit.unwrap_or(8).clamp(1, 20);
    let rows = sqlx::query(
        "WITH q AS (SELECT rp_norm($1) AS q)
         SELECT kind, ref_id, name, label, context, rank, ST_X(geom) AS lon, ST_Y(geom) AS lat, bbox,
                word_similarity(q.q, search)
                + CASE WHEN search = q.q THEN 0.6
                       WHEN search LIKE q.q || '%' THEN 0.45
                       WHEN search LIKE '% ' || q.q || '%' THEN 0.3
                       ELSE 0 END
                + (6 - rank) * 0.05
                - CASE WHEN $2::float8 IS NULL THEN 0
                       ELSE least(ST_Distance(geom, ST_SetSRID(ST_MakePoint($2, $3), 4326)) * 0.8, 0.45) END AS score
         FROM search_items, q
         WHERE q.q <> '' AND (q.q <% search OR search LIKE '%' || q.q || '%')
         ORDER BY score DESC, length(name)
         LIMIT $4",
    )
    .bind(text)
    .bind(near.map(|p| p.0))
    .bind(near.map(|p| p.1))
    .bind(limit)
    .fetch_all(&st.pool)
    .await?;

    let results: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "kind": r.get::<String, _>("kind"),
                "id": r.get::<i64, _>("ref_id"),
                "name": r.get::<String, _>("name"),
                "label": r.get::<String, _>("label"),
                "context": r.get::<Option<String>, _>("context"),
                "center": [r.get::<f64, _>("lon"), r.get::<f64, _>("lat")],
                "bbox": r.get::<Option<Vec<f32>>, _>("bbox"),
            })
        })
        .collect();
    Ok(Json(json!({ "results": results })))
}

/// GET /v1/streets/{id}: a whole street, its geometry and what drivers measured along it.
pub async fn street(State(st): St, Path(id): Path<i32>) -> ApiResult<Json<Value>> {
    let Some(s) = sqlx::query(
        "SELECT s.id, s.name, s.highway, s.length_m, s.section_ids,
                ST_AsGeoJSON(ST_SimplifyPreserveTopology(s.geom, 0.00002), 6)::json AS geometry,
                ARRAY[ST_XMin(s.geom), ST_YMin(s.geom), ST_XMax(s.geom), ST_YMax(s.geom)]::float8[] AS bbox,
                (SELECT context FROM search_items i WHERE i.kind = 'street' AND i.ref_id = s.id LIMIT 1) AS context
         FROM streets s WHERE s.id = $1",
    )
    .bind(id)
    .fetch_optional(&st.pool)
    .await?
    else {
        return Err(ApiError(StatusCode::NOT_FOUND, "street not found".into()));
    };
    let ids: Vec<i64> = s.get("section_ids");

    // Length-weighted averages over sections with enough trips; busiest stretch for trip counts.
    let a = sqlx::query(
        "SELECT count(*)::int AS sections,
                count(*) FILTER (WHERE coalesce(t.trips_30d, 0) >= 3)::int AS with_data,
                (sum(t.typical_kmh * r.length_m) FILTER (WHERE t.trips_30d >= 3) / nullif(sum(r.length_m) FILTER (WHERE t.trips_30d >= 3 AND t.typical_kmh IS NOT NULL), 0))::real AS typical_kmh,
                (sum(coalesce(CASE WHEN t.trips_30d >= 5 THEN t.freeflow_kmh END, r.expected_kmh) * r.length_m) / sum(r.length_m))::real AS ref_kmh,
                max(t.trips_24h)::int AS trips_24h, max(t.trips_7d)::int AS trips_7d, max(t.trips_30d)::int AS trips_30d,
                sum(r.length_m) FILTER (WHERE t.condition = 'good')::real AS good_m,
                sum(r.length_m) FILTER (WHERE t.condition = 'fair')::real AS fair_m,
                sum(r.length_m) FILTER (WHERE t.condition = 'poor')::real AS poor_m,
                (sum(t.roughness * r.length_m) / nullif(sum(r.length_m) FILTER (WHERE t.roughness IS NOT NULL), 0))::real AS roughness,
                max(t.last_seen) FILTER (WHERE t.busy) AS last_seen, coalesce(bool_and(t.busy), false) AS all_busy
         FROM road_sections r LEFT JOIN section_public t ON t.section_id = r.id
         WHERE r.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_one(&st.pool)
    .await?;

    let profile: Vec<Value> = sqlx::query(
        "SELECT p.hour, (sum(p.avg_kmh * p.trips) / sum(p.trips))::real AS avg_kmh, sum(p.trips)::int AS trips
         FROM section_profile_public p
         WHERE p.section_id = ANY($1) AND p.dow = extract(dow FROM now() AT TIME ZONE 'UTC')
         GROUP BY p.hour HAVING sum(p.trips) >= $2 ORDER BY p.hour",
    )
    .bind(&ids)
    .bind(rp_common::MIN_PUBLIC_TRIPS as i64)
    .fetch_all(&st.pool)
    .await?
    .iter()
    .map(|p| json!({ "hour": p.get::<i16, _>("hour"), "avg_kmh": r1(p.get::<f32, _>("avg_kmh")), "trips": p.get::<i32, _>("trips") }))
    .collect();

    // Live: average of sections with a trusted reading in the last 15 minutes, and the slowest.
    let mut live = Value::Null;
    if !ids.is_empty() {
        let mut con = st.valkey.clone();
        let vals: Vec<Option<String>> = redis::cmd("HMGET")
            .arg("live:cur")
            .arg(&ids)
            .query_async(&mut con)
            .await
            .unwrap_or_default();
        let now = chrono::Utc::now().timestamp();
        let usual = a.get::<Option<f32>, _>("typical_kmh").map(|v| v as f64).unwrap_or(0.0);
        let fresh: Vec<_> = vals
            .iter()
            .flatten()
            .filter_map(|v| parse_live(v))
            .filter(|l| now - l.ts <= 900)
            .filter_map(|l| Some((l.trusted(usual, false)?, l.n)))
            .map(|(kmh, n)| crate::LiveKmh { kmh, n })
            .collect();
        if !fresh.is_empty() {
            let kmh = fresh.iter().map(|l| l.kmh).sum::<f64>() / fresh.len() as f64;
            let slowest = fresh.iter().map(|l| l.kmh).fold(f64::INFINITY, f64::min);
            let drivers = fresh.iter().map(|l| l.n).max().unwrap_or(0);
            live = json!({ "kmh": (kmh * 10.0).round() / 10.0, "slowest_kmh": (slowest * 10.0).round() / 10.0, "sections": fresh.len(), "drivers": drivers });
        }
    }

    Ok(Json(json!({
        "id": s.get::<i32, _>("id"),
        "name": s.get::<String, _>("name"),
        "highway": s.get::<String, _>("highway"),
        "context": s.get::<Option<String>, _>("context"),
        "length_m": s.get::<f32, _>("length_m").round(),
        "bbox": s.get::<Vec<f64>, _>("bbox"),
        "geometry": s.get::<Value, _>("geometry"),
        "stats": {
            "sections": a.get::<i32, _>("sections"),
            "sections_with_data": a.get::<i32, _>("with_data"),
            "typical_kmh": r1o(a.get::<Option<f32>, _>("typical_kmh")),
            "ref_kmh": r1o(a.get::<Option<f32>, _>("ref_kmh")),
            // null = fewer than MIN_PUBLIC_TRIPS on its busiest stretch
            "trips_24h": public_count(a.get::<Option<i32>, _>("trips_24h")),
            "trips_7d": a.get::<Option<i32>, _>("trips_7d").unwrap_or(0),
            "trips_30d": a.get::<Option<i32>, _>("trips_30d").unwrap_or(0),
            "condition_m": {
                "good": a.get::<Option<f32>, _>("good_m").unwrap_or(0.0).round(),
                "fair": a.get::<Option<f32>, _>("fair_m").unwrap_or(0.0).round(),
                "poor": a.get::<Option<f32>, _>("poor_m").unwrap_or(0.0).round(),
            },
            "roughness": r1o(a.get::<Option<f32>, _>("roughness")),
            // Busy parts only (5+ different drivers this week).
            "last_driven_day": last_driven_day(a.get("last_seen"), true),
            "updated_daily": !a.get::<bool, _>("all_busy"),
        },
        "live": live,
        "profile_today": profile,
    })))
}

#[derive(Deserialize)]
pub struct ReverseQ {
    /// "lon,lat"
    at: String,
}

/// GET /v1/reverse?at=lon,lat: the nearest named street (within ~200 m) and the area, to
/// label a point picked on the map.
pub async fn reverse(State(st): St, Query(q): Query<ReverseQ>) -> ApiResult<Json<Value>> {
    let Some((lon, lat)) = parse_point(&q.at) else {
        return Err(ApiError(StatusCode::BAD_REQUEST, "at must be lon,lat".into()));
    };
    let r = sqlx::query(
        "WITH pt AS (SELECT ST_SetSRID(ST_MakePoint($1, $2), 4326) AS g)
         SELECT (SELECT name FROM road_sections, pt WHERE name IS NOT NULL AND ST_DWithin(geom, pt.g, 0.002)
                 ORDER BY geom <-> pt.g LIMIT 1) AS street,
                (SELECT name FROM places, pt WHERE rank <= 4 AND ST_DWithin(geom, pt.g, 0.05)
                 ORDER BY geom <-> pt.g LIMIT 1) AS area",
    )
    .bind(lon)
    .bind(lat)
    .fetch_one(&st.pool)
    .await?;
    Ok(Json(json!({ "street": r.get::<Option<String>, _>("street"), "area": r.get::<Option<String>, _>("area") })))
}
