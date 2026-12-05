//! In-memory index of road sections, keyed by OSM way id.
//! Map matching tells us which way a GPS point is on; this finds the ~100 m section.

use anyhow::Result;
use rp_common::geo::point_line_distance;
use sqlx::{PgPool, Row};
use std::collections::HashMap;

pub struct Section {
    pub id: i64,
    pub coords: Vec<(f64, f64)>,
    pub length_m: f64,
}

impl Section {
    pub fn new(id: i64, coords: Vec<(f64, f64)>) -> Self {
        let length_m = rp_common::geo::line_length(&coords);
        Self { id, coords, length_m }
    }
}

#[derive(Default)]
pub struct SectionIndex {
    by_way: HashMap<i64, Vec<Section>>,
}

impl SectionIndex {
    pub async fn load(pool: &PgPool) -> Result<Self> {
        let rows = sqlx::query("SELECT id, way_id, ST_AsBinary(geom) AS wkb FROM road_sections ORDER BY id")
            .fetch_all(pool)
            .await?;
        let mut idx = SectionIndex::default();
        for r in rows {
            let wkb: Vec<u8> = r.get("wkb");
            if let Some(coords) = parse_wkb_linestring(&wkb) {
                idx.insert(r.get("way_id"), Section::new(r.get("id"), coords));
            }
        }
        Ok(idx)
    }

    pub fn insert(&mut self, way_id: i64, s: Section) {
        self.by_way.entry(way_id).or_default().push(s);
    }

    pub fn len(&self) -> usize {
        self.by_way.values().map(|v| v.len()).sum()
    }

    /// The section of `way_id` closest to the point.
    pub fn lookup(&self, way_id: i64, lon: f64, lat: f64) -> Option<&Section> {
        let secs = self.by_way.get(&way_id)?;
        if secs.len() == 1 {
            return secs.first();
        }
        secs.iter()
            .map(|s| (point_line_distance(lon, lat, &s.coords), s))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, s)| s)
    }

    pub fn sections_of(&self, way_id: i64) -> &[Section] {
        self.by_way.get(&way_id).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Midpoint used to place a section for viewport queries.
    pub fn midpoint(s: &Section) -> (f64, f64) {
        s.coords[s.coords.len() / 2]
    }
}

/// Minimal WKB LineString parser (little or big endian, 2D).
fn parse_wkb_linestring(b: &[u8]) -> Option<Vec<(f64, f64)>> {
    if b.len() < 9 {
        return None;
    }
    let le = b[0] == 1;
    let u32_at = |i: usize| -> u32 {
        let a: [u8; 4] = b[i..i + 4].try_into().unwrap();
        if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    };
    let f64_at = |i: usize| -> f64 {
        let a: [u8; 8] = b[i..i + 8].try_into().unwrap();
        if le { f64::from_le_bytes(a) } else { f64::from_be_bytes(a) }
    };
    if u32_at(1) & 0xff != 2 {
        return None;
    }
    let n = u32_at(5) as usize;
    if b.len() < 9 + n * 16 {
        return None;
    }
    Some((0..n).map(|i| (f64_at(9 + i * 16), f64_at(17 + i * 16))).collect())
}
