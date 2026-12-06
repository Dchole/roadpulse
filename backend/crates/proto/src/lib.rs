//! Generated protobuf types for the telemetry wire format, plus delta-coding helpers.

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/roadpulse.v1.rs"));
}

pub use v1::{Fix, TelemetryBatch};

/// A decoded GPS fix with absolute values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbsFix {
    pub t_ms: i64,
    pub lat: f64,
    pub lon: f64,
    /// metres per second, None if unknown
    pub speed: Option<f32>,
    pub heading: u16,
    /// metres
    pub accuracy: f32,
    /// m/s^2, None if unknown
    pub roughness: Option<f32>,
    /// Footsteps detected since the previous fix; None if the phone didn't check.
    pub steps: Option<bool>,
}

/// Fix.flags bits.
pub const FLAG_STEPS_CHECKED: u32 = 1;
pub const FLAG_STEPS: u32 = 2;

impl TelemetryBatch {
    /// Expand delta-coded fixes into absolute coordinates.
    pub fn abs_fixes(&self) -> Vec<AbsFix> {
        let mut lat = 0i64;
        let mut lon = 0i64;
        self.fixes
            .iter()
            .map(|f| {
                lat += f.lat_e7 as i64;
                lon += f.lon_e7 as i64;
                AbsFix {
                    t_ms: self.base_time_ms + f.dt_ms as i64,
                    lat: lat as f64 * 1e-7,
                    lon: lon as f64 * 1e-7,
                    speed: (f.speed_cms > 0).then(|| f.speed_cms as f32 / 100.0),
                    heading: (f.heading_deg % 360) as u16,
                    accuracy: f.accuracy_dm as f32 / 10.0,
                    roughness: (f.rough_mms2 > 0).then(|| f.rough_mms2 as f32 / 1000.0),
                    steps: (f.flags & FLAG_STEPS_CHECKED != 0).then_some(f.flags & FLAG_STEPS != 0),
                }
            })
            .collect()
    }

    /// Build a batch from absolute fixes (used by the simulator and tests).
    pub fn from_abs(device_id: &str, trip_id: &str, seq: u32, trip_end: bool, fixes: &[AbsFix]) -> Self {
        let base = fixes.first().map(|f| f.t_ms).unwrap_or(0);
        let mut plat = 0i64;
        let mut plon = 0i64;
        let fixes = fixes
            .iter()
            .map(|f| {
                let lat = (f.lat * 1e7).round() as i64;
                let lon = (f.lon * 1e7).round() as i64;
                let out = Fix {
                    dt_ms: (f.t_ms - base) as u32,
                    lat_e7: (lat - plat) as i32,
                    lon_e7: (lon - plon) as i32,
                    speed_cms: f.speed.map(|s| (s * 100.0).round().max(1.0) as u32).unwrap_or(0),
                    heading_deg: f.heading as u32,
                    accuracy_dm: (f.accuracy * 10.0).round() as u32,
                    rough_mms2: f.roughness.map(|r| (r * 1000.0).round().max(1.0) as u32).unwrap_or(0),
                    flags: match f.steps {
                        None => 0,
                        Some(false) => FLAG_STEPS_CHECKED,
                        Some(true) => FLAG_STEPS_CHECKED | FLAG_STEPS,
                    },
                };
                plat = lat;
                plon = lon;
                out
            })
            .collect();
        TelemetryBatch {
            device_id: device_id.into(),
            trip_id: trip_id.into(),
            seq,
            trip_end,
            base_time_ms: base,
            fixes,
            app_version: String::new(),
            vehicle: 0,
            trimmed_on_device: false,
            vehicle_check: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn delta_roundtrip() {
        let fixes = vec![
            AbsFix { t_ms: 1_700_000_000_000, lat: 4.8976123, lon: -1.7553456, speed: Some(8.3), heading: 90, accuracy: 4.5, roughness: Some(0.8), steps: None },
            AbsFix { t_ms: 1_700_000_003_000, lat: 4.8977, lon: -1.7551, speed: None, heading: 95, accuracy: 6.0, roughness: None, steps: Some(true) },
        ];
        let b = TelemetryBatch::from_abs("d", "t", 0, false, &fixes);
        let bytes = b.encode_to_vec();
        let back = TelemetryBatch::decode(bytes.as_slice()).unwrap().abs_fixes();
        for (a, b) in fixes.iter().zip(back.iter()) {
            assert_eq!(a.t_ms, b.t_ms);
            assert!((a.lat - b.lat).abs() < 1e-7);
            assert!((a.lon - b.lon).abs() < 1e-7);
            assert_eq!(a.speed.is_some(), b.speed.is_some());
        }
    }
}
