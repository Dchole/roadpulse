//! Builds the "learned network": confirmed discovered roads written as an OpenStreetMap
//! overlay file, connected to the existing roads they join. The router (Valhalla) and the
//! importer load it on top of the Ghana extract, so routes and road stats use those roads.
//!
//! Usage: learned-network <ghana-latest.osm.pbf> <out: roadpulse-learned.osm.pbf>
//!
//! Each road's ends are snapped to the nearest node of a drivable OSM way within 25 m, so the
//! new way shares that node and becomes connected. Roads with neither end near a road are
//! skipped. The overlay is rebuilt from scratch every run.

mod pbf {
    include!(concat!(env!("OUT_DIR"), "/osmpbf.rs"));
}

use anyhow::{Context, Result};
use flate2::{write::ZlibEncoder, Compression};
use osmpbf::{Element, ElementReader};
use prost::Message;
use rp_common::{env_or, geo::haversine, osm::is_drivable};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use tracing::info;

/// Way ids for learned roads: above every OSM way id for years to come, still 32-bit.
const WAY_BASE: i64 = 4_000_000_000;
/// Node ids for the new nodes of learned roads (OSM node ids are ~1.3e10 today).
const NODE_BASE: i64 = 100_000_000_000;
const SNAP_M: f64 = 25.0;
const CELL: f64 = 0.0005; // ~55 m grid for endpoint lookups

struct Road {
    id: i64,
    coords: Vec<(f64, f64)>, // lon, lat
    avg_kmh: Option<f32>,
    roughness: Option<f32>,
    contributors: i32,
    /// Only motorbikes and tricycles have used it so far.
    motorbike_only: bool,
}

fn cell(lon: f64, lat: f64) -> (i64, i64) {
    ((lon / CELL).floor() as i64, (lat / CELL).floor() as i64)
}

#[tokio::main]
async fn main() -> Result<()> {
    rp_common::init_tracing();
    let args: Vec<String> = std::env::args().collect();
    anyhow::ensure!(args.len() == 3, "usage: learned-network <base.osm.pbf> <out.osm.pbf>");
    let (base, out_path) = (&args[1], &args[2]);

    let url = env_or("DATABASE_URL", "postgres://roadpulse:roadpulse@localhost:5433/roadpulse");
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await?;

    // Confirmed roads still in use. Simplified to ~8 m: routing needs the line, not the GPS wiggle.
    let rows = sqlx::query(
        "SELECT id, ST_AsGeoJSON(ST_SimplifyPreserveTopology(geom, 0.00007), 7)::text AS g,
                avg_kmh, roughness, contributors, access
         FROM discovered_roads
         WHERE status = 'confirmed' AND last_seen > now() - INTERVAL '90 days'
         ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    let mut roads = Vec::new();
    for r in &rows {
        let g: serde_json::Value = serde_json::from_str(r.get::<&str, _>("g"))?;
        let coords: Vec<(f64, f64)> = g["coordinates"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| Some((c[0].as_f64()?, c[1].as_f64()?)))
            .collect();
        let coords = despike(coords);
        if coords.len() >= 2 && coords.len() < 999 {
            roads.push(Road {
                id: r.get("id"),
                coords,
                avg_kmh: r.get("avg_kmh"),
                roughness: r.get("roughness"),
                contributors: r.get("contributors"),
                motorbike_only: r.get::<&str, _>("access") == "motorbike",
            });
        }
    }
    info!(roads = roads.len(), "confirmed roads");

    // Endpoints on a grid, to find OSM nodes near them in one pass over the extract.
    let mut grid: HashMap<(i64, i64), Vec<(f64, f64)>> = HashMap::new();
    for r in &roads {
        for &(lon, lat) in [r.coords[0], r.coords[r.coords.len() - 1]].iter() {
            grid.entry(cell(lon, lat)).or_default().push((lon, lat));
        }
    }
    let grid = &grid;
    let near_endpoint = |lon: f64, lat: f64| {
        let (cx, cy) = cell(lon, lat);
        (-1..=1).any(|dx| {
            (-1..=1).any(|dy| {
                grid.get(&(cx + dx, cy + dy))
                    .is_some_and(|v| v.iter().any(|&(x, y)| haversine(lat, lon, y, x) <= SNAP_M))
            })
        })
    };

    // Pass 1: OSM nodes near any endpoint.
    let cands: HashMap<i64, (f64, f64)> = ElementReader::from_path(base)
        .with_context(|| format!("opening {base}"))?
        .par_map_reduce(
            |el| {
                let mut m = HashMap::new();
                match el {
                    Element::DenseNode(n) if near_endpoint(n.lon(), n.lat()) => {
                        m.insert(n.id(), (n.lon(), n.lat()));
                    }
                    Element::Node(n) if near_endpoint(n.lon(), n.lat()) => {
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
    // Pass 2: keep those that belong to a drivable way.
    let cands_ref = &cands;
    let drivable: HashSet<i64> = ElementReader::from_path(base)?.par_map_reduce(
        |el| match el {
            Element::Way(w) => {
                let tags: HashMap<&str, &str> = w.tags().collect();
                if is_drivable(&tags) {
                    w.refs().filter(|r| cands_ref.contains_key(r)).collect()
                } else {
                    HashSet::new()
                }
            }
            _ => HashSet::new(),
        },
        HashSet::new,
        |mut a, b| {
            a.extend(b);
            a
        },
    )?;
    info!(candidates = cands.len(), drivable = drivable.len(), "road nodes near endpoints");

    let snap = |(lon, lat): (f64, f64)| -> Option<i64> {
        drivable
            .iter()
            .map(|id| (id, haversine(lat, lon, cands[id].1, cands[id].0)))
            .filter(|(_, d)| *d <= SNAP_M)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| *id)
    };

    // Build nodes and ways.
    let mut nodes: Vec<(i64, f64, f64)> = Vec::new();
    let mut ways: Vec<(i64, Vec<i64>, Vec<(String, String)>)> = Vec::new();
    let mut promoted: Vec<(i64, i64)> = Vec::new();
    for r in &roads {
        let (s, e) = (snap(r.coords[0]), snap(r.coords[r.coords.len() - 1]));
        if (s.is_none() && e.is_none()) || (s.is_some() && s == e) {
            continue;
        }
        let mut refs = Vec::with_capacity(r.coords.len());
        let last = r.coords.len() - 1;
        for (i, &(lon, lat)) in r.coords.iter().enumerate() {
            let existing = match i {
                0 => s,
                i if i == last => e,
                _ => None,
            };
            match existing {
                Some(id) => refs.push(id),
                None => {
                    let id = NODE_BASE + r.id * 1000 + i as i64;
                    nodes.push((id, lon, lat));
                    refs.push(id);
                }
            }
        }
        let way_id = WAY_BASE + r.id;
        let highway = if r.avg_kmh.unwrap_or(0.0) >= 40.0 { "unclassified" } else { "residential" };
        let mut tags = vec![
            ("highway".into(), highway.into()),
            ("source".into(), "RoadPulse contributors".into()),
            ("roadpulse:discovered_id".into(), r.id.to_string()),
            ("roadpulse:contributors".into(), r.contributors.to_string()),
        ];
        if r.roughness.is_some_and(|x| x >= 1.8) {
            tags.push(("surface".into(), "unpaved".into()));
        }
        tags.extend(access_tags(r.motorbike_only));
        ways.push((way_id, refs, tags));
        promoted.push((r.id, way_id));
    }

    write_pbf(out_path, &nodes, &ways)?;
    info!(ways = ways.len(), nodes = nodes.len(), out = %out_path, "overlay written");

    // Record which roads are now part of the routable network.
    let ids: Vec<i64> = promoted.iter().map(|p| p.0).collect();
    let way_ids: Vec<i64> = promoted.iter().map(|p| p.1).collect();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE discovered_roads SET promoted_way_id = NULL, promoted_at = NULL
         WHERE promoted_way_id IS NOT NULL AND NOT (id = ANY($1))",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE discovered_roads d SET promoted_way_id = p.way_id, promoted_at = coalesce(d.promoted_at, now())
         FROM unnest($1::bigint[], $2::bigint[]) AS p(id, way_id) WHERE d.id = p.id",
    )
    .bind(&ids)
    .bind(&way_ids)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A path only motorbikes and tricycles have used may be too narrow for a car: closed to cars,
/// vans and trucks in the router, open to motorbikes.
fn access_tags(motorbike_only: bool) -> Vec<(String, String)> {
    if !motorbike_only {
        return vec![];
    }
    [("motorcar", "no"), ("hgv", "no"), ("motorcycle", "yes")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Removes GPS back-and-forth: interior points where the line turns back on itself by more
/// than 100 degrees, repeated until none are left. Ends are kept (they attach to roads).
fn despike(mut c: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let kx = 4.9f64.to_radians().cos();
    loop {
        let spike = (1..c.len().saturating_sub(1)).find(|&i| {
            let (a, b, d) = (c[i - 1], c[i], c[i + 1]);
            let (ux, uy, vx, vy) = ((b.0 - a.0) * kx, b.1 - a.1, (d.0 - b.0) * kx, d.1 - b.1);
            let (nu, nv) = ((ux * ux + uy * uy).sqrt(), (vx * vx + vy * vy).sqrt());
            nu == 0.0 || nv == 0.0 || (ux * vx + uy * vy) / (nu * nv) < (100f64).to_radians().cos()
        });
        match spike {
            Some(i) => {
                c.remove(i);
            }
            None => return c,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn motorbike_only_roads_are_closed_to_cars() {
        assert!(super::access_tags(false).is_empty());
        let t = super::access_tags(true);
        assert!(t.contains(&("motorcar".into(), "no".into())));
        assert!(t.contains(&("motorcycle".into(), "yes".into())));
    }

    #[test]
    fn despike_removes_backtracking() {
        let line = vec![(0.0, 0.0), (0.0001, 0.0), (0.00008, 0.00001), (0.00012, 0.0), (0.0003, 0.0)];
        let out = super::despike(line);
        assert_eq!(out.first(), Some(&(0.0, 0.0)));
        assert_eq!(out.last(), Some(&(0.0003, 0.0)));
        // No longer doubles back on itself.
        assert!(out.windows(2).all(|w| w[1].0 > w[0].0), "{out:?}");
    }
}

/// Writes nodes and ways as an OSM PBF file (header block, one block of dense nodes, one of ways).
fn write_pbf(path: &str, nodes: &[(i64, f64, f64)], ways: &[(i64, Vec<i64>, Vec<(String, String)>)]) -> Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).with_context(|| format!("creating {path}"))?);

    let header = pbf::HeaderBlock {
        required_features: vec!["OsmSchema-V0.6".into(), "DenseNodes".into()],
        optional_features: vec![],
        writingprogram: Some("roadpulse learned-network".into()),
        source: Some("RoadPulse contributors".into()),
    };
    write_blob(&mut f, "OSMHeader", &header.encode_to_vec())?;

    // String table: index 0 must be the empty string.
    let mut strings: Vec<Vec<u8>> = vec![Vec::new()];
    let mut index: HashMap<String, u32> = HashMap::new();
    let mut sid = |s: &str| -> u32 {
        *index.entry(s.to_string()).or_insert_with(|| {
            strings.push(s.as_bytes().to_vec());
            (strings.len() - 1) as u32
        })
    };

    let mut sorted: Vec<_> = nodes.to_vec();
    sorted.sort_by_key(|n| n.0);
    let mut dense = pbf::DenseNodes::default();
    let (mut pid, mut plat, mut plon) = (0i64, 0i64, 0i64);
    for &(id, lon, lat) in &sorted {
        let (la, lo) = ((lat * 1e7).round() as i64, (lon * 1e7).round() as i64);
        dense.id.push(id - pid);
        dense.lat.push(la - plat);
        dense.lon.push(lo - plon);
        dense.keys_vals.push(0); // no tags
        (pid, plat, plon) = (id, la, lo);
    }

    let mut pways = Vec::with_capacity(ways.len());
    for (id, refs, tags) in ways {
        let mut prev = 0i64;
        pways.push(pbf::Way {
            id: *id,
            keys: tags.iter().map(|t| sid(&t.0)).collect(),
            vals: tags.iter().map(|t| sid(&t.1)).collect(),
            refs: refs
                .iter()
                .map(|r| {
                    let d = r - prev;
                    prev = *r;
                    d
                })
                .collect(),
        });
    }

    let block = |groups: Vec<pbf::PrimitiveGroup>, strings: Vec<Vec<u8>>| pbf::PrimitiveBlock {
        stringtable: pbf::StringTable { s: strings },
        primitivegroup: groups,
        granularity: Some(100),
        lat_offset: Some(0),
        lon_offset: Some(0),
    };
    let node_block = block(vec![pbf::PrimitiveGroup { dense: Some(dense), ways: vec![] }], vec![Vec::new()]);
    write_blob(&mut f, "OSMData", &node_block.encode_to_vec())?;
    let way_block = block(vec![pbf::PrimitiveGroup { dense: None, ways: pways }], strings);
    write_blob(&mut f, "OSMData", &way_block.encode_to_vec())?;
    f.flush()?;
    Ok(())
}

fn write_blob(f: &mut impl Write, kind: &str, data: &[u8]) -> Result<()> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(data)?;
    let blob = pbf::Blob { raw: None, raw_size: Some(data.len() as i32), zlib_data: Some(z.finish()?) }.encode_to_vec();
    let header = pbf::BlobHeader { r#type: kind.into(), indexdata: None, datasize: blob.len() as i32 }.encode_to_vec();
    f.write_all(&(header.len() as u32).to_be_bytes())?;
    f.write_all(&header)?;
    f.write_all(&blob)?;
    Ok(())
}
