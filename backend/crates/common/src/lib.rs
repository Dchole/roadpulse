//! Shared helpers: configuration, geometry, anonymisation, message types.

use serde::{Deserialize, Serialize};

pub mod geo;
pub mod osm;

/// NATS subject prefix for raw telemetry. Full subject: `telemetry.raw.<shard>`.
pub const SUBJECT_TELEMETRY: &str = "telemetry.raw";
/// Number of shards telemetry is split into (by trip), so processors can scale out.
pub const TELEMETRY_SHARDS: u64 = 16;
/// JetStream stream holding raw telemetry.
pub const STREAM_TELEMETRY: &str = "TELEMETRY";
/// Core NATS subject carrying live section updates to the API / websockets.
pub const SUBJECT_LIVE: &str = "live.sections";

/// Approximate bounding box of Ghana with a margin: [min_lon, min_lat, max_lon, max_lat].
pub const GHANA_BBOX: [f64; 4] = [-3.6, 4.4, 1.6, 11.4];

pub fn in_ghana(lat: f64, lon: f64) -> bool {
    lon >= GHANA_BBOX[0] && lon <= GHANA_BBOX[2] && lat >= GHANA_BBOX[1] && lat <= GHANA_BBOX[3]
}

/// Read an environment variable or fall back to a default.
pub fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

pub fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .compact()
        .init();
}

/// One-way anonymous key for a device or trip id. The salt never leaves the server,
/// so stored keys cannot be traced back to the ids the phone sent.
pub fn anon_key(salt: &str, id: &str) -> i64 {
    let seed = xxhash_rust::xxh3::xxh3_64(salt.as_bytes());
    (xxhash_rust::xxh3::xxh3_64_with_seed(id.as_bytes(), seed) >> 1) as i64
}

/// Typical free-flow speed (km/h) on Ghanaian roads by OSM highway class.
/// Used before we have enough contributor data, and to judge road condition.
pub fn expected_kmh(highway: &str) -> f32 {
    match highway {
        "motorway" => 90.0,
        "motorway_link" | "trunk_link" => 50.0,
        "trunk" => 75.0,
        "primary" => 60.0,
        "primary_link" | "secondary_link" | "tertiary_link" => 35.0,
        "secondary" => 50.0,
        "tertiary" => 40.0,
        "unclassified" => 35.0,
        "residential" | "living_street" => 25.0,
        "service" => 20.0,
        "track" => 20.0,
        _ => 30.0,
    }
}

/// Live traffic is shown for a road stretch only once at least this many different drivers have
/// been on it in the live window. One or two cars passing a quiet road would otherwise show, to
/// anyone watching the map, that someone is driving there right now. Their readings still count
/// towards the road's usual speeds; they just aren't shown live.
pub const MIN_LIVE_DRIVERS: u32 = 3;
/// Today's trip count, and the hours of the speed-by-hour charts, are not shown publicly below
/// this many trips, for the same reason.
pub const MIN_PUBLIC_TRIPS: i32 = 3;
/// A road is busy from this many different drivers in the past week. What the public sees of a
/// busy road updates every minute and says on which day it was last driven; quieter roads update
/// once a day and don't say when they were last driven (one person commuting twice a day makes
/// plenty of trips, so this counts drivers, not trips).
pub const BUSY_DRIVERS_7D: i64 = 5;

/// Valkey HyperLogLog of the different phones on a road section on one day ("YYYY-MM-DD").
/// It holds a count, not a list of phones, and expires after DRIVERS_KEY_DAYS.
pub fn drivers_key(day: &str, section_id: i64) -> String {
    format!("drv:{day}:{section_id}")
}
pub const DRIVERS_KEY_DAYS: i64 = 8;

/// Live speed update for one road section, published by the processor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveUpdate {
    /// section id
    pub id: i64,
    /// live average speed, km/h (one decimal)
    pub kmh: f32,
    /// number of distinct trips behind `kmh`, counting not-yet-trusted phones as one
    pub n: u32,
    /// different drivers (trips, any vehicle) on the stretch in the live window
    #[serde(default)]
    pub drivers: u32,
    /// section midpoint, for viewport filtering
    pub lon: f32,
    pub lat: f32,
    /// unix seconds
    pub ts: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anon_key_is_stable_and_salted() {
        assert_eq!(anon_key("s", "abc"), anon_key("s", "abc"));
        assert_ne!(anon_key("s", "abc"), anon_key("t", "abc"));
        assert!(anon_key("s", "abc") >= 0);
    }
}
