//! Map matching via Valhalla's trace_attributes API.

use anyhow::Result;
use rp_proto::AbsFix;
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matched {
    pub lon: f64,
    pub lat: f64,
    /// OSM way id, None if the point is not on any road.
    pub way_id: Option<i64>,
}

#[derive(Deserialize)]
struct Resp {
    #[serde(default)]
    edges: Vec<Edge>,
    #[serde(default)]
    matched_points: Vec<MPoint>,
}

#[derive(Deserialize)]
struct Edge {
    way_id: Option<i64>,
}

#[derive(Deserialize)]
struct MPoint {
    lon: f64,
    lat: f64,
    #[serde(rename = "type")]
    kind: String,
    edge_index: Option<u64>,
    distance_from_trace_point: Option<f64>,
}

pub struct Matcher {
    http: reqwest::Client,
    url: String,
    route_url: String,
}

/// Points snapped further than this from where the phone said it was are treated as off-road.
const MAX_SNAP_M: f64 = 40.0;

impl Matcher {
    pub fn new(base: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .pool_max_idle_per_host(64)
                .build()
                .expect("http client"),
            url: format!("{}/trace_attributes", base.trim_end_matches('/')),
            route_url: format!("{}/route", base.trim_end_matches('/')),
        }
    }

    /// Returns one entry per input fix. Points that cannot be matched come back with way_id None.
    pub async fn match_fixes(&self, fixes: &[AbsFix]) -> Result<Vec<Matched>> {
        let unmatched = || fixes.iter().map(|f| Matched { lon: f.lon, lat: f.lat, way_id: None }).collect();
        if fixes.len() < 2 {
            return Ok(unmatched());
        }
        let t0 = fixes[0].t_ms;
        let shape: Vec<_> = fixes
            .iter()
            .map(|f| json!({ "lat": f.lat, "lon": f.lon, "time": (f.t_ms - t0) / 1000 }))
            .collect();
        let body = json!({
            "shape": shape,
            "costing": "auto",
            "shape_match": "map_snap",
            "trace_options": { "search_radius": 35, "gps_accuracy": 8, "breakage_distance": 2000 },
            "filters": {
                "attributes": ["edge.way_id", "matched.point", "matched.type", "matched.edge_index", "matched.distance_from_trace_point"],
                "action": "include"
            }
        });
        let resp = self.http.post(&self.url).json(&body).send().await?;
        if resp.status().is_client_error() {
            // Valhalla answers 400 when no part of the trace is near a road.
            return Ok(unmatched());
        }
        let resp: Resp = resp.error_for_status()?.json().await?;
        if resp.matched_points.len() != fixes.len() {
            return Ok(unmatched());
        }
        Ok(resp
            .matched_points
            .iter()
            .zip(fixes)
            .map(|(m, f)| {
                let on_road = m.kind != "unmatched" && m.distance_from_trace_point.unwrap_or(0.0) <= MAX_SNAP_M;
                let way_id = if on_road {
                    m.edge_index.and_then(|i| resp.edges.get(i as usize)).and_then(|e| e.way_id)
                } else {
                    None
                };
                match way_id {
                    Some(_) => Matched { lon: m.lon, lat: m.lat, way_id },
                    None => Matched { lon: f.lon, lat: f.lat, way_id: None },
                }
            })
            .collect())
    }

    /// Driving distance in metres between two (lon, lat) points on the known road network,
    /// or None if the network has no way between them.
    pub async fn network_distance(&self, a: (f64, f64), b: (f64, f64)) -> Result<Option<f64>> {
        let body = json!({
            "locations": [{ "lat": a.1, "lon": a.0, "radius": 15 }, { "lat": b.1, "lon": b.0, "radius": 15 }],
            "costing": "auto",
            "directions_type": "none",
        });
        let resp = self.http.post(&self.route_url).json(&body).send().await?;
        if resp.status().is_client_error() {
            return Ok(None);
        }
        let v: serde_json::Value = resp.error_for_status()?.json().await?;
        Ok(v["trip"]["summary"]["length"].as_f64().map(|km| km * 1000.0))
    }
}
