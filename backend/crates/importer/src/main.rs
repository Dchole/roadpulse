//! Imports Ghana's drivable road network from an OpenStreetMap .pbf extract into
//! `road_sections`, splitting every way into ~100 m sections.
//!
//! Also loads named places (towns, villages, suburbs) and points of interest (schools,
//! markets, stations, ...) into `places`, then rebuilds the search index (`rebuild_search()`).
//!
//! Usage: importer <ghana-latest.osm.pbf> [roadpulse-learned.osm.pbf ...]
//! Extra files (e.g. roads learned from contributors) are loaded on top of the first; their
//! ways may use nodes from any file. Re-running replaces the network; stats for sections that
//! still exist are kept.

use anyhow::{Context, Result};
use osmpbf::{Element, ElementReader};
use rp_common::{env_or, expected_kmh, geo, osm::is_drivable};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Instant;
use tracing::info;

const SECTION_M: f64 = 100.0;

struct Way {
    id: i64,
    highway: String,
    name: Option<String>,
    surface: Option<String>,
    oneway: bool,
    refs: Vec<i64>,
}

/// A named place or point of interest. Ways (e.g. a campus outline) are placed at the
/// average of their nodes once coordinates are known.
struct Place {
    id: i64, // osm id * 2 (+1 for ways), so node and way ids cannot clash
    name: String,
    alt: Option<String>,
    kind: String,
    rank: i16,
    at: Option<(f64, f64)>,
    refs: Vec<i64>,
}

/// What kind of place this is and how important (1 = city ... 6 = point of interest).
fn place_kind(tags: &HashMap<&str, &str>) -> Option<(String, i16)> {
    if let Some(p) = tags.get("place") {
        let rank = match *p {
            "city" => 1,
            "town" => 2,
            "suburb" | "village" => 3,
            "quarter" | "neighbourhood" => 4,
            "hamlet" | "locality" | "isolated_dwelling" => 5,
            _ => return None,
        };
        return Some((p.to_string(), rank));
    }
    const SKIP: &[&str] = &["bench", "waste_basket", "waste_disposal", "parking_space", "vending_machine", "yes", "no"];
    for key in ["amenity", "shop", "tourism", "leisure", "office", "healthcare", "historic", "aeroway", "railway", "public_transport", "craft", "man_made", "building"] {
        if let Some(v) = tags.get(key) {
            if SKIP.contains(v) && key != "building" {
                continue;
            }
            let ok = match key {
                "railway" => matches!(*v, "station" | "halt"),
                "aeroway" => matches!(*v, "aerodrome" | "terminal"),
                "public_transport" => *v == "station",
                "man_made" => matches!(*v, "tower" | "water_tower" | "lighthouse"),
                _ => true,
            };
            if ok {
                let kind = if key == "building" && *v == "yes" { "building".to_string() } else { v.to_string() };
                return Some((kind, 6));
            }
        }
    }
    None
}

fn alt_names(tags: &HashMap<&str, &str>) -> Option<String> {
    let alts: Vec<&str> = ["short_name", "alt_name", "official_name", "old_name", "name:en", "loc_name"]
        .iter()
        .filter_map(|k| tags.get(k).copied())
        .filter(|v| Some(v) != tags.get("name"))
        .collect();
    (!alts.is_empty()).then(|| alts.join(";"))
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
    let paths: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(!paths.is_empty(), "usage: importer <file.osm.pbf> [more.osm.pbf ...]");
    let t0 = Instant::now();

    // Pass 1: drivable ways, named places and points of interest.
    let mut ways: Vec<Way> = Vec::new();
    let mut places: Vec<Place> = Vec::new();
    for path in &paths {
        let (mut wp, mut pp) = ElementReader::from_path(path).with_context(|| format!("opening {path}"))?.par_map_reduce(
            |el| {
                let mut out: (Vec<Way>, Vec<Place>) = (vec![], vec![]);
                let named = |tags: &HashMap<&str, &str>, id: i64, at: Option<(f64, f64)>, refs: Vec<i64>| {
                    let name = tags.get("name")?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let (kind, rank) = place_kind(tags)?;
                    Some(Place { id, name: name.to_string(), alt: alt_names(tags), kind, rank, at, refs })
                };
                match el {
                    Element::Way(w) => {
                        let tags: HashMap<&str, &str> = w.tags().collect();
                        if is_drivable(&tags) {
                            let refs: Vec<i64> = w.refs().collect();
                            if refs.len() >= 2 {
                                out.0.push(Way {
                                    id: w.id(),
                                    highway: tags["highway"].to_string(),
                                    name: tags.get("name").map(|s| s.to_string()),
                                    surface: tags.get("surface").map(|s| s.to_string()),
                                    oneway: matches!(tags.get("oneway"), Some(&"yes") | Some(&"1"))
                                        || matches!(tags.get("junction"), Some(&"roundabout")),
                                    refs,
                                });
                            }
                        } else if !tags.contains_key("highway") {
                            if let Some(p) = named(&tags, w.id() * 2 + 1, None, w.refs().collect()) {
                                out.1.push(p);
                            }
                        }
                    }
                    Element::DenseNode(n) => {
                        let tags: HashMap<&str, &str> = n.tags().collect();
                        if let Some(p) = named(&tags, n.id() * 2, Some((n.lon(), n.lat())), vec![]) {
                            out.1.push(p);
                        }
                    }
                    Element::Node(n) => {
                        let tags: HashMap<&str, &str> = n.tags().collect();
                        if let Some(p) = named(&tags, n.id() * 2, Some((n.lon(), n.lat())), vec![]) {
                            out.1.push(p);
                        }
                    }
                    _ => {}
                }
                out
            },
            || (Vec::new(), Vec::new()),
            |mut a, mut b| {
                a.0.append(&mut b.0);
                a.1.append(&mut b.1);
                a
            },
        )?;
        ways.append(&mut wp);
        places.append(&mut pp);
    }
    info!(ways = ways.len(), places = places.len(), secs = t0.elapsed().as_secs(), "drivable ways and places read");

    // Pass 2: coordinates of the nodes those ways use.
    let needed: HashSet<i64> =
        ways.iter().flat_map(|w| w.refs.iter().copied()).chain(places.iter().flat_map(|p| p.refs.iter().copied())).collect();
    let needed = &needed;
    let mut coords: HashMap<i64, (f64, f64)> = HashMap::new();
    for path in &paths {
    let part: HashMap<i64, (f64, f64)> = ElementReader::from_path(path)?.par_map_reduce(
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
    coords.extend(part);
    }
    info!(nodes = coords.len(), secs = t0.elapsed().as_secs(), "node coordinates read");

    // Places drawn as areas sit at the average of their nodes.
    let mut place_buf = String::new();
    let mut n_places = 0usize;
    for p in &mut places {
        if p.at.is_none() {
            let pts: Vec<(f64, f64)> = p.refs.iter().filter_map(|r| coords.get(r).copied()).collect();
            if pts.is_empty() {
                continue;
            }
            let n = pts.len() as f64;
            p.at = Some((pts.iter().map(|c| c.0).sum::<f64>() / n, pts.iter().map(|c| c.1).sum::<f64>() / n));
        }
        let (lon, lat) = p.at.unwrap();
        let _ = write!(place_buf, "{}\t", p.id);
        copy_escape(&p.name, &mut place_buf);
        place_buf.push('\t');
        match &p.alt {
            Some(a) => copy_escape(a, &mut place_buf),
            None => place_buf.push_str("\\N"),
        }
        place_buf.push('\t');
        copy_escape(&p.kind, &mut place_buf);
        let _ = writeln!(place_buf, "\t{}\tSRID=4326;POINT({lon:.7} {lat:.7})", p.rank);
        n_places += 1;
    }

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

    sqlx::query("TRUNCATE places").execute(&mut *tx).await?;
    let mut copy = tx.copy_in_raw("COPY places (id, name, alt, kind, rank, geom) FROM STDIN").await?;
    for chunk in place_buf.as_bytes().chunks(8 * 1024 * 1024) {
        copy.send(chunk).await?;
    }
    copy.finish().await?;
    tx.commit().await?;
    sqlx::query("ANALYZE road_sections").execute(&pool).await?;
    info!(places = n_places, secs = t0.elapsed().as_secs(), "roads and places loaded; rebuilding search index");
    sqlx::query("SELECT rebuild_search()").execute(&pool).await?;
    info!(sections, secs = t0.elapsed().as_secs(), "import complete");
    Ok(())
}
