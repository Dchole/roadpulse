//! Imports Ghana's drivable road network from an OpenStreetMap .pbf extract into
//! `road_sections`, splitting every way into ~100 m sections.
//!
//! Usage: importer <path/to/ghana-latest.osm.pbf>
//! Re-running replaces the network; stats for sections that still exist are kept.

use anyhow::{Context, Result};
use osmpbf::{Element, ElementReader};
use rp_common::{env_or, expected_kmh, geo};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Instant;
use tracing::info;

const SECTION_M: f64 = 100.0;

const DRIVABLE: &[&str] = &[
    "motorway", "motorway_link", "trunk", "trunk_link", "primary", "primary_link",
    "secondary", "secondary_link", "tertiary", "tertiary_link", "unclassified",
    "residential", "living_street", "service", "track", "road",
];

struct Way {
    id: i64,
    highway: String,
    name: Option<String>,
    surface: Option<String>,
    oneway: bool,
    refs: Vec<i64>,
}

fn is_drivable(tags: &HashMap<&str, &str>) -> bool {
    let Some(hw) = tags.get("highway") else { return false };
    if !DRIVABLE.contains(hw) {
        return false;
    }
    if matches!(tags.get("area"), Some(&"yes")) {
        return false;
    }
    if matches!(tags.get("access"), Some(&"no") | Some(&"private"))
        || matches!(tags.get("motor_vehicle"), Some(&"no"))
        || matches!(tags.get("motorcar"), Some(&"no"))
    {
        return false;
    }
    if *hw == "service" && matches!(tags.get("service"), Some(&"parking_aisle") | Some(&"driveway") | Some(&"drive-through")) {
        return false;
    }
    true
}

/// Escape a value for PostgreSQL COPY text format.
fn copy_escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    rp_common::init_tracing();
    let path = std::env::args().nth(1).context("usage: importer <file.osm.pbf>")?;
    let t0 = Instant::now();

    // Pass 1: drivable ways.
    let ways: Vec<Way> = ElementReader::from_path(&path)?.par_map_reduce(
        |el| match el {
            Element::Way(w) => {
                let tags: HashMap<&str, &str> = w.tags().collect();
                if !is_drivable(&tags) {
                    return vec![];
                }
                let refs: Vec<i64> = w.refs().collect();
                if refs.len() < 2 {
                    return vec![];
                }
                vec![Way {
                    id: w.id(),
                    highway: tags["highway"].to_string(),
                    name: tags.get("name").map(|s| s.to_string()),
                    surface: tags.get("surface").map(|s| s.to_string()),
                    oneway: matches!(tags.get("oneway"), Some(&"yes") | Some(&"1"))
                        || matches!(tags.get("junction"), Some(&"roundabout")),
                    refs,
                }]
            }
            _ => vec![],
        },
        Vec::new,
        |mut a, mut b| {
            a.append(&mut b);
            a
        },
    )?;
    info!(ways = ways.len(), secs = t0.elapsed().as_secs(), "drivable ways read");

    // Pass 2: coordinates of the nodes those ways use.
    let needed: HashSet<i64> = ways.iter().flat_map(|w| w.refs.iter().copied()).collect();
    let needed = &needed;
    let coords: HashMap<i64, (f64, f64)> = ElementReader::from_path(&path)?.par_map_reduce(
        |el| {
            let mut m = HashMap::new();
            match el {
                Element::DenseNode(n) if needed.contains(&n.id()) => {
                    m.insert(n.id(), (n.lon(), n.lat()));
                }
                Element::Node(n) if needed.contains(&n.id()) => {
                    m.insert(n.id(), (n.lon(), n.lat()));
                }
                _ => {}
            }
            m
        },
        HashMap::new,
        |mut a, b| {
            a.extend(b);
            a
        },
    )?;
    info!(nodes = coords.len(), secs = t0.elapsed().as_secs(), "node coordinates read");

    // Build COPY payload.
    let mut buf = String::with_capacity(512 * 1024 * 1024);
    let mut sections = 0usize;
    let mut km = 0.0f64;
    for w in &ways {
        let line: Vec<(f64, f64)> = w.refs.iter().filter_map(|r| coords.get(r).copied()).collect();
        if line.len() < 2 {
            continue;
        }
        let total = geo::line_length(&line);
        let target = SECTION_M.max(total / 999.0);
        let exp = expected_kmh(&w.highway);
        for (seq, piece) in geo::split_line(&line, target).into_iter().enumerate() {
            let len = geo::line_length(&piece);
            if len < 0.5 {
                continue;
            }
            let id = w.id * 1000 + seq as i64;
            let _ = write!(buf, "{id}\t{}\t{seq}\t", w.id);
            copy_escape(&w.highway, &mut buf);
            buf.push('\t');
            match &w.name {
                Some(n) => copy_escape(n, &mut buf),
                None => buf.push_str("\\N"),
            }
            buf.push('\t');
            match &w.surface {
                Some(s) => copy_escape(s, &mut buf),
                None => buf.push_str("\\N"),
            }
            let _ = write!(buf, "\t{}\t{len:.1}\t{exp}\tSRID=4326;LINESTRING(", if w.oneway { "t" } else { "f" });
            for (i, (lon, lat)) in piece.iter().enumerate() {
                if i > 0 {
                    buf.push(',');
                }
                let _ = write!(buf, "{lon:.7} {lat:.7}");
            }
            buf.push_str(")\n");
            sections += 1;
            km += len / 1000.0;
        }
    }
    info!(sections, km = km as i64, "sections built");

    // Load in one transaction: new rows go to a staging table, then swap in.
    let url = env_or("DATABASE_URL", "postgres://roadpulse:roadpulse@localhost:5433/roadpulse");
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("CREATE TEMP TABLE staging (LIKE road_sections) ON COMMIT DROP").execute(&mut *tx).await?;
    let mut copy = tx
        .copy_in_raw("COPY staging (id, way_id, seq, highway, name, surface, oneway, length_m, expected_kmh, geom) FROM STDIN")
        .await?;
    for chunk in buf.as_bytes().chunks(8 * 1024 * 1024) {
        copy.send(chunk).await?;
    }
    copy.finish().await?;
    sqlx::query("DELETE FROM road_sections WHERE id NOT IN (SELECT id FROM staging)").execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO road_sections SELECT * FROM staging ON CONFLICT (id) DO UPDATE SET
           way_id = EXCLUDED.way_id, seq = EXCLUDED.seq, highway = EXCLUDED.highway, name = EXCLUDED.name,
           surface = EXCLUDED.surface, oneway = EXCLUDED.oneway, length_m = EXCLUDED.length_m,
           expected_kmh = EXCLUDED.expected_kmh, geom = EXCLUDED.geom",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    sqlx::query("ANALYZE road_sections").execute(&pool).await?;
    info!(sections, secs = t0.elapsed().as_secs(), "import complete");
    Ok(())
}
